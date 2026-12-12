use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
};

use crate::{
    scrollbar::{ListRows, is_wheel},
    theme,
    workspace::{
        Focus, Workspace,
        library::{paper_list_body, paper_list_heading, row},
        sidebar::Destination,
        text::truncate,
        view::{PaneFooter, StatusCommand, below_header, draw_empty_state},
    },
};

use super::{AllNotes, Entry, Mode, Source, TITLE};

const ENTRY_ROWS: u16 = 4;
const MIN_LIST_ROWS: u16 = 3;
const DATE_GAP: usize = 2;

impl Workspace {
    pub(in crate::workspace) fn note_controls(&self, footer: &mut PaneFooter) {
        let notes = &self.all_notes;
        let mut add = |key, hint, label| {
            let command = StatusCommand::Key(key);
            if key == KeyCode::Enter {
                footer.open_shortcut(label);
            } else {
                footer.push(theme::shortcuts(&[(hint, label)]), Some(command));
            }
        };

        match &notes.mode {
            Mode::Edit { .. } => {
                add(
                    KeyCode::Esc,
                    "Esc",
                    notes.editor.vim_escape_label().unwrap_or("Back"),
                );
                return;
            }
            Mode::Search(_) => {
                add(KeyCode::Enter, "Enter", "Apply");
                add(KeyCode::Esc, "Esc", "Cancel");
                return;
            }
            _ => {}
        }

        let list = matches!(notes.mode, Mode::List);
        if let Some(entry) = notes.selected().filter(|_| notes.pending.is_none()) {
            if list {
                add(KeyCode::Enter, "Enter", "Preview");
            }
            match &entry.source {
                Source::Paper(_) => {
                    add(KeyCode::Char('e'), "e", "Edit");
                    add(KeyCode::Char('p'), "p", "Paper");
                }
                Source::Notebook(id) if self.notebook_target(*id).is_some() => {
                    add(KeyCode::Char('e'), "e", "Edit");
                }
                _ => {}
            }
        }

        if list {
            add(KeyCode::Char('/'), "/", "Search");
            if notes.behind.is_none() {
                add(KeyCode::Char('t'), "t", "Type");
                if !notes.catalog.projects.records().is_empty() {
                    add(KeyCode::Char('f'), "f", "Project");
                }
            }
            if notes.catalog.warning.is_some() {
                add(KeyCode::Char('r'), "r", "Retry");
            }
        }
        if !list || notes.behind.is_some() {
            add(KeyCode::Esc, "Esc", "Back");
        }
    }

    pub(in crate::workspace) fn draw_notes(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let notes = &self.all_notes;
        notes.hits.borrow_mut().clear();
        let header = paper_list_heading(area);
        let title = match &notes.mode {
            Mode::Edit { title, .. } => title,
            Mode::Preview(_) => notes.selected().map_or(TITLE, |entry| &entry.title),
            Mode::Search(_) => "Search notes",
            Mode::List => TITLE,
        };
        let title = truncate(title, usize::from(header.width));
        let heading = Line::styled(title, theme::page_title(focused));
        if area.height > 1 {
            let mut heading = Destination::AllNotes.heading(heading, header.width);
            if matches!(notes.mode, Mode::List) && notes.pending.is_none() {
                let count = notes.results.len();
                let noun = if count == 1 { "note" } else { "notes" };
                let total = format!("  {count} {noun}");
                if heading.width() + total.len() <= usize::from(header.width) {
                    heading.push_span(Span::styled(total, theme::muted()));
                }
            }
            frame.render_widget(heading, header);
        }

        let body = paper_list_body(area, u16::from(area.height > 1));
        match &notes.mode {
            Mode::Edit { .. } => {
                notes.editor.draw(
                    frame,
                    paper_list_heading(body),
                    focused,
                    None,
                    self.editor_input_mode(),
                );
            }
            Mode::Preview(preview) => {
                preview
                    .borrow_mut()
                    .draw(frame, paper_list_heading(body), focused);
            }
            _ => notes.draw_list(frame, body, focused, self),
        }
    }

    pub(in crate::workspace) fn notes_mouse(&mut self, mouse: MouseEvent, pane: Rect) -> bool {
        let point = Position::new(mouse.column, mouse.row);
        let mode = self.editor_input_mode();
        let notes = &mut self.all_notes;
        if let Mode::Preview(preview) = &mut notes.mode {
            if preview.get_mut().scrollbar_mouse(mouse) {
                return true;
            }
        } else if matches!(notes.mode, Mode::List | Mode::Search(_))
            && notes.scroll.get_mut().mouse(mouse).is_some()
        {
            return true;
        }

        if !pane.contains(point) {
            return false;
        }
        if is_wheel(mouse) {
            return match &mut notes.mode {
                Mode::Preview(preview) => {
                    preview.get_mut().mouse(mouse);
                    true
                }
                Mode::Edit { .. } => notes.editor.scroll(mouse, mode),
                _ => notes.scroll.get_mut().wheel(mouse),
            };
        }

        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if matches!(notes.mode, Mode::List)
                && let Some((_, index)) = notes
                    .hits
                    .get_mut()
                    .iter()
                    .find(|(area, _)| area.contains(point))
            {
                notes.selected = *index;
                self.open_note(false);
            }
            self.focus_pane(Focus::Content);
            return true;
        }
        false
    }
}

impl AllNotes {
    pub(in crate::workspace) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
        if let Mode::Preview(preview) = &mut self.mode {
            preview.get_mut().cancel_drag();
        }
    }

    fn draw_list(&self, frame: &mut Frame, mut area: Rect, focused: bool, workspace: &Workspace) {
        if self.pending.is_some() {
            draw_empty_state(frame, paper_list_heading(area), "Loading notes…");
            return;
        }

        if area.height > 1 {
            let scope = paper_list_heading(area);
            if let Mode::Search(field) = &self.mode {
                field.draw(frame, Rect { height: 1, ..scope }, focused);
            } else {
                let project = self
                    .project
                    .and_then(|id| self.catalog.projects.get(id))
                    .map_or("All projects", |project| project.name());
                let mut label = format!("{}  |  {project}", self.kind.label());
                if !self.query.is_empty() {
                    label = format!("“{}”  |  {label}", self.query);
                }
                frame.render_widget(
                    Line::styled(truncate(&label, usize::from(scope.width)), theme::muted()),
                    scope,
                );
            }
            area = below_header(area, 1);
        }
        if let Some(warning) = &self.catalog.warning {
            frame.render_widget(
                Line::styled(warning.as_str(), theme::attention(true)),
                paper_list_heading(area),
            );
            area = below_header(area, 1);
        }

        if self.results.is_empty() {
            let message = if self.catalog.notes.is_empty() {
                "No notes yet"
            } else {
                "No matching notes"
            };
            draw_empty_state(frame, paper_list_heading(area), message);
            return;
        }

        if area.height > ENTRY_ROWS + MIN_LIST_ROWS {
            area = below_header(area, 1);
        }
        if area.is_empty() {
            return;
        }
        // Omit inter-row gaps when they would displace the second result.
        let height = if area.height < ENTRY_ROWS * 2 {
            MIN_LIST_ROWS.min(area.height)
        } else {
            ENTRY_ROWS
        };
        let mut scroll = self.scroll.borrow_mut();
        let rows = ListRows::new(
            std::iter::repeat_n(usize::from(height), self.results.len()),
            area.height,
        );
        let body = rows.body(area);
        let window = scroll.visible(&rows, Some(self.selected));
        for (offset, index) in window.clone().enumerate() {
            let slot = Rect::new(body.x, body.y + offset as u16 * height, body.width, height);
            let bounds = Rect {
                height: height.min(MIN_LIST_ROWS),
                ..slot
            };
            self.hits.borrow_mut().push((bounds, index));
            let selection = row::Selection::new(index == self.selected, focused);
            let entry = &self.catalog.notes[self.results[index]];
            entry.draw(frame, bounds, selection);
            if !workspace.overlay_open() {
                workspace.hover.borrow().paint_row(frame, bounds);
            }
        }
        scroll.draw(frame, area, rows, window.start, focused);
    }
}

impl Entry {
    fn draw(&self, frame: &mut Frame, area: Rect, selection: row::Selection) {
        selection.draw(frame, area);
        let inset = row::CONTENT_INSET.min(area.width.saturating_sub(1));
        let width = usize::from((area.width - inset).saturating_sub(theme::PANEL_PADDING));
        let mut lines = area.rows().map(|line| Rect {
            x: area.x + inset,
            width: width as u16,
            ..line
        });
        if let Some(title) = lines.next() {
            let text = truncate(&self.title, width);
            frame.render_widget(Line::styled(text, selection.title()), title);
        }

        if let Some(metadata) = lines.next() {
            let label = match &self.source {
                Source::Paper(paper) => format!("Paper  |  {}", paper.id),
                Source::Notebook(_) => "Project notebook".to_owned(),
            };
            let date = self.modified.date().to_string();
            let mut line = Line::default();
            if width >= date.len() + DATE_GAP + "Paper".len() {
                let space = width - date.len();
                let text = truncate(&label, space - DATE_GAP);
                line.push_span(Span::styled(text, Style::new().fg(theme::ACCENT)));
                line.push_span(" ".repeat(space - line.width()));
                line.push_span(Span::styled(date, Style::new().fg(theme::METADATA)));
            } else {
                line.push_span(Span::styled(truncate(&label, width), theme::muted()));
            }
            frame.render_widget(line, metadata);
        }
        if let Some(excerpt) = lines.next() {
            let text = self
                .text
                .lines()
                .map(|line| line.trim().trim_start_matches(['#', '>', ' ']))
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            frame.render_widget(Line::styled(truncate(text, width), theme::muted()), excerpt);
        }
    }
}
