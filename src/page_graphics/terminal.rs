use std::{
    env,
    io::{self, IsTerminal, Write},
    num::NonZeroU32,
    sync::LazyLock,
};

#[cfg(unix)]
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use image::{DynamicImage, Rgb, RgbImage, imageops};
use kitty_graphics_protocol::{Action, Command as GraphicsCommand, DeleteTarget, ESC};
use ratatui::crossterm::style::Colored;
use ratatui::{
    Frame,
    layout::{Rect, Size},
};
#[cfg(unix)]
use ratatui_image::picker::cap_parser::Response;
use ratatui_image::{
    FontSize,
    picker::{
        Capability, Picker, ProtocolType,
        cap_parser::{Parser, QueryStdioOptions},
    },
    protocol::{halfblocks::Halfblocks, kitty::Kitty},
    sliced::{SlicedImage, SlicedProtocol},
};

use super::raster::MAX_IMAGE_EDGE_PIXELS;

const CAPABILITY_QUERY_TIMEOUT_MS: i32 = 500;
// Kitty's quiet mode suppresses replies so cleanup cannot inject terminal input.
const NO_PROTOCOL_REPLIES: u8 = 2;
const HALF_BLOCKS_PER_CELL: u16 = 2;
const DEFAULT_CELL_SIZE: FontSize = FontSize::new(10, 20);
const KITTY_PLACEHOLDER: char = '\u{10eeee}';

// The coordinate marks and explicit Kitty placeholders follow Texo's retained_image.rs.
static KITTY_COORDINATES: LazyLock<Vec<char>> = LazyLock::new(|| {
    include_str!("kitty_diacritics.txt")
        .trim_end()
        .chars()
        .collect()
});

pub(super) fn coordinate_limit() -> u16 {
    KITTY_COORDINATES.len() as u16
}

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
    Halfblocks(FontSize),
}

impl GraphicsBackend {
    pub(super) fn detect() -> Self {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Self::fallback();
        }

        let options = QueryStdioOptions {
            timeout_ms: CAPABILITY_QUERY_TIMEOUT_MS,
            kitty_compression: true,
            ..QueryStdioOptions::default()
        };

        query_terminal(options).unwrap_or_else(Self::fallback)
    }

    pub(super) fn fallback() -> Self {
        // Picker::halfblocks also invokes tmux capability detection, which sets
        // the pane's allow-passthrough option as a side effect.
        Self::Halfblocks(DEFAULT_CELL_SIZE)
    }

    pub(super) fn cell(&self) -> FontSize {
        match self {
            Self::Kitty(terminal) => terminal.cell,
            Self::Fixed(picker) => picker.font_size(),
            Self::Halfblocks(font) => *font,
        }
    }

    pub(super) fn prepare_page(
        &self,
        raster: &DynamicImage,
        cells: Size,
    ) -> io::Result<PreparedPage> {
        let font = self.cell();
        let (protocol, kitty) = match self {
            Self::Kitty(terminal) => {
                // As in Texo's retained preview, upload a full page and address visible rows.
                let image = fit_bitmap(raster, cells, font, font);
                let id = rand::random::<NonZeroU32>();
                let kitty = Kitty::new(
                    image,
                    cells,
                    id.get(),
                    terminal.tmux,
                    terminal.compress,
                    false,
                )
                .map_err(io::Error::other)?;
                (SlicedProtocol::Kitty(kitty), Some(id))
            }
            Self::Halfblocks(_) => {
                let halfblocks = FontSize::new(1, HALF_BLOCKS_PER_CELL);
                let image = fit_bitmap(raster, cells, font, halfblocks);
                let encoded = Halfblocks::new(image, cells).map_err(io::Error::other)?;

                (SlicedProtocol::Halfblocks(encoded), None)
            }
            Self::Fixed(picker) => {
                let image = fit_bitmap(raster, cells, font, font);

                (
                    SlicedProtocol::new(picker, image, Some(cells)).map_err(io::Error::other)?,
                    None,
                )
            }
        };

        Ok(PreparedPage {
            protocol,
            kitty,
            uploaded: false,
        })
    }
}

fn fit_bitmap(
    raster: &DynamicImage,
    cells: Size,
    font: FontSize,
    pixels_per_cell: FontSize,
) -> DynamicImage {
    let width = u32::from(cells.width) * u32::from(pixels_per_cell.width);
    let height = u32::from(cells.height) * u32::from(pixels_per_cell.height);
    let terminal_width = f64::from(cells.width) * f64::from(font.width);
    let terminal_height = terminal_width * f64::from(raster.height()) / f64::from(raster.width());
    let image_rows = terminal_height / f64::from(font.height);
    let image_height = (image_rows * f64::from(pixels_per_cell.height)).round() as u32;

    let resized = raster.resize_exact(
        width,
        image_height.clamp(1, height),
        imageops::FilterType::Triangle,
    );
    if resized.height() == height {
        return resized;
    }

    // Preserve the original aspect ratio when the last cell is only partially covered.
    let mut aligned = RgbImage::from_pixel(width, height, Rgb([255; 3]));
    imageops::replace(&mut aligned, &resized.into_rgb8(), 0, 0);

    DynamicImage::ImageRgb8(aligned)
}

pub(super) struct PreparedPage {
    protocol: SlicedProtocol,
    kitty: Option<NonZeroU32>,
    uploaded: bool,
}

impl PreparedPage {
    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, skip: u16) {
        if area.is_empty() {
            return;
        }

        frame.render_widget(
            SlicedImage::new(&self.protocol, (0, -(skip as i16)).into()),
            area,
        );
        if self.kitty.is_some() {
            add_kitty_coordinates(frame, area, skip);
            self.uploaded = true;
        }
    }

    pub(super) fn uploaded_id(&self) -> Option<NonZeroU32> {
        self.kitty.filter(|_| self.uploaded)
    }

    pub(super) fn can_paint_behind_dialog(&self) -> bool {
        matches!(
            self.protocol,
            SlicedProtocol::Kitty(_) | SlicedProtocol::Halfblocks(_)
        )
    }
}

fn add_kitty_coordinates(frame: &mut Frame, area: Rect, skip: u16) {
    let buffer = frame.buffer_mut();
    let first = &buffer[area.as_position()];
    let Some((_, identity)) = first.symbol().split_once(KITTY_PLACEHOLDER) else {
        return;
    };
    let Some(image_mark) = identity.chars().nth(2) else {
        return;
    };

    // The library supplies the upload and ID. Spell out the coordinates elsewhere
    // so placeholders to the right of an overlay do not depend on hidden cells.
    let mut symbol = String::new();
    for row in 0..area.height {
        let row_mark = KITTY_COORDINATES[usize::from(skip + row)];

        for column in 1..area.width {
            let column_mark = KITTY_COORDINATES[usize::from(column)];
            symbol.clear();
            symbol.extend([KITTY_PLACEHOLDER, row_mark, column_mark, image_mark]);
            buffer[(area.x + column, area.y + row)].set_symbol(&symbol);
        }
    }
}

impl KittyTerminal {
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
    let terminal_program = env::var("TERM_PROGRAM").unwrap_or_default();
    let in_herdr = terminal_program == "herdr";
    let in_tmux = !in_herdr
        && (terminal_program == "tmux"
            || env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
            || env::var_os("TMUX_PANE").is_some());

    // Keep tmux's effective passthrough option intact. Herdr reports its cell
    // geometry in the pane's window size, even when it omits the CSI 16t reply.
    if in_herdr || in_tmux {
        if Colored::ansi_color_disabled_memoized() {
            return None;
        }

        return query_multiplexer(in_tmux, options)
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

    if picker.protocol_type() == ProtocolType::Halfblocks {
        Some(GraphicsBackend::Halfblocks(cell))
    } else {
        Some(GraphicsBackend::Fixed(picker))
    }
}

fn valid_cell_size(cell: FontSize) -> bool {
    cell.width > 0
        && cell.height > 0
        && u32::from(cell.width.max(cell.height)) <= MAX_IMAGE_EDGE_PIXELS
}

#[cfg(not(unix))]
fn query_multiplexer(_: bool, _: QueryStdioOptions) -> Option<KittyTerminal> {
    None
}

#[cfg(unix)]
fn query_multiplexer(tmux: bool, options: QueryStdioOptions) -> Option<KittyTerminal> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    // Like the picker, require working Kitty placeholders as well as image uploads.
    let incomplete_kitty_support = ["WEZTERM_EXECUTABLE", "KONSOLE_VERSION"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()));
    if incomplete_kitty_support || (tmux && tmux_passthrough_setting()? != "all") {
        return None;
    }

    let timeout = Duration::from_millis(options.timeout_ms.try_into().ok()?);
    let query = Parser::query(tmux, options);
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
    let mut finished = false;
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
                    Response::Status => finished = true,
                    _ => {}
                }
            }
        }

        if finished && supports_kitty {
            // Herdr can advertise Kitty before an attached client supplies pixel dimensions.
            let cell = cell_size
                .or_else(window_cell_size)
                .or((!tmux).then_some(DEFAULT_CELL_SIZE))?;

            return Some(KittyTerminal {
                cell,
                tmux,
                compress,
            });
        }
    }

    None
}

#[cfg(unix)]
fn window_cell_size() -> Option<FontSize> {
    let window = crossterm::terminal::window_size().ok()?;
    let width = window.width.checked_div(window.columns)?;
    let height = window.height.checked_div(window.rows)?;

    let cell = FontSize::new(width, height);
    valid_cell_size(cell).then_some(cell)
}

#[cfg(unix)]
fn tmux_passthrough_setting() -> Option<String> {
    let pane = env::var_os("TMUX_PANE")?;
    let session = env::var("TMUX").ok()?;
    // TMUX lists the socket path, server PID and session index. Use the pane's
    // server explicitly because tmux may use the default socket without a tty.
    let socket = session.rsplitn(3, ',').nth(2)?;

    // "on" can drop uploads during redraw. Check the invoking pane's effective option.
    let output = Command::new("tmux")
        .args(["-S", socket, "show-options", "-A", "-p", "-v", "-t"])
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
