use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    text::Line,
    widgets::{Block, BorderType, Clear, Paragraph},
};

use crate::{paper::Paper, theme};

use super::{Focus, Workspace, text::truncate};

const MENU_WIDTH: u16 = 68;
const MENU_MARGIN: Margin = Margin::new(2, 1);
const HEADER_ROWS: u16 = 3;

#[derive(Clone, Copy)]
pub(super) enum Source {
    Saved,
    Browse,
    ReaderPdf,
    ReaderNotes,
    ReaderChat,
}

pub(super) struct Target {
    pub(super) paper: Paper,
    pub(super) source: Source,
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    SaveToLibrary,
    RetryLibraryMembership,
}

impl Command {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::SaveToLibrary => "Save to library",
            Self::RetryLibraryMembership => "Retry adding paper to library",
        }
    }
}

pub(super) struct Menu {
    target: Target,
    commands: Vec<Command>,
    selected: usize,
}

enum Outcome {
    Cancel,
    Run(Command),
}

impl Menu {
    fn layout(&self, screen: Rect) -> (Rect, Rect) {
        let width = screen.width.min(MENU_WIDTH);
        let height = screen
            .height
            .min(2 + HEADER_ROWS + self.commands.len() as u16);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let inner = if area.width >= 8 && area.height >= 3 {
            area.inner(MENU_MARGIN)
        } else {
            area
        };

        (area, inner)
    }

    fn rows(&self, inner: Rect) -> (Rect, usize) {
        let header = HEADER_ROWS.min(inner.height.saturating_sub(1));
        let rows = Rect {
            y: inner.y + header,
            height: inner.height - header,
            ..inner
        };
        let first = (self.selected + 1).saturating_sub(usize::from(rows.height));
        (rows, first)
    }

    fn handle(&mut self, event: Event, screen: Rect) -> Option<Outcome> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return Some(Outcome::Cancel),
                KeyCode::Enter => return Some(Outcome::Run(self.commands[self.selected])),
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected = self.selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.selected = (self.selected + 1).min(self.commands.len() - 1);
                }
                _ => {}
            },
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let (_, inner) = self.layout(screen);
                let (rows, first) = self.rows(inner);
                if rows.contains(Position::new(mouse.column, mouse.row))
                    && let Some(&command) =
                        self.commands.get(first + usize::from(mouse.row - rows.y))
                {
                    return Some(Outcome::Run(command));
                }
            }
            _ => {}
        }

        None
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let (area, inner) = self.layout(frame.area());
        let (rows, first) = self.rows(inner);
        frame.render_widget(Clear, area);

        let surface = Block::default().style(theme::dialog());
        if area == inner {
            frame.render_widget(surface, area);
        } else {
            frame.render_widget(
                surface
                    .borders(ratatui::widgets::Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .title(" Actions ")
                    .border_style(theme::dialog_title()),
                area,
            );
        }

        let header_height = rows.y - inner.y;
        if header_height > 0 {
            let title = truncate(&self.target.paper.title, usize::from(inner.width));
            let id = self.target.paper.id.to_string();
            frame.render_widget(
                Paragraph::new(vec![Line::raw(title), Line::styled(id, theme::muted())]),
                Rect {
                    height: header_height,
                    ..inner
                },
            );
        }

        for (row, command) in self
            .commands
            .iter()
            .enumerate()
            .skip(first)
            .take(usize::from(rows.height))
        {
            let selected = row == self.selected;
            let style = if selected {
                theme::dialog().fg(theme::BACKGROUND).bg(theme::ACCENT)
            } else {
                theme::dialog()
            };
            let line = if selected {
                format!("{} {}", theme::LIST_POINTER, command.label())
            } else {
                format!("  {}", command.label())
            };
            frame.render_widget(
                Paragraph::new(line).style(style),
                Rect {
                    y: rows.y + (row - first) as u16,
                    height: 1,
                    ..rows
                },
            );
        }
    }
}

impl Workspace {
    pub(super) fn action_target(&self) -> Option<(&Paper, Source)> {
        if self.browse.is_some() {
            if self.focus.get() != Focus::Content || !self.discovery.actions_available() {
                return None;
            }
            return self
                .discovery
                .selected_paper()
                .map(|paper| (paper, Source::Browse));
        }

        let focus = self.focus.get();
        if focus == Focus::Navigation || self.dashboard.editing_filter() {
            return None;
        }
        if let Some(reader) = &self.reader {
            reader.document()?;
            let source = match focus {
                Focus::Content => Source::ReaderPdf,
                _ if self.notes.visible => Source::ReaderNotes,
                _ => Source::ReaderChat,
            };
            return Some((&reader.paper, source));
        }

        self.dashboard
            .openable_paper()
            .map(|paper| (paper, Source::Saved))
    }

    pub(super) fn available_actions(&self, paper: &Paper, source: Source) -> Vec<Command> {
        if self.dashboard.note_membership_failed(&paper.id) {
            return vec![Command::RetryLibraryMembership];
        }
        if self.dashboard.save_status(&paper.id).is_some() {
            return Vec::new();
        }

        match source {
            Source::Browse | Source::ReaderPdf | Source::ReaderNotes | Source::ReaderChat => {
                vec![Command::SaveToLibrary]
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn execute_action(&mut self, command: Command, target: Target) {
        match (command, target.source) {
            (Command::SaveToLibrary, Source::Saved) => {}
            (Command::SaveToLibrary | Command::RetryLibraryMembership, _) => {
                let from_note = matches!(command, Command::RetryLibraryMembership)
                    || self.dashboard.note_membership_failed(&target.paper.id);
                self.ensure_paper_membership(target.paper, from_note);
            }
        }
    }

    pub(super) fn retry_browse_note_membership(&mut self) {
        if let Some(paper) = self.discovery.selected_paper()
            && self.dashboard.note_membership_failed(&paper.id)
        {
            let target = Target {
                paper: paper.clone(),
                source: Source::Browse,
            };
            self.execute_action(Command::RetryLibraryMembership, target);
        }
    }

    pub(super) fn open_actions(&mut self) {
        let Some((paper, source)) = self.action_target() else {
            return;
        };
        let commands = self.available_actions(paper, source);
        if commands.is_empty() {
            return;
        }

        let target = Target {
            paper: paper.clone(),
            source,
        };
        self.actions = Some(Menu {
            target,
            commands,
            selected: 0,
        });
        self.graphics.get_mut().set_occluded(true);
    }

    pub(super) fn handle_actions(&mut self, event: Event, screen: Rect) -> bool {
        let Some(menu) = &mut self.actions else {
            return false;
        };

        if let Some(outcome) = menu.handle(event, screen) {
            let menu = self.actions.take().expect("Actions owns this event");
            if let Outcome::Run(command) = outcome {
                self.execute_action(command, menu.target);
            }
        }

        true
    }
}
