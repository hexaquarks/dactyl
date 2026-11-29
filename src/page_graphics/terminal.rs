use std::{
    env,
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
        let picker = Picker::from_query_stdio_with_options(options).ok()?;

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

        let tmux = picker.tmux_detected();
        if tmux && !enable_tmux_graphics() {
            return None;
        }

        Some(Self {
            cell,
            tmux,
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

fn enable_tmux_graphics() -> bool {
    let Some(pane) = env::var_os("TMUX_PANE") else {
        return false;
    };

    // tmux can discard an upload while redrawing if passthrough is only set to "on".
    Command::new("tmux")
        .args(["set-option", "-p", "-t"])
        .arg(pane)
        .args(["allow-passthrough", "all"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
