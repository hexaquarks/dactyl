use std::{
    env,
    io::{self, IsTerminal, Write},
    num::NonZeroU32,
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

use image::{DynamicImage, Rgb, RgbImage, imageops};
use kitty_graphics_protocol::{Action, Command as GraphicsCommand, DeleteTarget, ESC};
use ratatui::crossterm::{
    Command as TerminalCommand, SynchronizedUpdate,
    style::Colored,
    terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Rect, Size},
    widgets::Widget,
};
#[cfg(unix)]
use ratatui_image::picker::cap_parser::Response;
use ratatui_image::{
    FontSize, Image,
    picker::{
        Capability, Picker, ProtocolType,
        cap_parser::{Parser, QueryStdioOptions},
    },
    protocol::{Protocol, halfblocks::Halfblocks, kitty::Kitty},
    sliced::{SlicedImage, SlicedProtocol},
};

use super::{
    herdr::HerdrPage,
    layout::{ColumnCrop, MAX_FIT_WIDTH_PIXELS, PageSlice},
    raster::MAX_READER_EDGE_PIXELS,
};

const CAPABILITY_QUERY_TIMEOUT_MS: i32 = 500;
// Kitty's quiet mode suppresses replies so cleanup cannot inject terminal input.
pub(super) const NO_PROTOCOL_REPLIES: u8 = 2;
const HALF_BLOCKS_PER_CELL: u16 = 2;
const HALFBLOCK_SOURCE_EDGE_PIXELS: u32 = 1600;
const MAX_THUMBNAIL_UPLOAD_EDGE_PIXELS: u32 = 1600;
// The Triangle filter stores a floating-point RGBA intermediate. Limit that
// scratch space to 16 MiB for small adjustments to a cached reader page.
const MAX_RESIZE_SCRATCH_PIXELS: u64 = 1024 * 1024;
const DEFAULT_CELL_SIZE: FontSize = FontSize::new(10, 20);
pub(crate) const KITTY_PLACEHOLDER: char = '\u{10eeee}';
const TMUX_PASSTHROUGH: &str = "allow-passthrough";
// Tmux reports discarded output on a 100 ms timer. Wait for it to account
// for the loss and have a chance to resume forwarding before replaying.
const TMUX_UPLOAD_CHECK_INTERVAL: Duration = Duration::from_millis(150);
const TMUX_UPLOAD_RECOVERY_WINDOW: Duration = Duration::from_secs(3);
const MAX_TMUX_UPLOAD_REPLAYS: u8 = 3;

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

#[derive(Clone)]
pub(super) struct KittyTerminal {
    pub(super) cell: FontSize,
    pub(super) tmux: bool,
    pub(super) compress: bool,
    pub(super) recovery_client: Option<TmuxGraphicsClient>,
}

#[derive(Clone)]
pub(super) enum GraphicsBackend {
    Kitty(KittyTerminal),
    Herdr(KittyTerminal),
    Fixed(Picker),
    Halfblocks(FontSize),
}

impl GraphicsBackend {
    pub(super) fn detect() -> (Self, Option<TmuxPassthrough>) {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return (Self::fallback(), None);
        }

        let options = QueryStdioOptions {
            timeout_ms: CAPABILITY_QUERY_TIMEOUT_MS,
            kitty_compression: true,
            ..QueryStdioOptions::default()
        };

        query_terminal(options).unwrap_or_else(|| (Self::fallback(), None))
    }

    pub(super) fn fallback() -> Self {
        // Picker::halfblocks also invokes tmux capability detection, which sets
        // the pane's allow-passthrough option as a side effect.
        Self::Halfblocks(DEFAULT_CELL_SIZE)
    }

    pub(super) fn cell(&self) -> FontSize {
        match self {
            Self::Kitty(terminal) | Self::Herdr(terminal) => terminal.cell,
            Self::Fixed(picker) => picker.font_size(),
            Self::Halfblocks(font) => *font,
        }
    }

    pub(super) fn reader_bounds(&self, cells: Size) -> (u32, u32) {
        if matches!(self, Self::Halfblocks(_)) {
            // A half block represents one of two colors per cell regardless of display density.
            return (HALFBLOCK_SOURCE_EDGE_PIXELS, HALFBLOCK_SOURCE_EDGE_PIXELS);
        }

        bitmap_bounds(cells, self.cell(), MAX_READER_EDGE_PIXELS)
    }

    pub(super) fn prepare_thumbnail(
        &self,
        raster: &DynamicImage,
        cells: Size,
        prepare_backdrop: bool,
    ) -> io::Result<(PreparedPage, Option<PreparedPage>)> {
        let bounds = bitmap_bounds(cells, self.cell(), MAX_THUMBNAIL_UPLOAD_EDGE_PIXELS);
        if prepare_backdrop && let Self::Kitty(terminal) = self {
            // Dim the fitted bitmap, including any padding in the last cell.
            let image = fit_bitmap(raster, cells, terminal.cell, bounds, None);
            let mut dimmed = image.to_rgb8();
            for channel in dimmed.as_mut() {
                *channel /= crate::theme::BACKDROP_CHANNEL_DIVISOR;
            }

            let page = terminal.prepare_page(image, cells)?;
            let backdrop = terminal.prepare_page(dimmed.into(), cells)?;
            return Ok((page, Some(backdrop)));
        }

        let page = self.prepare_region(raster, cells, None, bounds)?;
        Ok((page, None))
    }

    pub(super) fn prepare_region(
        &self,
        raster: &DynamicImage,
        cells: Size,
        crop: Option<ColumnCrop>,
        bounds: (u32, u32),
    ) -> io::Result<PreparedPage> {
        let font = self.cell();
        match self {
            Self::Herdr(terminal) => {
                let image = fit_bitmap(raster, cells, font, bounds, None);
                let fallback = prepare_halfblocks(raster, cells, font)?;
                let image = HerdrPage::new(image, terminal.compress)?;

                Ok(PreparedPage::Herdr { image, fallback })
            }
            Self::Kitty(terminal) => {
                // Kitty scales the upload to the cell grid and addresses each visible cell.
                let image = fit_bitmap(raster, cells, font, bounds, None);
                terminal.prepare_page(image, cells)
            }
            Self::Halfblocks(_) => {
                prepare_halfblocks(raster, cells, font).map(PreparedPage::Halfblocks)
            }
            Self::Fixed(picker) => {
                let columns = crop.map_or(cells.width, |crop| crop.width);
                let visible_cells = Size::new(columns, cells.height);
                let bounds = (
                    u32::from(columns) * u32::from(font.width),
                    u32::from(cells.height) * u32::from(font.height),
                );
                let image = fit_bitmap(raster, cells, font, bounds, crop);
                let fallback = native_image_fallback(&image, visible_cells)?;
                let protocol = SlicedProtocol::new(picker, image, Some(visible_cells))
                    .map_err(io::Error::other)?;

                Ok(PreparedPage::Fixed { protocol, fallback })
            }
        }
    }
}

fn halfblock_bounds(cells: Size) -> (u32, u32) {
    let height = u32::from(cells.height) * u32::from(HALF_BLOCKS_PER_CELL);
    (u32::from(cells.width), height)
}

fn prepare_halfblocks(raster: &DynamicImage, cells: Size, font: FontSize) -> io::Result<Buffer> {
    let image = fit_bitmap(raster, cells, font, halfblock_bounds(cells), None);

    encode_halfblocks(image, cells)
}

fn native_image_fallback(image: &DynamicImage, cells: Size) -> io::Result<Buffer> {
    // The native bitmap already includes the viewport crop and page padding.
    let (width, height) = halfblock_bounds(cells);
    let reduced = image.resize_exact(width, height, imageops::FilterType::Triangle);

    encode_halfblocks(reduced, cells)
}

fn encode_halfblocks(image: DynamicImage, cells: Size) -> io::Result<Buffer> {
    let encoded = Halfblocks::new(image, cells).map_err(io::Error::other)?;
    let area = Rect::from((Default::default(), cells));
    let mut buffer = Buffer::empty(area);
    Image::new(&Protocol::Halfblocks(encoded)).render(area, &mut buffer);

    Ok(buffer)
}

// Scale both edges together so capped uploads still cover the same cell grid.
fn bitmap_bounds(cells: Size, pixels_per_cell: FontSize, max_edge: u32) -> (u32, u32) {
    let width = u32::from(cells.width) * u32::from(pixels_per_cell.width);
    let height = u32::from(cells.height) * u32::from(pixels_per_cell.height);
    let longest = width.max(height);

    if longest <= max_edge {
        return (width, height);
    }

    let ratio = f64::from(max_edge) / f64::from(longest);
    let scaled = |edge| (f64::from(edge) * ratio).round().max(1.0) as u32;
    (scaled(width), scaled(height))
}

fn fit_bitmap(
    raster: &DynamicImage,
    cells: Size,
    font: FontSize,
    (width, height): (u32, u32),
    crop: Option<ColumnCrop>,
) -> DynamicImage {
    let terminal_width = f64::from(cells.width) * f64::from(font.width);
    let terminal_height = terminal_width * f64::from(raster.height()) / f64::from(raster.width());
    let image_rows = terminal_height / f64::from(font.height);
    let image_height = (image_rows * f64::from(height) / f64::from(cells.height)).round() as u32;

    // Crop fixed protocols from the cached source before resampling. Both
    // edges use the full page grid so adjacent crops agree on the source pixels.
    let cropped = crop.map(|crop| {
        let source_x = |column| u32::from(column) * raster.width() / u32::from(cells.width);
        let left = source_x(crop.left);
        let right = source_x(crop.left + crop.width);
        raster.crop_imm(left, 0, (right - left).max(1), raster.height())
    });

    let source = cropped.as_ref().unwrap_or(raster);
    let image_height = image_height.clamp(1, height);

    let scratch_pixels = u64::from(source.width()) * u64::from(image_height);

    // Bilinear sampling covers a 2x2 neighborhood. Keep the wider Triangle
    // filter for larger reductions, including thumbnails and half blocks.
    if let Some(rgb) = source.as_rgb8()
        && scratch_pixels > MAX_RESIZE_SCRATCH_PIXELS
        && width * 2 > source.width()
        && image_height * 2 > source.height()
    {
        return fit_reader_pixels(rgb, width, height, image_height);
    }

    let resized = source.resize_exact(width, image_height, imageops::FilterType::Triangle);
    if image_height == height {
        return resized;
    }

    // Preserve the aspect ratio when the last cell is only partially covered.
    let mut aligned = RgbImage::from_pixel(width, height, Rgb([255; 3]));
    imageops::replace(&mut aligned, &resized.into_rgb8(), 0, 0);

    DynamicImage::ImageRgb8(aligned)
}

fn fit_reader_pixels(image: &RgbImage, width: u32, height: u32, image_height: u32) -> DynamicImage {
    let mut aligned = RgbImage::from_pixel(width, height, Rgb([255; 3]));

    if image.dimensions() == (width, image_height) {
        imageops::replace(&mut aligned, image, 0, 0);
        return DynamicImage::ImageRgb8(aligned);
    }

    // Sample pixel centers directly into the page, leaving its bottom padding white.
    for (y, row) in aligned.rows_mut().take(image_height as usize).enumerate() {
        let v = (y as f32 + 0.5) / image_height as f32;

        for (x, pixel) in row.enumerate() {
            let u = (x as f32 + 0.5) / width as f32;
            *pixel = imageops::sample_bilinear(image, u, v).expect("pixel center inside page");
        }
    }

    DynamicImage::ImageRgb8(aligned)
}

pub(super) enum PreparedPage {
    Kitty {
        protocol: SlicedProtocol,
        fallback: Buffer,
        id: NonZeroU32,
        uploaded: bool,
        recovery: Option<UploadRecovery>,
    },
    Herdr {
        image: HerdrPage,
        fallback: Buffer,
    },
    Halfblocks(Buffer),
    Fixed {
        protocol: SlicedProtocol,
        fallback: Buffer,
    },
}

#[derive(PartialEq, Eq)]
pub(super) enum UploadCheck {
    Waiting,
    Replayed,
    Settled,
    Failed,
}

impl PreparedPage {
    pub(super) fn needs_staged_upload(&self) -> bool {
        matches!(
            self,
            Self::Kitty {
                uploaded: false,
                recovery: Some(_),
                ..
            }
        )
    }

    pub(super) fn stage_upload(&mut self, writer: &mut impl Write) -> io::Result<()> {
        let Self::Kitty {
            protocol,
            uploaded,
            recovery,
            ..
        } = self
        else {
            return Ok(());
        };
        if *uploaded {
            return Ok(());
        }

        let Some(watch) = recovery.as_mut() else {
            return Ok(());
        };
        let Some(discarded) = watch.client.discarded_output() else {
            // The original viewer is gone. Leave the first upload to the
            // regular draw path for configurations without discard reporting.
            *recovery = None;
            return Ok(());
        };

        // Ratatui-image exposes the transfer as a prefix on the first cell.
        // Render that cell off-screen so the current viewport can stay visible.
        let area = Rect::new(0, 0, 1, 1);
        let mut buffer = Buffer::empty(area);
        SlicedImage::new(protocol, (0, 0).into()).render(area, &mut buffer);
        let symbol = buffer[area.as_position()].symbol();
        let (sequence, _) = symbol
            .split_once(KITTY_PLACEHOLDER)
            .expect("Kitty upload precedes the first placeholder");

        // A prior failed upload may have left the decoder waiting for its tail.
        finish_incomplete_upload(writer)?;
        writer.write_all(sequence.as_bytes())?;
        watch.watch_transfer(sequence, discarded);
        *uploaded = true;
        Ok(())
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, skip: u16, left: u16) {
        if area.is_empty() {
            return;
        }

        match self {
            Self::Herdr { .. } | Self::Halfblocks(_) => {
                self.draw_cell_raster(frame, area, skip, left);
            }
            Self::Fixed {
                protocol: SlicedProtocol::Sliced(rows),
                ..
            } => {
                // Each iTerm2 row has its own image. Limit the count after skipping
                // so a scrolled page cannot paint past the bottom of the pane.
                for (row_area, image) in area.rows().zip(rows.iter().skip(usize::from(skip))) {
                    frame.render_widget(Image::new(image), row_area);
                }
            }
            Self::Fixed { protocol, .. } | Self::Kitty { protocol, .. } => {
                let image = SlicedImage::new(protocol, (0, -(skip as i16)).into());
                frame.render_widget(image, area);
                if let Self::Kitty {
                    uploaded, recovery, ..
                } = self
                {
                    add_kitty_coordinates(frame, area, skip, left, recovery.as_mut());
                    *uploaded = true;
                }
            }
        }
    }

    pub(super) fn uploaded_id(&self) -> Option<NonZeroU32> {
        match self {
            Self::Kitty {
                id, uploaded: true, ..
            } => Some(*id),
            Self::Herdr { image, .. } => image.uploaded_id(),
            _ => None,
        }
    }

    // Match the temporary native placement when a dialog exposes the cell raster.
    pub(super) fn draw_zoom_preview(&self, frame: &mut Frame, area: Rect, slice: PageSlice) {
        let Self::Herdr { fallback, .. } = self else {
            unreachable!("only Herdr can scale a retained placement");
        };

        let source = slice.prepared_key.cells;
        let target = slice.key.cells;
        let source_column =
            |column| (u32::from(column) * u32::from(source.width) / u32::from(target.width)) as u16;

        let buffer = frame.buffer_mut();
        for row in 0..area.height {
            let y = slice.source_row(slice.skip + row, u32::from(source.height)) as u16;
            let y = y.min(source.height - 1);

            for column in 0..area.width {
                let x = source_column(slice.left + column);
                buffer[(area.x + column, area.y + row)] = fallback[(x, y)].clone();
            }
        }
    }

    pub(super) fn draw_cell_raster(&self, frame: &mut Frame, area: Rect, skip: u16, left: u16) {
        let cells = match self {
            Self::Kitty { fallback, .. }
            | Self::Herdr { fallback, .. }
            | Self::Fixed { fallback, .. }
            | Self::Halfblocks(fallback) => fallback,
        };

        let buffer = frame.buffer_mut();
        for row in 0..area.height {
            for column in 0..area.width {
                buffer[(area.x + column, area.y + row)] =
                    cells[(left + column, skip + row)].clone();
            }
        }
    }

    pub(super) fn check_upload(
        &mut self,
        writer: &mut impl Write,
        now: Instant,
    ) -> io::Result<UploadCheck> {
        match self {
            Self::Kitty {
                recovery: Some(recovery),
                ..
            } => recovery.check_upload(writer, now),
            _ => Ok(UploadCheck::Settled),
        }
    }
}

fn add_kitty_coordinates(
    frame: &mut Frame,
    area: Rect,
    skip: u16,
    left: u16,
    recovery: Option<&mut UploadRecovery>,
) {
    let buffer = frame.buffer_mut();
    let first = &buffer[area.as_position()];
    let Some((upload, identity)) = first.symbol().split_once(KITTY_PLACEHOLDER) else {
        return;
    };
    let Some(image_mark) = identity.chars().nth(2) else {
        return;
    };

    // Only a confirmed Ghostty viewer gets implicit columns. It reads each row's
    // origin and infers the rest, so scrolling changes just one cell per row.
    let implicit_columns = recovery.is_some();
    if !upload.is_empty()
        && let Some(recovery) = recovery
    {
        recovery.watch_upload(upload);
    }

    if implicit_columns && left == 0 {
        return;
    }

    // Ratatui-image puts the first upload before the top-left placeholder.
    // Keep that prefix when panning changes the first cell's source column.
    let mut symbol = String::new();
    if left > 0 {
        symbol.push_str(upload);
    }

    // At the left edge the library already wrote column zero on each row.
    let first_column = if left == 0 { 1 } else { 0 };
    let columns = if implicit_columns { 1 } else { area.width };

    for row in 0..area.height {
        let row_mark = KITTY_COORDINATES[usize::from(skip + row)];

        for column in first_column..columns {
            let column_mark = KITTY_COORDINATES[usize::from(left + column)];
            symbol.extend([KITTY_PLACEHOLDER, row_mark, column_mark, image_mark]);
            buffer[(area.x + column, area.y + row)].set_symbol(&symbol);
            symbol.clear();
        }
    }
}

impl KittyTerminal {
    fn prepare_page(&self, image: DynamicImage, cells: Size) -> io::Result<PreparedPage> {
        let fallback = native_image_fallback(&image, cells)?;
        let id = rand::random::<NonZeroU32>();
        let kitty = Kitty::new(image, cells, id.get(), self.tmux, self.compress, false)
            .map_err(io::Error::other)?;

        Ok(PreparedPage::Kitty {
            protocol: SlicedProtocol::Kitty(kitty),
            fallback,
            id,
            uploaded: false,
            recovery: self.recovery_client.clone().map(UploadRecovery::new),
        })
    }

    pub(super) fn delete(&self, writer: &mut impl Write, id: NonZeroU32) -> io::Result<()> {
        let command = GraphicsCommand::builder()
            .action(Action::Delete)
            .image_id(id.get())
            .delete_target(DeleteTarget::ById { free_data: true })
            .quiet(NO_PROTOCOL_REPLIES)
            .build();

        let sequence = command.serialize(&[]).map_err(io::Error::other)?;
        writer.write_all(wrap_passthrough(&sequence, self.tmux).as_bytes())
    }
}

pub(crate) fn sync_frame<W: Write>(
    writer: &mut W,
    passthrough: bool,
    draw: impl FnOnce(&mut W) -> io::Result<()>,
) -> io::Result<()> {
    if !passthrough {
        return writer.sync_update(draw)?;
    }

    // Keep the normal Crossterm ordering, including ending a failed draw.
    write_tmux_command(writer, BeginSynchronizedUpdate)?;
    let result = draw(writer);
    write_tmux_command(writer, EndSynchronizedUpdate)?;
    writer.flush()?;

    result
}

fn write_tmux_command(writer: &mut impl Write, command: impl TerminalCommand) -> io::Result<()> {
    let mut sequence = String::new();
    command
        .write_ansi(&mut sequence)
        .map_err(io::Error::other)?;

    writer.write_all(wrap_passthrough(&sequence, true).as_bytes())
}

fn wrap_passthrough(sequence: &str, tmux: bool) -> String {
    let (start, escape, end) = Parser::tmux_start_escape_end(tmux);

    format!("{start}{}{end}", sequence.replace(char::from(ESC), escape))
}

fn query_terminal(
    options: QueryStdioOptions,
) -> Option<(GraphicsBackend, Option<TmuxPassthrough>)> {
    let terminal_program = env::var("TERM_PROGRAM").unwrap_or_default();
    let in_herdr = terminal_program == "herdr";
    let in_tmux = !in_herdr
        && (terminal_program == "tmux"
            || env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
            || env::var_os("TMUX_PANE").is_some());

    if in_herdr || in_tmux {
        if Colored::ansi_color_disabled_memoized() {
            return None;
        }

        return detect_multiplexer(in_tmux, options);
    }

    Some((query_direct_terminal(options)?, None))
}

fn query_direct_terminal(options: QueryStdioOptions) -> Option<GraphicsBackend> {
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
            recovery_client: None,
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

fn detect_multiplexer(
    in_tmux: bool,
    options: QueryStdioOptions,
) -> Option<(GraphicsBackend, Option<TmuxPassthrough>)> {
    // These terminals can upload images but do not support Kitty placeholders.
    let incomplete_kitty_support = ["WEZTERM_EXECUTABLE", "KONSOLE_VERSION"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()));
    if incomplete_kitty_support {
        return None;
    }

    let (pane, passthrough) = if in_tmux {
        let pane = TmuxPane::current()?;
        let passthrough = pane.prepare_graphics()?;

        (Some(pane), passthrough)
    } else {
        (None, None)
    };

    let mut terminal =
        query_multiplexer(in_tmux, options).filter(|terminal| valid_cell_size(terminal.cell))?;
    // The client can arrive while tmux starts the app and runs the probe.
    terminal.recovery_client = pane.and_then(|pane| pane.graphics_client());

    let backend = if in_tmux {
        GraphicsBackend::Kitty(terminal)
    } else {
        GraphicsBackend::Herdr(terminal)
    };

    Some((backend, passthrough))
}

fn valid_cell_size(cell: FontSize) -> bool {
    cell.width > 0
        && cell.height > 0
        && u32::from(cell.width.max(cell.height)) <= MAX_FIT_WIDTH_PIXELS
}

#[cfg(not(unix))]
fn query_multiplexer(_: bool, _: QueryStdioOptions) -> Option<KittyTerminal> {
    None
}

#[cfg(unix)]
fn query_multiplexer(tmux: bool, options: QueryStdioOptions) -> Option<KittyTerminal> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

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
                recovery_client: None,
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

#[derive(Clone)]
struct TmuxPane {
    socket: String,
    id: String,
}

impl TmuxPane {
    fn current() -> Option<Self> {
        let id = env::var("TMUX_PANE").ok()?;
        let pane_number = id.strip_prefix('%')?;
        pane_number.parse::<u32>().ok()?;

        let session = env::var("TMUX").ok()?;

        // TMUX ends with the server PID and session index. The preceding socket
        // path selects the invoking pane's server even without a control tty.
        let socket = session.rsplitn(3, ',').nth(2)?.to_owned();
        Some(Self { socket, id })
    }

    fn prepare_graphics(&self) -> Option<Option<TmuxPassthrough>> {
        if self.option("-Apv")?.trim() == "all" {
            return Some(None);
        }

        if !self.option("-pv")?.trim().is_empty() || !self.has_ghostty_client()? {
            return None;
        }

        // "on" can drop uploads during a tmux redraw. -o installs "all" only
        // while the pane still has no explicit option of its own.
        self.run(&["set-option", "-po", "-t", &self.id, TMUX_PASSTHROUGH, "all"])?;

        Some(Some(TmuxPassthrough(self.clone())))
    }

    fn has_ghostty_client(&self) -> Option<bool> {
        let window = self.run(&["display-message", "-p", "-t", &self.id, "#{window_id}"])?;
        let clients = self.run(&["list-clients", "-F", "#{window_id} #{client_termname}"])?;
        let matching_client = format!("{} xterm-ghostty", window.trim());

        Some(clients.lines().any(|client| client == matching_client))
    }

    fn graphics_client(&self) -> Option<TmuxGraphicsClient> {
        let (pid, _) = self.sole_ghostty_viewer()?;

        Some(TmuxGraphicsClient {
            pane: self.clone(),
            pid,
        })
    }

    fn sole_ghostty_viewer(&self) -> Option<(u32, u64)> {
        let output = self.run(&[
            "display-message",
            "-p",
            "-t",
            &self.id,
            "#{window_id} #{window_panes}",
            ";",
            "list-clients",
            "-F",
            "#{window_id} #{client_termname} #{client_pid} #{client_discarded}",
        ])?;
        let (window_info, clients) = output.split_once('\n')?;
        let (window, pane_count) = window_info.split_once(' ')?;
        // A Ghostty client has one Kitty upload stream. A recovery final chunk
        // could end a different application's upload when the window is split.
        if pane_count != "1" {
            return None;
        }

        let mut viewers = clients.lines().filter_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(window)).then_some(fields)
        });
        let mut viewer = viewers.next()?;
        if viewers.next().is_some() || viewer.next() != Some("xterm-ghostty") {
            return None;
        }

        let pid = viewer.next()?.parse().ok()?;
        let discarded = viewer.next()?.parse().ok()?;
        Some((pid, discarded))
    }

    fn option(&self, flags: &str) -> Option<String> {
        self.run(&["show-options", flags, "-t", &self.id, TMUX_PASSTHROUGH])
    }

    fn run(&self, arguments: &[&str]) -> Option<String> {
        let output = Command::new("tmux")
            .args(["-S", &self.socket])
            .args(arguments)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }

        String::from_utf8(output.stdout).ok()
    }
}

#[derive(Clone)]
pub(super) struct TmuxGraphicsClient {
    pane: TmuxPane,
    pid: u32,
}

impl TmuxGraphicsClient {
    fn discarded_output(&self) -> Option<u64> {
        let (pid, discarded) = self.pane.sole_ghostty_viewer()?;
        (pid == self.pid).then_some(discarded)
    }
}

pub(super) struct UploadRecovery {
    client: TmuxGraphicsClient,
    pending: Option<PendingUpload>,
}

struct PendingUpload {
    sequence: String,
    discarded: u64,
    check_at: Instant,
    expires_at: Instant,
    remaining: u8,
    waiting_for_quiet: bool,
}

impl UploadRecovery {
    fn new(client: TmuxGraphicsClient) -> Self {
        Self {
            client,
            pending: None,
        }
    }

    fn watch_upload(&mut self, sequence: &str) {
        if let Some(discarded) = self.client.discarded_output() {
            self.watch_transfer(sequence, discarded);
        }
    }

    fn watch_transfer(&mut self, sequence: &str, discarded: u64) {
        let now = Instant::now();
        self.pending = Some(PendingUpload {
            sequence: sequence.to_owned(),
            discarded,
            check_at: now + TMUX_UPLOAD_CHECK_INTERVAL,
            expires_at: now + TMUX_UPLOAD_RECOVERY_WINDOW,
            remaining: MAX_TMUX_UPLOAD_REPLAYS,
            waiting_for_quiet: false,
        });
    }

    fn check_upload(&mut self, writer: &mut impl Write, now: Instant) -> io::Result<UploadCheck> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now < pending.check_at)
        {
            return Ok(UploadCheck::Waiting);
        }

        let Some(mut pending) = self.pending.take() else {
            return Ok(UploadCheck::Settled);
        };
        let Some(discarded) = self.client.discarded_output() else {
            return Ok(UploadCheck::Failed);
        };
        if discarded == pending.discarded && !pending.waiting_for_quiet {
            return Ok(UploadCheck::Settled);
        }
        if now >= pending.expires_at || pending.remaining == 0 {
            return Ok(UploadCheck::Failed);
        }

        if discarded != pending.discarded {
            // Sending another large upload while tmux is still discarding
            // output makes it take longer for the client to catch up.
            pending.discarded = discarded;
            pending.waiting_for_quiet = true;
            pending.check_at = now + TMUX_UPLOAD_CHECK_INTERVAL;
            self.pending = Some(pending);
            return Ok(UploadCheck::Waiting);
        }

        finish_incomplete_upload(writer)?;
        writer.write_all(pending.sequence.as_bytes())?;
        // The discarded output can include the end of the original frame.
        // Release Ghostty even if the reader gets no further input.
        write_tmux_command(writer, EndSynchronizedUpdate)?;

        pending.remaining -= 1;
        pending.waiting_for_quiet = false;
        pending.check_at = Instant::now() + TMUX_UPLOAD_CHECK_INTERVAL;
        self.pending = Some(pending);

        Ok(UploadCheck::Replayed)
    }
}

fn finish_incomplete_upload(writer: &mut impl Write) -> io::Result<()> {
    // Ghostty treats new transmissions as continuations until it receives a
    // final chunk. Tmux may have lost that chunk along with the page.
    let sequence = GraphicsCommand::builder()
        .more_data(false)
        .quiet(NO_PROTOCOL_REPLIES)
        .build()
        .serialize(&[])
        .map_err(io::Error::other)?;

    writer.write_all(wrap_passthrough(&sequence, true).as_bytes())
}

// Keep passthrough available until both the reader and the previews have sent
// their final image deletions. Dropping a failed probe also restores inheritance.
pub(super) struct TmuxPassthrough(TmuxPane);

impl Drop for TmuxPassthrough {
    fn drop(&mut self) {
        let pane = &self.0;
        let still_enabled = format!("#{{==:#{{{TMUX_PASSTHROUGH}}},all}}");
        let inherit = format!("set-option -pu -t {} {TMUX_PASSTHROUGH}", pane.id);

        // Check and restore in the same tmux command queue so a newer "off"
        // or "on" override survives the reader's cleanup.
        let _ = pane.run(&["if-shell", "-F", "-t", &pane.id, &still_enabled, &inherit]);
    }
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::fit_reader_pixels;

    #[test]
    fn fitting_a_cached_page_preserves_pixel_centers_and_bottom_padding() {
        let source = RgbImage::from_fn(4, 4, |x, y| Rgb([60 * x as u8, 60 * y as u8, 0]));

        let exact = fit_reader_pixels(&source, 4, 4, 4);
        assert_eq!(exact.as_rgb8(), Some(&source));

        let smaller = fit_reader_pixels(&source, 3, 4, 3).into_rgb8();
        assert_eq!(smaller.dimensions(), (3, 4));
        assert_eq!(smaller[(1, 1)], Rgb([90, 90, 0]));
        assert_eq!(smaller[(1, 3)], Rgb([255; 3]));
    }
}
