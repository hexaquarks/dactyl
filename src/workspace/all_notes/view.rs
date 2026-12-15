use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Block,
};

use crate::{
    scrollbar::{ListRows, Scroll, is_wheel},
    theme,
    workspace::{
        Focus, Workspace,
        library::{paper_list_body, paper_list_heading, row},
        sidebar::Destination,
        text::{project_label, truncate},
        view::{PaneFooter, StatusCommand, below_header, draw_empty_state, draw_footer_rule},
    },
};

use super::{AllNotes, Entry, Mode, Source, TITLE};

const ENTRY_ROWS: u16 = 4;
const MIN_LIST_ROWS: u16 = 3;
const DATE_GAP: usize = 2;
const HEADER_GAP: u16 = 2;
const MIN_TITLE_COLUMNS: u16 = 12;
const MIN_SPLIT_COLUMNS: u16 = 25;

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

        if let Some(entry) = notes.selected().filter(|_| notes.pending.is_none()) {
            let edit_key = self.note_edit_key(entry);
            if matches!(notes.mode, Mode::List) && edit_key != Some(KeyCode::Enter) {
                add(KeyCode::Enter, "Enter", "Preview");
            }

            if let Some(key) = edit_key {
                let hint = if key == KeyCode::Enter { "Enter" } else { "e" };
                add(key, hint, "Edit");

                match entry.source {
                    Source::Paper(_) => add(KeyCode::Char('p'), "p", "Paper"),
                    Source::Notebook(_) => add(KeyCode::Char('o'), "o", "Notebook"),
                }
            }
        }

        if notes.catalog.warning.is_some() && matches!(notes.mode, Mode::List) {
            add(KeyCode::Char('r'), "r", "Retry");
        }
        if matches!(notes.mode, Mode::Preview) || notes.behind.is_some() {
            add(KeyCode::Esc, "Esc", "Back");
        }
    }

    pub(in crate::workspace) fn draw_notes(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let notes = &self.all_notes;
        notes.hits.borrow_mut().clear();
        notes.header_hits.borrow_mut().clear();
        notes.preview_area.set(Rect::ZERO);

        let standalone_edit =
            matches!(&notes.mode, Mode::Edit { origin, .. } if *origin != Destination::AllNotes);
        if standalone_edit {
            notes.scroll.borrow_mut().clear_geometry();
            notes.draw_preview(frame, area, PreviewLayout::Standalone, focused, self);
            return;
        }

        let header = paper_list_heading(area);
        let title_width = notes.draw_search(frame, header, focused);
        notes.draw_title(
            frame,
            Rect {
                width: title_width,
                ..header
            },
            focused,
        );

        let mut body = paper_list_body(area, 1);
        if body.height > 2 && notes.pending.is_none() {
            let filters = paper_list_heading(body);
            notes.draw_filters(frame, filters);
            body = paper_list_body(body, 1);

            // Use the existing gap so short terminals keep their first note visible.
            let rule_y = filters.y + 1;
            if notes.behind.is_none() && rule_y < body.y {
                let rule = Rect::new(filters.x, rule_y, filters.width, 1);
                draw_footer_rule(frame, rule);
            }
        }

        let preview_active = matches!(notes.mode, Mode::Preview | Mode::Edit { .. });
        let preview_focused = focused && preview_active;

        if let Some((list, divider, preview)) = split_notes(body) {
            let border = if preview_focused {
                theme::FOCUS
            } else {
                theme::DIVIDER
            };
            let rule = Line::styled("│", Style::new().fg(border));
            for row in divider.rows() {
                frame.render_widget(&rule, row);
            }

            notes.draw_list(frame, list, focused && !preview_focused, self);
            notes.draw_preview(frame, preview, PreviewLayout::Split, preview_focused, self);
        } else if preview_active {
            notes.scroll.borrow_mut().clear_geometry();
            notes.draw_preview(
                frame,
                body,
                PreviewLayout::Standalone,
                preview_focused,
                self,
            );
        } else {
            notes.preview.borrow_mut().hide();
            notes.draw_list(frame, body, focused, self);
        }
    }

    pub(in crate::workspace) fn notes_mouse(&mut self, mouse: MouseEvent, pane: Rect) -> bool {
        if pane.is_empty() {
            return false;
        }

        let point = Position::new(mouse.column, mouse.row);
        let notes = &mut self.all_notes;
        if notes.preview.get_mut().scrollbar_mouse(mouse) {
            return true;
        }
        match notes.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(_)) => {
                notes.scroll.get_mut().keep_viewport();
                return true;
            }
            Some(Scroll::Consumed) => return true,
            None => {}
        }

        if !pane.contains(point) {
            return false;
        }

        let preview_hit = notes.preview_area.get().contains(point);
        if is_wheel(mouse) {
            if !preview_hit {
                return notes.scroll.get_mut().wheel(mouse);
            }

            if notes.editing() {
                let mode = self.editor_input_mode();
                return self.all_notes.editor.scroll(mouse, mode);
            }

            notes.preview.get_mut().mouse(mouse);
            return true;
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        self.focus_pane(Focus::Content);

        let notes = &mut self.all_notes;
        if preview_hit && !matches!(notes.mode, Mode::Search(_)) {
            let link = if notes.editing() {
                notes.editor.page_link_at(point)
            } else if notes.pending.is_none() {
                notes
                    .preview
                    .get_mut()
                    .link_at(point)
                    .and_then(super::SourceLink::parse_destination)
            } else {
                None
            };
            if let Some(link) = link {
                self.follow_note_link(link);
                return true;
            }
        }

        if notes.typing() {
            return true;
        }
        let action = notes
            .header_hits
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))
            .map(|(_, key)| *key);
        if let Some(key) = action {
            notes.mode = Mode::List;
            self.notes_key(key.into());
            return true;
        }

        if let Some(&(_, index)) = notes
            .hits
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))
        {
            notes.mode = Mode::List;
            notes.select(index);
        } else if preview_hit && notes.selected().is_some() {
            notes.mode = Mode::Preview;
        }

        true
    }
}

fn split_notes(area: Rect) -> Option<(Rect, Rect, Rect)> {
    if area.width < MIN_SPLIT_COLUMNS || area.is_empty() {
        return None;
    }

    let list_width = area.width / 2;
    let list = Rect {
        width: list_width,
        ..area
    };
    let divider = Rect::new(list.right(), area.y, 1, area.height);
    let preview = Rect::new(
        divider.right(),
        area.y,
        area.right() - divider.right(),
        area.height,
    );

    Some((list, divider, preview))
}

impl AllNotes {
    pub(in crate::workspace) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
        self.preview.get_mut().cancel_drag();
    }

    fn draw_title(&self, frame: &mut Frame, header: Rect, focused: bool) {
        let mut title = Destination::AllNotes.heading(
            Line::styled(TITLE, theme::page_title(focused)),
            header.width,
        );
        if self.pending.is_none() {
            let count = self.results.len();
            let noun = if count == 1 { "note" } else { "notes" };
            let total = format!("  {count} {noun}");
            if title.width() + total.len() <= usize::from(header.width) {
                title.push_span(Span::styled(total, theme::muted()));
            }
        }

        frame.render_widget(
            title,
            Rect {
                height: header.height.min(1),
                ..header
            },
        );
    }

    fn draw_search(&self, frame: &mut Frame, header: Rect, focused: bool) -> u16 {
        let space = header.width.saturating_sub(MIN_TITLE_COLUMNS + HEADER_GAP);
        let row = Rect {
            height: header.height.min(1),
            ..header
        };
        if let Mode::Search(field) = &self.mode {
            if space == 0 {
                field.draw(frame, row, focused);
                return 0;
            }

            let width = space.min(header.width / 2);
            let bounds = Rect::new(row.right() - width, row.y, width, row.height);
            frame.render_widget(
                Block::new().style(theme::text().bg(theme::ELEVATED)),
                bounds,
            );
            field.draw(frame, bounds, focused);
            return header.width - width - HEADER_GAP;
        }

        let label = if self.query.is_empty() {
            "Search".into()
        } else {
            format!("“{}”", self.query)
        };
        let key_width = theme::keycap("/").width();
        if usize::from(space) < key_width {
            return header.width;
        }
        let label_width = usize::from(space.min(header.width / 2)).saturating_sub(key_width + 1);
        let control = if label_width == 0 {
            Line::from(theme::keycap("/"))
        } else {
            theme::shortcuts(&[("/", &truncate(&label, label_width))])
        };
        let width = control.width() as u16;
        let bounds = Rect::new(row.right() - width, row.y, width, row.height);
        frame.render_widget(control, bounds);
        self.header_hits
            .borrow_mut()
            .push((bounds, KeyCode::Char('/')));

        header.width - width - HEADER_GAP
    }

    fn draw_filters(&self, frame: &mut Frame, area: Rect) {
        let kind = self.kind.label();
        let project = self
            .project
            .and_then(|id| self.catalog.projects.get(id))
            .map_or("All projects", |project| project.name());
        let row = Rect {
            height: area.height.min(1),
            ..area
        };

        if self.behind.is_some() {
            let scope = format!("{kind}  |  {project}");
            frame.render_widget(
                Line::styled(
                    project_label(&scope, usize::from(row.width)),
                    theme::muted(),
                ),
                row,
            );
            return;
        }

        let type_control = theme::shortcuts(&[("t", kind)]);
        let type_width = row.width.min(type_control.width() as u16);
        let type_area = Rect {
            width: type_width,
            ..row
        };
        frame.render_widget(type_control, type_area);
        self.header_hits
            .borrow_mut()
            .push((type_area, KeyCode::Char('t')));

        let project_offset = type_width + HEADER_GAP;
        let project_width = row.width.saturating_sub(project_offset);
        if project_width > 0 {
            let project_area = Rect::new(row.x + project_offset, row.y, project_width, row.height);
            if self.catalog.projects.records().is_empty() {
                frame.render_widget(Line::styled(project, theme::muted()), project_area);
                return;
            }

            let label_width =
                usize::from(project_width).saturating_sub(theme::keycap("f").width() + 1);
            let control = theme::shortcuts(&[("f", &project_label(project, label_width))]);
            let hit = Rect {
                width: project_width.min(control.width() as u16),
                ..project_area
            };
            frame.render_widget(control, hit);
            self.header_hits
                .borrow_mut()
                .push((hit, KeyCode::Char('f')));
        }
    }

    fn draw_preview(
        &self,
        frame: &mut Frame,
        area: Rect,
        layout: PreviewLayout,
        focused: bool,
        workspace: &Workspace,
    ) {
        self.preview_area.set(area);
        let mut preview = self.preview.borrow_mut();

        if let Mode::Edit { title, origin } = &self.mode {
            preview.hide();
            let body = layout.body(frame, area, title, focused);
            let from_list = *origin == Destination::AllNotes && self.behind.is_none();
            self.editor.draw(
                frame,
                body,
                focused,
                None,
                workspace.editor_input_mode(),
                from_list,
            );
            self.editor
                .hover_page_links(frame, &workspace.hover.borrow());
        } else if let Some(entry) = self.selected().filter(|_| self.pending.is_none()) {
            let body = layout.body(frame, area, &entry.title, focused);
            preview.draw(frame, body, focused);
            if !matches!(self.mode, Mode::Search(_)) {
                preview.hover_links(frame, &workspace.hover.borrow());
            }
        } else {
            preview.hide();
        }
    }

    fn draw_list(&self, frame: &mut Frame, mut area: Rect, focused: bool, workspace: &Workspace) {
        if self.pending.is_some() {
            self.scroll.borrow_mut().clear_geometry();
            draw_empty_state(frame, paper_list_heading(area), "Loading notes…");
            return;
        }

        if let Some(warning) = &self.catalog.warning {
            frame.render_widget(
                Line::styled(warning.as_str(), theme::attention(true)),
                paper_list_heading(area),
            );
            area = below_header(area, 1);
        }

        if self.results.is_empty() {
            self.scroll.borrow_mut().clear_geometry();
            let message = if self.catalog.notes.is_empty() {
                "No notes yet"
            } else {
                "No matching notes"
            };
            draw_empty_state(frame, paper_list_heading(area), message);
            return;
        }

        if area.is_empty() {
            self.scroll.borrow_mut().clear_geometry();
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

        // Inset the interactive row without moving the text or right-aligned date.
        let left = paper_list_heading(body).x;
        let row_height = height.min(MIN_LIST_ROWS);
        for (offset, index) in window.clone().enumerate() {
            let y = body.y + offset as u16 * height;
            let bounds = Rect::new(left, y, body.right() - left, row_height);
            self.hits.borrow_mut().push((bounds, index));

            let selection = row::Selection::new(index == self.selected, focused);
            selection.draw(frame, bounds);

            let entry = &self.catalog.notes[self.results[index]];
            let content = Rect::new(body.x, y, body.width, row_height);
            entry.draw(frame, content, selection);

            if !workspace.overlay_open() {
                workspace.hover.borrow().paint_row(frame, bounds);
            }
        }
        scroll.draw(frame, area, rows, window.start, focused);
    }
}

enum PreviewLayout {
    Split,
    Standalone,
}

impl PreviewLayout {
    fn body(self, frame: &mut Frame, area: Rect, title: &str, focused: bool) -> Rect {
        if matches!(self, Self::Split) || area.height <= 1 {
            return paper_list_heading(area);
        }

        let title_area = paper_list_heading(area);
        let title = truncate(title, usize::from(title_area.width));
        frame.render_widget(
            Line::styled(title, theme::page_title(focused)),
            Rect {
                height: 1,
                ..title_area
            },
        );

        paper_list_heading(paper_list_body(area, 1))
    }
}

impl Entry {
    fn draw(&self, frame: &mut Frame, area: Rect, selection: row::Selection) {
        let inset = row::CONTENT_INSET.min(area.width.saturating_sub(1));
        let width = usize::from((area.width - inset).saturating_sub(theme::PANEL_PADDING));
        let mut lines = area.rows().map(|line| Rect {
            x: area.x + inset,
            width: width as u16,
            ..line
        });
        if let Some(title) = lines.next() {
            let text = match self.source {
                Source::Notebook(_) => project_label(&self.title, width),
                Source::Paper(_) => truncate(&self.title, width),
            };
            frame.render_widget(Line::styled(text, selection.title()), title);
        }

        if let Some(metadata) = lines.next() {
            frame.render_widget(self.metadata_line(width), metadata);
        }

        if let Some(excerpt) = lines.next() {
            let text = self
                .text
                .lines()
                .map(|line| line.trim().trim_start_matches(['#', '>', ' ']))
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            let paper = match &self.source {
                Source::Paper(paper) => Some(paper.as_ref()),
                Source::Notebook(_) => None,
            };
            let text = crate::workspace::notes::display_excerpt(text, paper, width);
            frame.render_widget(
                Line::styled(truncate(&text, width), theme::muted()),
                excerpt,
            );
        }
    }

    fn metadata_line(&self, width: usize) -> Line<'static> {
        const NOTEBOOK_LABEL: &str = "Project notebook";

        let date = self.modified.date().to_string();
        let date_columns = DATE_GAP + date.len();

        let mut line = match &self.source {
            Source::Paper(paper) => paper_label(paper.id.to_string(), width, date_columns),
            Source::Notebook(_) => {
                let label = if NOTEBOOK_LABEL.len() + date_columns <= width {
                    NOTEBOOK_LABEL
                } else {
                    "Notebook"
                };
                Line::styled(truncate(label, width), theme::TEAL)
            }
        };

        if line.width() + date_columns <= width {
            line.push_span(" ".repeat(width - date.len() - line.width()));
            line.push_span(Span::styled(date, theme::METADATA));
        }

        line
    }
}

fn paper_label(id: String, width: usize, date_columns: usize) -> Line<'static> {
    const LABEL: &str = "Paper";
    const SEPARATOR: &str = "  |  ";
    const COMPACT_GAP: &str = "  ";

    // Preserve the edition and date first. If the date is hidden, reuse its space for the type.
    let available = if id.len() + date_columns <= width {
        width - date_columns
    } else {
        width
    };
    let gap = if LABEL.len() + SEPARATOR.len() + id.len() <= available {
        SEPARATOR
    } else {
        COMPACT_GAP
    };

    let mut line = Line::default();
    if LABEL.len() + gap.len() + id.len() <= available {
        line.push_span(Span::styled(LABEL, theme::LAVENDER));
        line.push_span(Span::styled(gap, theme::muted()));
    }
    line.push_span(Span::styled(truncate(&id, width), theme::REFERENCE_TEXT));

    line
}
