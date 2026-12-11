use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use crate::theme;

use super::{WorkspaceLayout, pane_content};
use crate::workspace::{
    Focus, Workspace,
    actions::{Command, Source},
    keybindings::{
        ACTIONS_HINT, ADD_PAPERS_HINT, ADD_PAPERS_KEY, ATTACH_EVIDENCE_HINT, EDITOR_ACTIONS_HINT,
        OPEN_NOTEBOOK_HINT, Prefix, REMOVE_PAPER_HINT, REMOVE_PAPER_KEY, SETTINGS_KEY,
    },
    navigation::ReaderOrigin,
    sidebar::Destination,
    text::{trailing_excerpt, wrapped_excerpt},
};

const CONTROL_GAP: usize = 2;
const COMPACT_FOOTER_COLUMNS: usize = 36;
const MIN_ROWS_WITH_RULE: u16 = 14;
const MIN_PANE_ROWS: u16 = 2;
const SAVED_SCOPE_ROWS: u16 = 3;
const PAPER_LIST_FOOTER_ROWS: usize = 2;

#[derive(Clone, Copy)]
pub(in crate::workspace) enum StatusCommand {
    Prefix(char),
    Actions,
    FocusPdf,
    OpenNotebook,
    AttachEvidence,
    CancelEvidence,
    Key(KeyCode),
    RetryNoteMembership,
    OpenQueue,
}

#[derive(Default)]
pub(super) struct PaneFooter {
    pane: Option<Rect>,
    area: Rect,
    rule: Rect,
    lines: Vec<Line<'static>>,
    actions: Vec<(usize, u16, u16, StatusCommand)>,
    clear_help: bool,
    pub(super) saved_warning: bool,
    width: usize,
    max_rows: usize,
}

impl PaneFooter {
    fn new(width: u16, max_rows: usize) -> Self {
        Self {
            width: usize::from(width),
            max_rows,
            ..Self::default()
        }
    }

    fn dock(&mut self, area: Rect, clear_help: bool) {
        self.area = area;
        self.clear_help = clear_help;
    }

    fn place(&mut self, pane: Rect, content: Rect, draw_rule: bool) {
        if self.lines.is_empty() {
            return;
        }

        let rows = self.lines.len() as u16;
        let rule_rows = u16::from(draw_rule);
        self.area = Rect::new(content.x, content.bottom() - rows, content.width, rows);
        self.rule = Rect::new(content.x, self.area.y - rule_rows, content.width, rule_rows);
        self.pane = Some(pane);
    }

    pub(super) fn body_for(&self, pane: Rect) -> Rect {
        if self.pane == Some(pane) && !self.area.is_empty() {
            return Rect {
                height: pane.height - self.area.height - self.rule.height,
                ..pane
            };
        }

        pane
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        if self.clear_help && !self.lines.is_empty() {
            frame.render_widget(ratatui::widgets::Clear, self.area);
        }

        if !self.rule.is_empty() {
            let rule = Line::styled(
                "─".repeat(usize::from(self.rule.width)),
                theme::muted().fg(theme::DIVIDER),
            );
            frame.render_widget(rule, self.rule);
        }

        for (line, row) in self.lines.iter().zip(self.area.rows()) {
            frame.render_widget(line, row);
        }
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        for &(row, start, end, _) in &self.actions {
            let bounds = Rect::new(
                self.area.x + start,
                self.area.y + row as u16,
                end - start,
                1,
            );
            hover.paint(frame, bounds.intersection(self.area));
        }
    }

    pub(super) fn command_at(&self, point: Position) -> Option<StatusCommand> {
        if !self.area.contains(point) {
            return None;
        }

        let x = point.x - self.area.x;
        let y = usize::from(point.y - self.area.y);
        self.actions
            .iter()
            .find(|&&(row, start, end, _)| row == y && start <= x && x < end)
            .map(|&(_, _, _, command)| command)
    }

    fn fits(&self, line: &Line<'_>) -> bool {
        self.fits_width(line.width())
    }

    fn fits_width(&self, width: usize) -> bool {
        let used = self.lines.last().map_or(0, Line::width);
        let gap = if used > 0 { CONTROL_GAP } else { 0 };

        used + gap + width <= self.width
    }

    fn push(&mut self, mut line: Line<'static>, command: Option<StatusCommand>) -> bool {
        if self.max_rows == 0 || line.width() > self.width {
            return false;
        }

        if self.lines.is_empty() || !self.fits(&line) {
            if self.lines.len() >= self.max_rows {
                return false;
            }
            self.lines.push(Line::default());
        }

        let row = self.lines.len() - 1;
        let current = &mut self.lines[row];
        if current.width() > 0 {
            current.push_span(" ".repeat(CONTROL_GAP));
        }
        let start = current.width() as u16;
        current.spans.append(&mut line.spans);
        if let Some(command) = command {
            self.actions
                .push((row, start, current.width() as u16, command));
        }

        true
    }

    fn new_row(&mut self) {
        if self.lines.len() < self.max_rows {
            self.lines.push(Line::default());
        }
    }

    fn shortcut(&mut self, command: StatusCommand, key: &str, label: &str) {
        let control = theme::shortcuts(&[(key, label)]);
        if self.fits(&control) {
            self.push(control, Some(command));
        } else {
            self.link(command, label);
        }
    }

    fn open_shortcut(&mut self, label: &str) {
        let command = StatusCommand::Key(KeyCode::Enter);
        let style = theme::primary_action();
        let control = theme::keycap_action("Enter", label, style);

        if self.fits(&control) {
            self.push(control, Some(command));
        } else {
            self.push(Line::from(theme::action_label(label, style)), Some(command));
        }
    }

    fn link(&mut self, command: StatusCommand, label: &str) {
        self.push(
            Line::styled(label.to_owned(), theme::pane_title(true)),
            Some(command),
        );
    }

    fn notice(&mut self, message: &str, error: bool) -> bool {
        let style = if error {
            theme::muted().fg(theme::ERROR)
        } else {
            theme::muted()
        };
        let line = Line::styled(message.to_owned(), style);
        if self.fits(&line) {
            return self.push(line, None);
        }

        if self.lines.last().is_some_and(|line| line.width() == 0) {
            self.lines.pop();
        }
        let remaining = self.max_rows.saturating_sub(self.lines.len());
        let rows = wrapped_excerpt(message, self.width, remaining);
        let visible = !rows.is_empty();
        self.lines
            .extend(rows.into_iter().map(|row| Line::styled(row, style)));

        visible
    }

    fn project_feedback(&mut self, message: &str) {
        let label = Line::styled(message.to_owned(), theme::muted());
        if self.push(label, None) {
            return;
        }

        if self.lines.len() < self.max_rows {
            // Keep both the operation and the distinctive end of the destination.
            let first = wrapped_excerpt(message, self.width, 1);
            let start = first.first().map_or("", String::as_str);
            let lead =
                crate::workspace::text::truncate(start.trim_end_matches('…'), self.width / 2);
            let suffix = trailing_excerpt(message, self.width - Line::raw(&lead).width() - 1);
            self.lines
                .push(Line::styled(format!("{lead} {suffix}"), theme::muted()));
        }
    }
}

pub(super) fn place(workspace: &Workspace, layout: &mut WorkspaceLayout) {
    if workspace.overlay_open() {
        return;
    }

    if workspace.project_screen() && workspace.destination == Destination::ManageProjects {
        place_project_manager(workspace, layout);
        return;
    }

    if workspace.browse.is_some() {
        let framed = super::browse_has_frame(layout.paper);
        let content = if framed {
            pane_content(layout.paper)
        } else {
            layout.paper
        };
        let show_feedback = workspace.project_ui.feedback().is_some()
            || workspace.discovery.selected_paper().is_some_and(|paper| {
                let dashboard = &workspace.dashboard;
                dashboard.membership_error(&paper.id).is_some()
                    || dashboard.queue.add_notice(&paper.id).is_some()
                    || dashboard.browse_save_status(&paper.id).is_some()
            });
        let area = super::discovery::view::help_area(content, workspace, framed, show_feedback);
        if !area.is_empty() && layout.browse_note_status.is_empty() {
            let mut footer = PaneFooter::new(area.width, 1);
            route_controls(workspace, layout, &mut footer);
            footer.dock(area, show_feedback);
            layout.footer = footer;
        }
        return;
    }

    let project_papers = workspace.project_screen()
        && matches!(workspace.destination, Destination::ProjectPapers(_));
    if project_papers && layout.paper.is_empty() {
        return;
    }

    let (pane, framed) = if workspace.reader.is_some()
        && workspace.can_retry_saved_library()
        && !layout.tree.is_empty()
    {
        (layout.tree, false)
    } else if !layout.paper.is_empty() {
        (layout.paper, true)
    } else if !layout.chat.is_empty() {
        (layout.chat, true)
    } else {
        (layout.tree, false)
    };
    let content = if framed { pane_content(pane) } else { pane };
    let saved = workspace.saved_landing();
    let paper_list = saved || project_papers;
    let min_body_rows = if saved && workspace.dashboard.scope_visible() {
        SAVED_SCOPE_ROWS
    } else if let Some(reader) = &workspace.reader
        && !layout.chat.is_empty()
        && layout.paper.bottom() == layout.chat.y
    {
        reader.minimum_compact_height(&workspace.dashboard)
    } else {
        MIN_PANE_ROWS
    };
    if content.height <= min_body_rows || content.width == 0 {
        return;
    }

    let available = usize::from(content.height - min_body_rows);
    let footer_inset = if workspace.on_reading_queue() {
        let body = Rect {
            height: content.height - 1,
            ..content
        };
        theme::pane_inset(body).horizontal
    } else {
        let use_padding = content.width >= 2 * theme::PANEL_PADDING + 36;
        u16::from(use_padding) * theme::PANEL_PADDING
    };
    let content = content.inner(Margin::new(footer_inset, 0));
    let max_rows = if paper_list {
        available.min(PAPER_LIST_FOOTER_ROWS)
    } else {
        available.min(1)
    };
    let mut footer = PaneFooter::new(content.width, max_rows);
    if saved {
        saved_controls(workspace, &mut footer, content);
    } else if workspace.on_reading_queue() {
        queue_controls(workspace, &mut footer);
    } else {
        if project_papers {
            project_paper_controls(workspace, &mut footer);
        }
        route_controls(workspace, layout, &mut footer);
    }

    let draw_rule = paper_list && content.height >= MIN_ROWS_WITH_RULE;
    footer.place(pane, content, draw_rule);
    layout.footer = footer;
}

fn place_project_manager(workspace: &Workspace, layout: &mut WorkspaceLayout) {
    const MIN_MANAGER_BODY_ROWS: u16 = 3;

    let pane = layout.paper;
    let content = pane_content(pane);
    let content = content.inner(theme::pane_inset(content));
    if content.width == 0 || content.height <= MIN_MANAGER_BODY_ROWS {
        return;
    }

    let available = usize::from(content.height - MIN_MANAGER_BODY_ROWS);
    let manager = &workspace.project_ui;
    let error = manager.manager_error();
    let feedback = manager.feedback();
    let has_message = error.is_some() || feedback.is_some();

    // Keep a row available for the action result, even when shortcuts wrap.
    let max_rows = available.min(PAPER_LIST_FOOTER_ROWS + usize::from(has_message));
    let message_row = has_message && max_rows > 1;
    let mut footer = PaneFooter::new(content.width, max_rows - usize::from(message_row));
    for (key, label, command) in manager.manager_shortcuts() {
        let command = StatusCommand::Key(command);
        let shortcut = theme::shortcuts(&[(key, label)]);
        if !footer.push(shortcut, Some(command)) {
            footer.link(command, label);
        }
    }

    if message_row {
        footer.max_rows = max_rows;
        footer.new_row();
    }
    if let Some(error) = error {
        footer.notice(error, true);
    } else if let Some(feedback) = feedback {
        footer.notice(feedback, false);
    }

    let draw_rule = content.height >= MIN_ROWS_WITH_RULE;
    footer.place(pane, content, draw_rule);
    layout.footer = footer;
}

impl Workspace {
    fn saved_landing(&self) -> bool {
        self.destination == super::super::sidebar::Destination::Saved
            && self.browse.is_none()
            && self.reader.is_none()
            && !self.notebook_screen()
            && !self.question_screen()
    }
}

fn saved_controls(workspace: &Workspace, footer: &mut PaneFooter, content: Rect) {
    let dashboard = &workspace.dashboard;
    let warning = dashboard.compact_load_warning(content);
    let retry = workspace.can_retry_saved_library();
    let compact = footer.width <= COMPACT_FOOTER_COLUMNS;
    let project_feedback = workspace.project_ui.feedback();
    if workspace.focus.get() == Focus::Content && !dashboard.editing_filter() {
        if let Some(paper) = dashboard.openable_paper() {
            let open_label = dashboard.open_label(&paper.id);
            footer.open_shortcut(&open_label);

            let queue = &dashboard.queue;
            let queue_notice = queue
                .add_notice(&paper.id)
                .filter(|notice| *notice != super::super::queue::IN_READING_QUEUE);
            let warning_needs_room = compact && retry && warning.is_some();
            if !warning_needs_room {
                let show_remove =
                    !compact || (queue_notice.is_none() && project_feedback.is_none());
                if show_remove {
                    footer.shortcut(
                        StatusCommand::Key(KeyCode::Char(REMOVE_PAPER_KEY)),
                        REMOVE_PAPER_HINT,
                        "Remove",
                    );
                }
                add_actions(workspace, footer);
            }

            if compact && queue_notice.is_some() {
                footer.new_row();
            }
            if queue.contains(&paper.id) {
                footer.link(StatusCommand::OpenQueue, Command::OpenQueue.label());
            }
            if queue.retry_opened(&paper.id).is_some() {
                footer.notice("Could not record successful open", true);
            } else if let Some(notice) = queue_notice {
                footer.notice(notice, false);
            }
        } else if dashboard.is_refreshing() {
            footer.notice("Refreshing…", false);
        }
    }

    if retry {
        let command = StatusCommand::Key(KeyCode::Char('r'));
        if warning.is_some() {
            footer.link(command, "Retry");
        } else {
            footer.shortcut(command, "r", "Retry");
        }
    }
    if let Some(error) = dashboard.removal_error.as_deref() {
        footer.notice(error, true);
    } else if let Some(warning) = warning {
        footer.saved_warning = footer.notice(warning, true);
    }
    if let Some(feedback) = project_feedback {
        footer.project_feedback(feedback);
    }
    if dashboard.pane_save_failed {
        footer.notice("Could not save pane sizes", true);
    }
}

fn queue_controls(workspace: &Workspace, footer: &mut PaneFooter) {
    let dashboard = &workspace.dashboard;
    let queue = &dashboard.queue;
    let enter = StatusCommand::Key(KeyCode::Enter);

    let mut recovery = Vec::new();
    if queue.has_retry() {
        recovery.push((StatusCommand::Key(KeyCode::Char('r')), "r", "Retry"));
    }
    if queue.has_undo() {
        recovery.push((StatusCommand::Key(KeyCode::Char('u')), "u", "Undo"));
    }

    let Some(id) = queue.selected_id() else {
        for (command, key, label) in recovery {
            footer.shortcut(command, key, label);
        }
        if queue.can_browse_saved() {
            footer.shortcut(enter, "Enter", "Browse saved papers");
        }
        return;
    };

    footer.open_shortcut(&dashboard.open_label(id));

    let finish = (StatusCommand::Key(KeyCode::Char('F')), "F", "Finish");
    let remove = (
        StatusCommand::Key(KeyCode::Char(REMOVE_PAPER_KEY)),
        REMOVE_PAPER_HINT,
        "Remove",
    );
    let actions = (StatusCommand::Actions, ACTIONS_HINT, "Actions");
    let bindings: Vec<_> = [finish, remove, actions]
        .into_iter()
        .chain(recovery.iter().copied())
        .map(|(_, key, label)| (key, label))
        .collect();

    if footer.fits(&theme::shortcuts(&bindings)) {
        for (command, key, label) in [finish, remove, actions].into_iter().chain(recovery) {
            footer.shortcut(command, key, label);
        }
        return;
    }

    // Reserve the menu link so the queue actions remain discoverable on narrow terminals.
    let menu_width = Line::raw(actions.2).width() + CONTROL_GAP;
    for (command, key, label) in recovery {
        let shortcut = theme::shortcuts(&[(key, label)]);
        if footer.fits_width(shortcut.width() + menu_width) {
            footer.push(shortcut, Some(command));
        } else {
            queue_footer_keycap(footer, command, key, menu_width);
        }
    }
    for (command, key, _) in [finish, remove] {
        queue_footer_keycap(footer, command, key, menu_width);
    }
    footer.shortcut(actions.0, actions.1, actions.2);
}

fn queue_footer_keycap(
    footer: &mut PaneFooter,
    command: StatusCommand,
    key: &str,
    menu_width: usize,
) {
    let keycap = Line::from(theme::keycap(key));
    if footer.fits_width(keycap.width() + menu_width) {
        footer.push(keycap, Some(command));
    }
}

fn project_paper_controls(workspace: &Workspace, footer: &mut PaneFooter) {
    let add_papers = StatusCommand::Key(KeyCode::Char(ADD_PAPERS_KEY));
    if let Some(paper) = workspace.selected_project_paper() {
        let open_label = workspace.dashboard.open_label(&paper.id);
        footer.shortcut(StatusCommand::Key(KeyCode::Enter), "Enter", &open_label);
        footer.shortcut(add_papers, ADD_PAPERS_HINT, "Add papers");
        footer.shortcut(
            StatusCommand::Key(KeyCode::Char(REMOVE_PAPER_KEY)),
            REMOVE_PAPER_HINT,
            "Remove",
        );
    } else if let Destination::ProjectPapers(id) = workspace.destination
        && workspace
            .project_ui
            .projects()
            .get(id)
            .is_some_and(|project| !project.is_archived())
    {
        footer.shortcut(add_papers, ADD_PAPERS_HINT, "Browse saved papers");
    }
}

fn route_controls(workspace: &Workspace, layout: &WorkspaceLayout, footer: &mut PaneFooter) {
    if workspace.dashboard.pane_save_failed {
        footer.notice("Could not save pane sizes", true);
    }
    if workspace.notebook.appended.is_some() {
        footer.shortcut(
            StatusCommand::OpenNotebook,
            OPEN_NOTEBOOK_HINT,
            "Open notebook",
        );
    }
    if workspace.notebook_screen() {
        return;
    }
    if workspace.evidence_target().is_some() {
        evidence_controls(workspace, footer);
        add_actions(workspace, footer);
        return;
    }

    if let Some(feedback) = workspace.project_ui.feedback() {
        footer.project_feedback(feedback);
    }
    if workspace.can_retry_saved_library() {
        footer.shortcut(StatusCommand::Key(KeyCode::Char('r')), "r", "Retry");
    }

    if let Some(reader) = &workspace.reader {
        footer.shortcut(StatusCommand::Key(KeyCode::Esc), "Esc", "Back");
        if layout.paper.is_empty() {
            footer.link(StatusCommand::FocusPdf, "PDF");
            if workspace.notes.visible
                && let Some(status) = workspace.dashboard.save_status(&reader.paper.id)
            {
                footer.notice(status, false);
            }
        }
    }

    let side_notice = super::note_error_in_side_pane(layout, workspace);
    let note_area = super::notes_content(layout.chat, side_notice);
    let notes_visible =
        workspace.notes.visible && note_area.height >= super::super::notes::MIN_FEEDBACK_ROWS;
    if let Some(reader) = &workspace.reader
        && workspace.dashboard.note_membership_failed(&reader.paper.id)
        && !(notes_visible && side_notice.is_some())
    {
        footer.notice(super::super::library::NOTE_MEMBERSHIP_ERROR, true);
    } else if (!workspace.notes.visible || note_area.height <= 1)
        && let Some(error) = workspace.notes.error()
    {
        footer.notice(&error, true);
    }

    if !workspace.on_reading_queue()
        && layout.browse_note_status.is_empty()
        && let Some((paper, source)) = workspace.action_target()
    {
        paper_feedback(workspace, footer, &paper.id, source);
    }

    if !workspace.inbox_screen() {
        add_actions(workspace, footer);
    }
    if workspace.browse.is_some() && workspace.browse_can_go_back() {
        footer.shortcut(StatusCommand::Key(KeyCode::Esc), "Esc", "Back");
    }
}

fn evidence_controls(workspace: &Workspace, footer: &mut PaneFooter) {
    const ATTACH: &str = "Attach this page";
    const CANCEL: &str = "Cancel";
    let ready = workspace.active_document().is_some();
    let returning_to_browse = matches!(workspace.reader_origin, Some(ReaderOrigin::Browse(_)));

    let full = theme::shortcuts(&[(ATTACH_EVIDENCE_HINT, ATTACH), ("Esc", CANCEL)]);
    if ready && full.width() > footer.width {
        footer.link(StatusCommand::AttachEvidence, ATTACH);
        footer.link(StatusCommand::CancelEvidence, CANCEL);
        return;
    }

    if ready {
        footer.shortcut(StatusCommand::AttachEvidence, ATTACH_EVIDENCE_HINT, ATTACH);
    }
    if returning_to_browse {
        footer.link(StatusCommand::CancelEvidence, CANCEL);
    } else {
        footer.shortcut(StatusCommand::CancelEvidence, "Esc", CANCEL);
    }
}

fn paper_feedback(
    workspace: &Workspace,
    footer: &mut PaneFooter,
    id: &crate::paper::PaperId,
    source: Source,
) {
    let dashboard = &workspace.dashboard;
    let queue = &dashboard.queue;
    if queue.retry_opened(id).is_some() {
        footer.notice("Could not record successful open", true);
    }
    if let Some(error) = dashboard.membership_error(id) {
        footer.notice(error, true);
    } else if let Some(feedback) = queue.add_notice(id) {
        let shown_on_card = matches!(source, Source::ProjectPapers)
            && feedback == super::super::queue::IN_READING_QUEUE;
        if !shown_on_card {
            footer.notice(feedback, false);
        }
        if queue.contains(id) {
            footer.link(StatusCommand::OpenQueue, Command::OpenQueue.label());
        }
    } else if matches!(source, Source::Browse | Source::Inbox)
        && let Some(status) = dashboard.browse_save_status(id)
    {
        footer.notice(status, false);
    }
}

fn add_actions(workspace: &Workspace, footer: &mut PaneFooter) {
    if let Some((paper, source)) = workspace.action_target()
        && !workspace.available_actions(paper, source).is_empty()
    {
        let key = if workspace.focus.get() == Focus::Assistant {
            EDITOR_ACTIONS_HINT
        } else {
            ACTIONS_HINT
        };
        footer.shortcut(StatusCommand::Actions, key, "Actions");
    }
}

struct GlobalStatus {
    indicator: Option<Span<'static>>,
    tree: Line<'static>,
    controls: Line<'static>,
    settings_width: u16,
}

impl GlobalStatus {
    fn new(layout: &WorkspaceLayout, workspace: &Workspace) -> Self {
        let prefix = Prefix::LABEL;
        let settings_key = format!("{prefix} {SETTINGS_KEY}");
        let settings = theme::shortcuts(&[(&settings_key, "Settings")]);
        let tree_key = format!("{prefix} t");
        let tree_label = if layout.tree.is_empty() {
            "Show tree"
        } else {
            "Hide tree"
        };
        let mut tree = theme::shortcuts(&[(&tree_key, tree_label)]);

        let width = usize::from(layout.status.width);
        let indicator = if workspace.prefix.armed && !workspace.overlay_open() {
            Self::prefix_indicator(width)
        } else {
            None
        };
        let width = width - indicator.as_ref().map_or(0, Span::width);

        let full = theme::shortcuts(&[(prefix, "Prefix"), (&settings_key, "Settings")]);
        let controls = if tree.width() + full.width() <= width {
            full
        } else if settings.width() <= width {
            settings.clone()
        } else {
            let key = theme::keycap(&settings_key);
            if indicator.is_some() && key.width() > width {
                Line::default()
            } else {
                Line::from(key)
            }
        };

        if tree.width() + controls.width() > width {
            tree = Line::default();
        }
        Self {
            indicator,
            tree,
            settings_width: settings.width().min(controls.width()) as u16,
            controls,
        }
    }

    fn prefix_indicator(width: usize) -> Option<Span<'static>> {
        const LABEL: &str = "PREFIX";

        let mut indicator = theme::keycap(LABEL);
        if indicator.width() > width {
            indicator = Span::raw(LABEL);
        }

        let style = theme::text().fg(theme::CANVAS).bg(theme::ACCENT).bold();
        (indicator.width() <= width).then(|| indicator.style(style))
    }

    fn settings_area(&self, controls: Rect) -> Rect {
        let width = self.settings_width.min(controls.width);
        Rect::new(controls.right() - width, controls.y, width, controls.height)
    }

    fn areas(&self, area: Rect) -> [Rect; 4] {
        let indicator_width = self.indicator.as_ref().map_or(0, Span::width) as u16;
        let controls_width = self
            .controls
            .width()
            .min(usize::from(area.width - indicator_width)) as u16;

        Layout::horizontal([
            Constraint::Length(indicator_width),
            Constraint::Length(self.tree.width() as u16),
            Constraint::Min(0),
            Constraint::Length(controls_width),
        ])
        .areas(area)
    }
}

pub(super) fn global_command(
    layout: &WorkspaceLayout,
    workspace: &Workspace,
    point: Position,
) -> Option<StatusCommand> {
    if !layout.status.contains(point) {
        return None;
    }

    let status = GlobalStatus::new(layout, workspace);
    let [_, tree, _, controls] = status.areas(layout.status);
    if tree.contains(point) {
        return Some(StatusCommand::Prefix('t'));
    }
    if status.settings_area(controls).contains(point) {
        return Some(StatusCommand::Prefix(SETTINGS_KEY));
    }

    None
}

pub(super) fn draw_status_bar(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    let area = layout.status;
    if area.is_empty() {
        return;
    }

    let status = GlobalStatus::new(layout, workspace);
    let [indicator, tree, _, controls] = status.areas(area);
    frame.render_widget(Block::default().style(theme::text()), area);
    let settings = status.settings_area(controls);
    if let Some(label) = status.indicator {
        frame.render_widget(Line::from(label), indicator);
    }

    frame.render_widget(Paragraph::new(status.tree), tree);
    frame.render_widget(Paragraph::new(status.controls), controls);

    if !workspace.overlay_open() {
        let hover = workspace.hover.borrow();
        hover.paint(frame, tree);
        hover.paint(frame, settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_action_fits_exactly_and_keeps_its_padding_when_compacted() {
        let available =
            theme::keycap_action("Enter", "Open", theme::primary_action()).width() as u16;

        for (width, expected) in [(available, " Enter  Open "), (available - 1, " Open ")] {
            let mut footer = PaneFooter::new(width, 1);
            footer.dock(Rect::new(0, 0, width, 1), false);
            footer.open_shortcut("Open");

            let line = &footer.lines[0];
            assert_eq!(line.to_string(), expected);
            assert!(matches!(
                footer.command_at(Position::new(line.width() as u16 - 1, 0)),
                Some(StatusCommand::Key(KeyCode::Enter))
            ));
            assert!(
                footer
                    .command_at(Position::new(line.width() as u16, 0))
                    .is_none()
            );
        }
    }
}
