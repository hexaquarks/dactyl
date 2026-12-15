use ratatui::{Frame, style::Color};

use crate::page_graphics::KITTY_PLACEHOLDER;
use crate::theme::BACKDROP_CHANNEL_DIVISOR;
use crate::workspace::{
    Workspace, actions::Menu, confirmation::Confirmation, notebook_capture::Capture,
    settings::SettingsDialog, shortcut_help::ShortcutHelp,
};

enum Overlay<'a> {
    Provider,
    Inbox,
    NotebookCapture(&'a Capture),
    Settings(&'a SettingsDialog),
    Shortcuts(&'a ShortcutHelp),
    Actions(&'a Menu),
    Questions,
    Project,
    Confirmation(&'a Confirmation),
}

impl Workspace {
    pub(in crate::workspace) fn overlay_open(&self) -> bool {
        self.open_overlays().next().is_some()
    }

    fn open_overlays(&self) -> impl Iterator<Item = Overlay<'_>> {
        [
            self.assistant
                .provider_dialog_open()
                .then_some(Overlay::Provider),
            self.notebook.capture.as_ref().map(Overlay::NotebookCapture),
            self.inbox_overlay_open().then_some(Overlay::Inbox),
            self.settings.as_ref().map(Overlay::Settings),
            self.shortcuts.as_ref().map(Overlay::Shortcuts),
            self.actions.as_ref().map(Overlay::Actions),
            self.questions.overlay_open().then_some(Overlay::Questions),
            self.project_ui.has_dialog().then_some(Overlay::Project),
            self.confirmation.as_ref().map(Overlay::Confirmation),
        ]
        .into_iter()
        .flatten()
    }
}

pub(super) fn draw(frame: &mut Frame, workspace: &Workspace, layout: &super::WorkspaceLayout) {
    let mut overlays = workspace.open_overlays().peekable();

    while let Some(overlay) = overlays.next() {
        if overlays.peek().is_none() {
            // Fade the workspace and any visible parent dialog together.
            dim_backdrop(frame);
        }

        match overlay {
            Overlay::Provider => {
                let pane = layout.content_pane(layout.chat);
                let chat = super::chat_pane_content(workspace, pane);
                workspace.assistant.draw_provider_dialog(frame, chat);
            }
            Overlay::Inbox => workspace.draw_inbox_overlay(frame),
            Overlay::NotebookCapture(capture) => capture.draw(frame),
            Overlay::Settings(dialog) => dialog.draw(frame),
            Overlay::Shortcuts(help) => help.draw(frame),
            Overlay::Actions(menu) => menu.draw(frame),
            Overlay::Questions => workspace.questions.draw_overlay(frame, frame.area()),
            Overlay::Project => workspace
                .project_ui
                .draw_dialog(frame, workspace.dashboard.saved()),
            Overlay::Confirmation(dialog) => dialog.draw(frame),
        }
    }
}

fn dim_backdrop(frame: &mut Frame) {
    for cell in &mut frame.buffer_mut().content {
        // Kitty uses the foreground as the image ID. The cover pixels are already dimmed.
        if !cell.symbol().starts_with(KITTY_PLACEHOLDER) {
            cell.fg = dim_color(cell.fg);
        }
        cell.bg = dim_color(cell.bg);
    }
}

fn dim_color(color: Color) -> Color {
    match color {
        Color::Rgb(red, green, blue) => Color::Rgb(
            red / BACKDROP_CHANNEL_DIVISOR,
            green / BACKDROP_CHANNEL_DIVISOR,
            blue / BACKDROP_CHANNEL_DIVISOR,
        ),
        // Transparent cells still inherit the terminal's color.
        color => color,
    }
}
