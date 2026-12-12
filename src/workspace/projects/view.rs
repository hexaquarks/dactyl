use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
};

use crate::{
    library::SavedPapers,
    projects::Project,
    theme,
    workspace::{
        keybindings::{ACTIONS_HINT, ACTIONS_KEY},
        library::{paper_list_body, paper_list_heading, row},
        question_routes::visible_open_question_count,
        sidebar::{Destination, paper_count},
        text::truncate,
        view::below_header,
    },
};

use super::{ProjectUi, list::RowLayout};

const CONTROL_GAP: u16 = 2;
const PROJECT_ROWS: RowLayout = RowLayout { height: 2, gap: 1 };
const PROJECT_LIST_TOP_PADDING: u16 = 1;

impl ProjectUi {
    pub(in crate::workspace) fn hover_manager_action(
        &self,
        frame: &mut Frame,
        hover: &theme::Hover,
    ) {
        hover.paint(frame, self.new_project_control.get());
        self.manager_cursor().hover_rows(frame, hover);
    }

    pub(super) fn manager_header_key(&self, mouse: MouseEvent) -> Option<KeyEvent> {
        let point = Position::new(mouse.column, mouse.row);
        let clicked = mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.new_project_control.get().contains(point);

        clicked.then(|| KeyEvent::from(KeyCode::Char('n')))
    }

    pub(in crate::workspace) fn manager_shortcuts(
        &self,
    ) -> Vec<(&'static str, &'static str, KeyCode)> {
        if !self.loaded {
            return if self.load_error.is_some() {
                vec![("r", "Retry", KeyCode::Char('r'))]
            } else {
                Vec::new()
            };
        }

        let cursor = self.manager_cursor();
        let has_selection = self
            .visible_projects()
            .any(|project| cursor.matches_selection(&project.id()));
        let mut shortcuts = Vec::new();
        if has_selection && !self.show_archived {
            shortcuts.push(("Enter", "Open project", KeyCode::Enter));
        }

        let filter = if self.show_archived {
            "Show active"
        } else {
            "Show archived"
        };
        shortcuts.push(("f", filter, KeyCode::Char('f')));

        if has_selection {
            shortcuts.push((ACTIONS_HINT, "Actions", KeyCode::Char(ACTIONS_KEY)));
        }

        shortcuts
    }

    pub(in crate::workspace) fn manager_error(&self) -> Option<&str> {
        self.error.as_deref().or(self.load_error.as_deref())
    }

    pub(super) fn draw_manager(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let rows = self.manager_projects();
        let header = paper_list_heading(area);
        let mut body = self.draw_manager_header(frame, header, focused, rows.len());
        if rows.is_empty() {
            let empty = match (self.loaded, self.show_archived) {
                (false, _) if self.load_error.is_some() => "Could not load projects",
                (false, _) => "Loading projects…",
                (true, true) => "No archived projects",
                (true, false) => "No active projects",
            };
            frame.render_widget(Line::styled(empty, theme::muted()), body);
        } else if body.height >= PROJECT_ROWS.height + PROJECT_LIST_TOP_PADDING {
            body = below_header(body, PROJECT_LIST_TOP_PADDING);
        }

        self.manager_cursor().draw_rows(
            frame,
            body,
            &rows,
            PROJECT_ROWS,
            focused,
            |frame, area, (_, project), selected| {
                draw_project_row(frame, area, project, selected, focused);
            },
        );
    }

    fn draw_manager_header(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        count: usize,
    ) -> Rect {
        self.new_project_control.set(Rect::default());
        if area.is_empty() {
            return area;
        }

        let style = theme::page_title(focused);
        let title = "Manage projects";
        let archived_title = "Manage projects / Archived";
        let prefix_width = Destination::ManageProjects.heading_prefix().width();
        let mut heading = Rect { height: 1, ..area };

        let mut heading_rows = 1;
        if self.loaded {
            let control = theme::shortcuts(&[("n", "New project")]);
            let width = control.width() as u16;
            let full_heading = title.len() + prefix_width + usize::from(width + CONTROL_GAP);
            let control_row = if full_heading <= usize::from(heading.width) {
                heading.width -= width + CONTROL_GAP;
                Some(heading.y)
            } else if area.height >= 4 && width <= heading.width {
                heading_rows += 1;
                Some(heading.y + 1)
            } else {
                None
            };

            if let Some(y) = control_row {
                let bounds = Rect::new(area.right() - width, y, width, 1);
                frame.render_widget(control, bounds);
                self.new_project_control.set(bounds);
            }
        }

        let label = if self.show_archived
            && archived_title.len() + prefix_width <= usize::from(heading.width)
        {
            archived_title
        } else {
            title
        };
        let title = Line::styled(label, style);
        let mut title = Destination::ManageProjects.heading(title, heading.width);
        let noun = if count == 1 { "project" } else { "projects" };
        let count = Span::styled(format!("  {count} {noun}"), theme::muted());
        if self.loaded && title.width() + count.width() <= usize::from(heading.width) {
            title.push_span(count);
        }
        frame.render_widget(title, heading);

        paper_list_body(area, heading_rows)
    }

    pub(in crate::workspace) fn hover_dialog_actions(
        &self,
        frame: &mut Frame,
        hover: &theme::Hover,
    ) {
        if !self.pending
            && let Some(dialog) = &self.dialog
        {
            dialog.hover_actions(frame, hover, self.projects(), self.error.is_some());
        }
    }

    pub(in crate::workspace) fn draw_dialog(&self, frame: &mut Frame, saved: &SavedPapers) {
        self.screen.set(frame.area());
        if let Some(dialog) = &self.dialog {
            let status = self
                .error
                .as_deref()
                .map(|error| (error, theme::dialog().fg(theme::ERROR)));
            let status = if self.pending {
                Some(("Saving…", theme::muted()))
            } else {
                status
            };
            dialog.draw(frame, saved, self.projects(), status);
        }
    }
}

fn draw_project_row(
    frame: &mut Frame,
    area: Rect,
    project: &Project,
    selected: bool,
    focused: bool,
) {
    row::draw_paper_selection(frame, area, selected);

    if selected && !focused {
        let rail = Rect { width: 1, ..area };
        frame.buffer_mut().set_style(rail, theme::focus_rail(false));
    }

    if selected && area.width == 1 {
        return;
    }

    let inset = theme::PANEL_PADDING.min(area.width.saturating_sub(1));
    let columns = Rect::new(area.x + inset, area.y, area.width - inset, 1);
    let foreground = Style::default().fg(theme::TEXT);
    let icon = Destination::ManageProjects.heading_prefix();
    let icon_width = icon.width() as u16;
    let show_icon = columns.width > icon_width;
    if show_icon {
        frame.render_widget(Line::from(icon).style(foreground), columns);
    }

    let indent = u16::from(show_icon) * icon_width;
    let title = Rect::new(columns.x + indent, columns.y, columns.width - indent, 1);
    let name = truncate(project.name(), usize::from(title.width));
    frame.render_widget(Line::styled(name, theme::title(selected && focused)), title);

    if area.height > 1 {
        let details = Rect {
            y: title.y + 1,
            ..title
        };
        let metadata = project_metadata(project, usize::from(details.width));
        frame.render_widget(
            Line::styled(metadata, Style::new().fg(theme::METADATA)),
            details,
        );
    }
}

fn project_metadata(project: &Project, width: usize) -> String {
    let papers = paper_count(project.papers().len());
    let archive_suffix = if project.is_archived() {
        "  |  Archived"
    } else {
        ""
    };

    let questions = visible_open_question_count(project);
    if questions > 0 {
        let noun = if questions == 1 {
            "question"
        } else {
            "questions"
        };
        let full = format!("{papers}  |  {questions} open {noun}{archive_suffix}");
        if Line::raw(&full).width() <= width {
            return full;
        }

        let compact = format!("{papers}  |  {questions} open{archive_suffix}");
        if compact.len() <= width {
            return compact;
        }
    }

    let details = format!("{papers}{archive_suffix}");
    if project.is_archived() && details.len() > width {
        return "Archived".into();
    }

    truncate(&details, width)
}
