use std::{
    io,
    path::{Path, PathBuf},
};

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Position, Rect},
    text::Line,
    widgets::{Block, BorderType, Clear, Paragraph},
};
use serde::{Deserialize, Serialize};

use super::{Workspace, workspace_state};
use crate::theme;

const DIALOG_WIDTH: u16 = 42;
const DIALOG_HEIGHT: u16 = 11;
const DIALOG_MARGIN: Margin = Margin::new(2, 1);
const CONTENT_ROWS_WITH_ERROR: u16 = 6;
const SPACIOUS_CONTENT_HEIGHT: u16 = 7;
const BUTTON_PADDING: u16 = 2;
const CANCEL_LABEL: &str = "Cancel";
const APPLY_LABEL: &str = "Apply";
const KEYBINDINGS_LABEL: &str = "Keybindings";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorInputMode {
    #[default]
    Standard,
    Vim,
}

impl EditorInputMode {
    fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Vim => "Vim",
        }
    }

    fn toggle(self) -> Self {
        match self {
            Self::Standard => Self::Vim,
            Self::Vim => Self::Standard,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct EditorSettings {
    #[serde(default)]
    pub(super) input_mode: EditorInputMode,
}

impl EditorSettings {
    pub(super) fn path(library: &Path) -> PathBuf {
        workspace_state::profile_path(library, "editor-settings.json")
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Control {
    InputMode,
    Cancel,
    Apply,
    Keybindings,
}

impl Control {
    fn next(self, reverse: bool) -> Self {
        use Control::*;

        match (self, reverse) {
            (InputMode, false) | (Apply, true) => Cancel,
            (Cancel, false) | (Keybindings, true) => Apply,
            (Apply, false) | (InputMode, true) => Keybindings,
            (Keybindings, false) | (Cancel, true) => InputMode,
        }
    }
}

pub(super) struct SettingsDialog {
    mode: EditorInputMode,
    focus: Control,
    save_failed: bool,
}

pub(super) enum SettingsAction {
    Cancel,
    Apply(EditorInputMode),
    Keybindings,
}

struct SettingsLayout {
    dialog: Rect,
    editor: Rect,
    label: Rect,
    modes: [Rect; 2],
    error: Rect,
    cancel: Rect,
    apply: Rect,
    keybindings: Rect,
}

impl SettingsLayout {
    fn new(screen: Rect, save_failed: bool) -> Self {
        let width = screen.width.min(DIALOG_WIDTH);
        let height = screen.height.min(DIALOG_HEIGHT);
        let dialog = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let inner = dialog.inner(DIALOG_MARGIN);

        let spacious = inner.height >= SPACIOUS_CONTENT_HEIGHT;
        // Reuse the section heading row before sacrificing a control in a short terminal.
        let error_replaces_heading = save_failed && inner.height < CONTENT_ROWS_WITH_ERROR;
        let error_height = u16::from(save_failed && !error_replaces_heading);
        let gap_height = u16::from(spacious);
        let keybindings_width = KEYBINDINGS_LABEL.len() as u16 + BUTTON_PADDING;
        let cancel_width = CANCEL_LABEL.len() as u16 + BUTTON_PADDING;
        let apply_width = APPLY_LABEL.len() as u16 + BUTTON_PADDING;
        let button_gaps = 2;
        let stacked = inner.width < keybindings_width + cancel_width + apply_width + button_gaps;

        let [editor, _, label, modes, _, error, actions, extra_row] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(gap_height),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(error_height),
            Constraint::Length(1),
            Constraint::Length(u16::from(stacked)),
        ])
        .areas(inner);

        let modes = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
            .spacing(1)
            .areas(modes);
        let [_, cancel, apply] = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(cancel_width),
            Constraint::Length(apply_width),
        ])
        .spacing(1)
        .areas(actions);
        let [keybindings, _] =
            Layout::horizontal([Constraint::Length(keybindings_width), Constraint::Min(0)])
                .areas(if stacked { extra_row } else { actions });

        let (editor, error) = if error_replaces_heading {
            (Rect::default(), editor)
        } else {
            (editor, error)
        };

        Self {
            dialog,
            editor,
            label,
            modes,
            error,
            cancel,
            apply,
            keybindings,
        }
    }
}

impl SettingsDialog {
    pub(super) fn new(mode: EditorInputMode) -> Self {
        Self {
            mode,
            focus: Control::InputMode,
            save_failed: false,
        }
    }

    pub(super) fn handle(&mut self, event: Event, screen: Rect) -> Option<SettingsAction> {
        match event {
            Event::Key(key) if key.modifiers == KeyModifiers::SHIFT && key.code == KeyCode::Tab => {
                self.focus = self.focus.next(true);
            }
            Event::Key(key) if key.modifiers.is_empty() || key.code == KeyCode::BackTab => {
                return self.handle_key(key.code);
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                return self.handle_click(screen, Position::new(mouse.column, mouse.row));
            }
            _ => {}
        }

        None
    }

    fn handle_key(&mut self, key: KeyCode) -> Option<SettingsAction> {
        match key {
            KeyCode::Esc => return Some(SettingsAction::Cancel),
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
                self.focus = self.focus.next(false);
            }
            KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
                self.focus = self.focus.next(true);
            }
            KeyCode::Left | KeyCode::Char('h') if self.focus == Control::InputMode => {
                self.mode = EditorInputMode::Standard;
            }
            KeyCode::Right | KeyCode::Char('l') if self.focus == Control::InputMode => {
                self.mode = EditorInputMode::Vim;
            }
            KeyCode::Enter | KeyCode::Char(' ') => return self.activate(),
            _ => {}
        }

        None
    }

    fn handle_click(&mut self, screen: Rect, point: Position) -> Option<SettingsAction> {
        let layout = SettingsLayout::new(screen, self.save_failed);
        let [standard, vim] = layout.modes;

        if standard.contains(point) {
            self.focus = Control::InputMode;
            self.mode = EditorInputMode::Standard;
        } else if vim.contains(point) {
            self.focus = Control::InputMode;
            self.mode = EditorInputMode::Vim;
        } else if layout.cancel.contains(point) {
            return Some(SettingsAction::Cancel);
        } else if layout.apply.contains(point) {
            self.focus = Control::Apply;
            return self.activate();
        } else if layout.keybindings.contains(point) {
            self.focus = Control::Keybindings;
            return self.activate();
        }

        None
    }

    fn activate(&mut self) -> Option<SettingsAction> {
        match self.focus {
            Control::InputMode => {
                self.mode = self.mode.toggle();
                None
            }
            Control::Cancel => Some(SettingsAction::Cancel),
            Control::Apply => Some(SettingsAction::Apply(self.mode)),
            Control::Keybindings => Some(SettingsAction::Keybindings),
        }
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let layout = SettingsLayout::new(frame.area(), self.save_failed);
        let [standard, vim] = layout.modes;
        hover.paint_all(
            frame,
            [
                standard,
                vim,
                layout.cancel,
                layout.apply,
                layout.keybindings,
            ],
        );
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let layout = SettingsLayout::new(frame.area(), self.save_failed);

        frame.render_widget(Clear, layout.dialog);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(Line::styled(" Settings ", theme::title(true)))
                .border_style(theme::focus_rail(true))
                .style(theme::dialog()),
            layout.dialog,
        );
        frame.render_widget(
            Line::styled("Editor", theme::page_title(true)),
            layout.editor,
        );
        frame.render_widget(
            Line::styled("Input mode", theme::title(false)),
            layout.label,
        );

        for (area, mode) in layout
            .modes
            .into_iter()
            .zip([EditorInputMode::Standard, EditorInputMode::Vim])
        {
            let selected = mode == self.mode;
            let focused = selected && self.focus == Control::InputMode;
            let label = if selected {
                format!("[{}]", mode.label())
            } else {
                mode.label().to_owned()
            };

            draw_control(frame, area, &label, focused);
        }

        draw_control(
            frame,
            layout.cancel,
            CANCEL_LABEL,
            self.focus == Control::Cancel,
        );
        draw_control(
            frame,
            layout.apply,
            APPLY_LABEL,
            self.focus == Control::Apply,
        );
        draw_control(
            frame,
            layout.keybindings,
            KEYBINDINGS_LABEL,
            self.focus == Control::Keybindings,
        );

        if self.save_failed {
            let style = theme::title(false).fg(theme::ERROR);
            frame.render_widget(Line::styled("Could not save settings", style), layout.error);
        }
    }
}

fn draw_control(frame: &mut Frame, area: Rect, label: &str, focused: bool) {
    let style = if focused {
        theme::primary_action()
    } else {
        theme::title(false).bg(theme::SELECTION)
    };
    frame.render_widget(
        Paragraph::new(label)
            .alignment(Alignment::Center)
            .style(style),
        area,
    );
}

impl Workspace {
    /// Return the active profile preference, including only changes saved with Apply.
    pub fn editor_input_mode(&self) -> EditorInputMode {
        self.editor_settings.input_mode
    }

    fn apply_editor_input_mode(&mut self, mode: EditorInputMode) -> io::Result<()> {
        if mode == self.editor_input_mode() {
            return Ok(());
        }

        let settings = EditorSettings { input_mode: mode };
        if let Some(path) = &self.editor_settings_path {
            workspace_state::save(path, &settings)?;
        }

        self.editor_settings = settings;
        self.all_notes.editor.reset_input_mode();
        self.notes.reset_input_mode();
        self.notebook.set_input_mode(mode);

        Ok(())
    }

    pub(super) fn handle_settings(&mut self, event: Event, screen: Rect) -> bool {
        let Some(dialog) = &mut self.settings else {
            return false;
        };

        match dialog.handle(event, screen) {
            Some(SettingsAction::Cancel) => self.settings = None,
            Some(SettingsAction::Apply(mode)) => {
                if self.apply_editor_input_mode(mode).is_ok() {
                    self.settings = None;
                } else if let Some(dialog) = &mut self.settings {
                    dialog.save_failed = true;
                }
            }
            Some(SettingsAction::Keybindings) => self.open_shortcut_help(),
            None => {}
        }

        true
    }
}
