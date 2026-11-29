use std::{
    env,
    io::{self, IsTerminal, Write},
    num::NonZeroU32,
};

#[cfg(unix)]
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use image::DynamicImage;
use kitty_graphics_protocol::{Action, Command as GraphicsCommand, DeleteTarget, ESC};
use ratatui::crossterm::style::Colored;
use ratatui::layout::Size;
#[cfg(unix)]
use ratatui_image::picker::cap_parser::Response;
use ratatui_image::{
    FontSize, Resize,
    picker::{
        Capability, Picker, ProtocolType,
        cap_parser::{Parser, QueryStdioOptions},
    },
    protocol::{Protocol, kitty::Kitty},
};

use super::raster::{MAX_IMAGE_EDGE_PIXELS, PageSlice};

const CAPABILITY_QUERY_TIMEOUT_MS: i32 = 500;
// Kitty's quiet mode suppresses replies so cleanup cannot inject terminal input.
const NO_PROTOCOL_REPLIES: u8 = 2;
#[cfg(unix)]
const PROBE_READ_BYTES: usize = 256;

#[derive(Clone, Copy)]
pub(super) struct KittyTerminal {
    pub(super) cell: FontSize,
    pub(super) tmux: bool,
    pub(super) compress: bool,
}

#[derive(Clone)]
pub(super) enum GraphicsBackend {
    Kitty(KittyTerminal),
    Fixed(Picker),
}

impl GraphicsBackend {
    pub(super) fn detect() -> Self {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Self::Fixed(Picker::halfblocks());
        }

        let options = QueryStdioOptions {
            timeout_ms: CAPABILITY_QUERY_TIMEOUT_MS,
            kitty_compression: true,
            ..QueryStdioOptions::default()
        };

        query_terminal(options).unwrap_or_else(|| Self::Fixed(Picker::halfblocks()))
    }

    pub(super) fn encode(
        &self,
        raster: &DynamicImage,
        slice: &PageSlice,
        id: NonZeroU32,
    ) -> io::Result<Protocol> {
        let image = slice.image(raster, self.cell());
        match self {
            Self::Kitty(terminal) => terminal.encode(image, slice.cells, id),
            Self::Fixed(picker) => picker
                .new_protocol(image, slice.cells, Resize::Fit(None))
                .map_err(io::Error::other),
        }
    }

    fn cell(&self) -> FontSize {
        match self {
            Self::Kitty(terminal) => terminal.cell,
            Self::Fixed(picker) => picker.font_size(),
        }
    }

    pub(super) fn slice(
        &self,
        raster: &DynamicImage,
        area: Size,
        scroll_row: u32,
    ) -> io::Result<PageSlice> {
        // The PNG decoder bounds both dimensions before the viewport is prepared.
        let source = Size::new(raster.width() as u16, raster.height() as u16);

        PageSlice::new(source, area, self.cell(), scroll_row)
            .ok_or_else(|| io::Error::other("The center pane is too small for PDF graphics"))
    }
}

impl KittyTerminal {
    pub(super) fn encode(
        self,
        image: DynamicImage,
        cells: Size,
        id: NonZeroU32,
    ) -> io::Result<Protocol> {
        let protocol = Kitty::new(image, cells, id.get(), self.tmux, self.compress, false)
            .map_err(|error| {
                io::Error::other(format!("Could not encode terminal image: {error}"))
            })?;

        Ok(Protocol::Kitty(protocol))
    }

    pub(super) fn delete(self, writer: &mut impl Write, id: NonZeroU32) -> io::Result<()> {
        let command = GraphicsCommand::builder()
            .action(Action::Delete)
            .image_id(id.get())
            .delete_target(DeleteTarget::ById { free_data: true })
            .quiet(NO_PROTOCOL_REPLIES)
            .build();

        let sequence = command.serialize(&[]).map_err(io::Error::other)?;
        let (start, escape, end) = Parser::tmux_start_escape_end(self.tmux);
        write!(
            writer,
            "{start}{}{end}",
            sequence.replace(char::from(ESC), escape)
        )
    }
}

fn query_terminal(options: QueryStdioOptions) -> Option<GraphicsBackend> {
    // The picker changes the active pane's options when either tmux hint is present.
    let in_tmux = env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
        || env::var("TERM_PROGRAM").is_ok_and(|program| program == "tmux");
    if in_tmux {
        if Colored::ansi_color_disabled_memoized() {
            return None;
        }

        return query_tmux(options)
            .filter(|terminal| valid_cell_size(terminal.cell))
            .map(GraphicsBackend::Kitty);
    }

    let picker = Picker::from_query_stdio_with_options(options).ok()?;
    let cell = picker.font_size();
    if !valid_cell_size(cell) {
        return None;
    }

    if picker.protocol_type() == ProtocolType::Kitty {
        // The foreground color is part of the Kitty image identity.
        if Colored::ansi_color_disabled_memoized() {
            return None;
        }

        return Some(GraphicsBackend::Kitty(KittyTerminal {
            cell,
            tmux: false,
            compress: picker
                .capabilities()
                .contains(&Capability::KittyCompression),
        }));
    }

    Some(GraphicsBackend::Fixed(picker))
}

fn valid_cell_size(cell: FontSize) -> bool {
    cell.width > 0
        && cell.height > 0
        && u32::from(cell.width.max(cell.height)) <= MAX_IMAGE_EDGE_PIXELS
}

#[cfg(not(unix))]
fn query_tmux(_: QueryStdioOptions) -> Option<KittyTerminal> {
    None
}

#[cfg(unix)]
fn query_tmux(options: QueryStdioOptions) -> Option<KittyTerminal> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    // Like the picker, require working Kitty placeholders as well as image uploads.
    let incomplete_kitty_support = ["WEZTERM_EXECUTABLE", "KONSOLE_VERSION"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()));
    if incomplete_kitty_support || tmux_passthrough_setting()? != "all" {
        return None;
    }

    let timeout = Duration::from_millis(options.timeout_ms.try_into().ok()?);
    let query = Parser::query(true, options);
    {
        let mut output = io::stdout().lock();
        output.write_all(query.as_bytes()).ok()?;
        output.flush().ok()?;
    }

    // Ratatui has already entered raw mode. Read replies before returning to key events.
    let input = io::stdin();
    let mut descriptors = [PollFd::new(&input, PollFlags::IN)];
    let mut parser = Parser::new();
    let mut buffer = [0; PROBE_READ_BYTES];
    let mut supports_kitty = false;
    let mut cell_size = None;
    let mut compress = false;
    let deadline = Instant::now() + timeout;

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let wait = Timespec::try_from(remaining).ok()?;
        if poll(&mut descriptors, Some(&wait)).ok()? == 0 {
            return None;
        }

        if !descriptors[0].revents().contains(PollFlags::IN) {
            return None;
        }

        let count = rustix::io::read(&input, &mut buffer[..]).ok()?;
        if count == 0 {
            return None;
        }

        for byte in &buffer[..count] {
            for response in parser.push(char::from(*byte)) {
                match response {
                    Response::Kitty => supports_kitty = true,
                    Response::KittyCompression => compress = true,
                    Response::CellSize(Some((width, height))) => {
                        cell_size = Some(FontSize::new(width, height));
                    }
                    Response::Status if supports_kitty => {
                        return Some(KittyTerminal {
                            cell: cell_size?,
                            tmux: true,
                            compress,
                        });
                    }
                    Response::Status => return None,
                    _ => {}
                }
            }
        }
    }

    None
}

#[cfg(unix)]
fn tmux_passthrough_setting() -> Option<String> {
    let pane = env::var_os("TMUX_PANE")?;
    // "on" can drop uploads during redraw. Check the invoking pane's effective option.
    let output = Command::new("tmux")
        .args(["show-options", "-A", "-p", "-v", "-t"])
        .arg(pane)
        .arg("allow-passthrough")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}
