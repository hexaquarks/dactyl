use std::{
    env,
    ffi::OsString,
    io::{self, IsTerminal, Write},
    num::NonZeroU32,
    process::{Command, Stdio},
};

use image::DynamicImage;
use kitty_graphics_protocol::{Action, Command as GraphicsCommand, DeleteTarget, ESC};
use ratatui::crossterm::style::Colored;
use ratatui::layout::Size;
use ratatui_image::{
    FontSize,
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
const TMUX_PASSTHROUGH_OPTION: &str = "allow-passthrough";
const TMUX_RELIABLE_PASSTHROUGH: &str = "all";

#[derive(Clone, Copy)]
pub(super) struct KittyTerminal {
    pub(super) cell: FontSize,
    pub(super) tmux: bool,
    pub(super) compress: bool,
}

impl KittyTerminal {
    pub(super) fn detect() -> Option<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return None;
        }

        // Kitty placeholders need ANSI foreground colors to address the uploaded image.
        if Colored::ansi_color_disabled_memoized() {
            return None;
        }

        // The pane emulator can answer Kitty probes even if the outer Herdr client cannot display images.
        if env::var_os("HERDR_PANE_ID").is_some() {
            return None;
        }

        let options = QueryStdioOptions {
            timeout_ms: CAPABILITY_QUERY_TIMEOUT_MS,
            kitty_compression: true,
            ..QueryStdioOptions::default()
        };
        let picker = query_terminal(options)?;

        if picker.protocol_type() != ProtocolType::Kitty {
            return None;
        }

        let cell = picker.font_size();
        if cell.width == 0
            || cell.height == 0
            || u32::from(cell.width.max(cell.height)) > MAX_IMAGE_EDGE_PIXELS
        {
            return None;
        }

        Some(Self {
            cell,
            tmux: picker.tmux_detected(),
            compress: picker
                .capabilities()
                .contains(&Capability::KittyCompression),
        })
    }

    pub(super) fn encode(
        self,
        raster: &DynamicImage,
        slice: &PageSlice,
        id: NonZeroU32,
    ) -> io::Result<Protocol> {
        let image = slice.image(raster, self.cell);
        let protocol = Kitty::new(
            image,
            slice.cells,
            id.get(),
            self.tmux,
            self.compress,
            false,
        )
        .map_err(|error| io::Error::other(format!("Could not encode terminal image: {error}")))?;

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

    pub(super) fn slice(
        self,
        raster: &DynamicImage,
        area: Size,
        scroll_row: u32,
    ) -> io::Result<PageSlice> {
        // The PNG decoder bounds both dimensions before the viewport is prepared.
        let source = Size::new(raster.width() as u16, raster.height() as u16);

        PageSlice::new(source, area, self.cell, scroll_row)
            .ok_or_else(|| io::Error::other("The center pane is too small for PDF graphics"))
    }
}

fn query_terminal(options: QueryStdioOptions) -> Option<Picker> {
    // Match the library's tmux detection so an unsupported pane skips its probe entirely.
    let in_tmux = env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
        || env::var("TERM_PROGRAM").is_ok_and(|program| program == "tmux");
    if !in_tmux {
        return Picker::from_query_stdio_with_options(options).ok();
    }

    let pane = TmuxPane::with_passthrough()?;
    let picker = Picker::from_query_stdio_with_options(options);

    // ratatui-image sets a pane-local "on" during the probe. Restore the original
    // setting before drawing, even if the outer terminal failed to answer.
    if !pane.restore_passthrough() {
        return None;
    }

    picker.ok()
}

struct TmuxPane {
    id: OsString,
    local_passthrough: bool,
}

impl TmuxPane {
    fn with_passthrough() -> Option<Self> {
        let id = env::var_os("TMUX_PANE")?;
        let mut effective = Command::new("tmux");
        effective
            .args(["show-options", "-A", "-p", "-v", "-t"])
            .arg(&id);

        // "on" can drop uploads during redraw. Use text unless the user already allows "all".
        let effective = read_tmux_passthrough(effective)?;
        if effective != TMUX_RELIABLE_PASSTHROUGH {
            return None;
        }

        let mut local = Command::new("tmux");
        local.args(["show-options", "-p", "-v", "-t"]).arg(&id);

        let local_passthrough = !read_tmux_passthrough(local)?.is_empty();
        Some(Self {
            id,
            local_passthrough,
        })
    }

    fn restore_passthrough(&self) -> bool {
        let mut command = Command::new("tmux");
        command.args(["set-option", "-p", "-t"]).arg(&self.id);

        if self.local_passthrough {
            command.args([TMUX_PASSTHROUGH_OPTION, TMUX_RELIABLE_PASSTHROUGH]);
        } else {
            command.args(["-u", TMUX_PASSTHROUGH_OPTION]);
        }

        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

fn read_tmux_passthrough(mut command: Command) -> Option<String> {
    let output = command
        .arg(TMUX_PASSTHROUGH_OPTION)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}
