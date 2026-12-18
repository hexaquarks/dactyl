use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use crate::theme;

use super::{WorkspaceLayout, pane_content};
use crate::workspace::{
    EditorInputMode, Focus, Workspace,
    actions::{Command, Source},
    keybindings::{
        ABSTRACT_HINT, ABSTRACT_KEY, ACTIONS_HINT, ADD_PAPERS_HINT, ADD_PAPERS_KEY,
        ATTACH_EVIDENCE_HINT, EDITOR_ACTIONS_HINT, EDITOR_SAVE_HINT, KEYBINDINGS_KEY,
        OPEN_NOTEBOOK_HINT, OPEN_QUEUE_HINT, Prefix, REMOVE_PAPER_HINT, REMOVE_PAPER_KEY,
        SETTINGS_KEY,
    },
    navigation::ReaderOrigin,
    sidebar::Destination,
    text::{trailing_excerpt, wrapped_excerpt},
};

const CONTROL_GAP: usize = 2;
const FINDINGS_CONTROL: (StatusCommand, &str, &str) =
    (StatusCommand::Key(KeyCode::Char('i')), "i", "Findings");
const COMPACT_FOOTER_COLUMNS: usize = 36;
const MIN_PANE_ROWS: u16 = 2;
// Keep the mode tabs, input and model or Vim status above the keys.
const MIN_SIDE_ROWS: u16 = 3;
const SAVED_SCOPE_ROWS: u16 = 3;
const PAPER_LIST_FOOTER_ROWS: usize = 2;
const READER_FEEDBACK_ROWS: usize = 2;

pub(super) fn footer_content(area: Rect) -> Rect {
    let padded =
        usize::from(area.width) >= COMPACT_FOOTER_COLUMNS + 2 * usize::from(theme::PANEL_PADDING);
    let inset = if padded { theme::PANEL_PADDING } else { 0 };

    area.inner(Margin::new(inset, 0))
}

pub(in crate::workspace) fn dialog_content(area: Rect) -> Rect {
    footer_content(Block::bordered().inner(area))
}

// Callers choose how many key rows fit. Only spend another row if the body can spare it.
pub(in crate::workspace) fn shortcut_rows(area: Rect, rows: u16, min_body: u16) -> [Rect; 3] {
    let height = rows.min(area.height);
    let body_rows = area.height - height;
    let rule_height = u16::from(height > 0 && body_rows > min_body);

    let keys = Rect::new(area.x, area.bottom() - height, area.width, height);
    let rule = Rect::new(area.x, keys.y - rule_height, area.width, rule_height);
    let body = Rect {
        height: rule.y - area.y,
        ..area
    };

    [body, rule, keys]
}

pub(in crate::workspace) fn draw_footer_rule(frame: &mut Frame, area: Rect) {
    if area.is_empty() {
        return;
    }

    frame.render_widget(footer_rule(area.width), area);
}

fn footer_rule(width: u16) -> Line<'static> {
    Line::styled(
        "─".repeat(usize::from(width)),
        theme::muted().fg(theme::DIVIDER),
    )
}

#[derive(Clone, Copy)]
pub(in crate::workspace) enum StatusCommand {
    Prefix(char),
    Actions,
    FocusPdf,
    EditorControl(char),
    OpenNotebook,
    AttachEvidence,
    CancelEvidence,
    Key(KeyCode),
    RetryNoteMembership,
    OpenQueue,
}

#[derive(Default)]
pub(in crate::workspace) struct PaneFooter {
    pane: Option<Rect>,
    area: Rect,
    rule: Rect,
    lines: Vec<Line<'static>>,
    actions: Vec<(usize, u16, u16, StatusCommand)>,
    gap: usize,
    pub(super) saved_warning: bool,
    width: usize,
    max_rows: usize,
}

impl PaneFooter {
    fn new(width: u16, max_rows: usize) -> Self {
        Self {
            width: usize::from(width),
            max_rows,
            gap: CONTROL_GAP,
            ..Self::default()
        }
    }

    fn dock(&mut self, area: Rect) {
        self.area = area;
    }

    fn place(&mut self, pane: Rect, content: Rect, min_body: u16) {
        if self.lines.is_empty() {
            return;
        }

        let rows = self.lines.len() as u16;
        let [_, rule, keys] = shortcut_rows(content, rows, min_body);
        self.area = keys;
        self.rule = rule;
        self.pane = Some(pane);
    }

    pub(super) fn height(&self) -> u16 {
        self.area.height + self.rule.height
    }

    pub(super) fn body_for(&self, pane: Rect) -> Option<Rect> {
        if self.pane == Some(pane) && !self.area.is_empty() {
            return Some(Rect {
                height: pane.height - self.height(),
                ..pane
            });
        }

        None
    }

    fn dim_controls(&mut self) {
        for line in &mut self.lines {
            for span in &mut line.spans {
                span.style = span.style.add_modifier(Modifier::DIM);
            }
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        draw_footer_rule(frame, self.rule);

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
        let gap = if used > 0 { self.gap } else { 0 };

        used + gap + width <= self.width
    }

    pub(in crate::workspace) fn push(
        &mut self,
        mut line: Line<'static>,
        command: Option<StatusCommand>,
    ) -> bool {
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
            current.push_span(" ".repeat(self.gap));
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

    pub(in crate::workspace) fn shortcut(
        &mut self,
        command: StatusCommand,
        key: &str,
        label: &str,
    ) {
        let control = theme::shortcuts(&[(key, label)]);
        if self.fits(&control) {
            self.push(control, Some(command));
        } else {
            self.link(command, label);
        }
    }

    pub(in crate::workspace) fn open_shortcut(&mut self, label: &str) {
        let command = StatusCommand::Key(KeyCode::Enter);
        let style = theme::primary_action();
        let control = theme::keycap_action("Enter", label, style);

        if self.fits(&control) {
            self.push(control, Some(command));
        } else {
            self.push(Line::from(theme::action_label(label, style)), Some(command));
        }
    }

    pub(in crate::workspace) fn subject_controls(&mut self, star: &str, follow: Option<&str>) {
        let mut controls = vec![('s', star)];
        if let Some(label) = follow {
            controls.push(('w', label));
        }
        controls.extend([('f', "Filter"), ('v', "Lists")]);

        let choose = theme::keycap_action("Enter", "Choose", theme::primary_action());
        let full_width = choose.width()
            + controls
                .iter()
                .map(|(key, label)| {
                    CONTROL_GAP + theme::shortcuts(&[(&key.to_string(), label)]).width()
                })
                .sum::<usize>();
        if self.fits_width(full_width) {
            self.open_shortcut("Choose");
            for (key, label) in controls {
                self.shortcut(
                    StatusCommand::Key(KeyCode::Char(key)),
                    &key.to_string(),
                    label,
                );
            }
            return;
        }

        // Keep the native category and the Lists key visible together in a split terminal.
        self.gap = 1;
        let compact: Vec<_> = controls
            .into_iter()
            .map(|(key, label)| {
                let line = Line::from(vec![
                    Span::styled(key.to_string(), theme::text().bg(theme::KEYCAP)),
                    Span::styled(format!(" {label}"), theme::muted()),
                ]);
                (StatusCommand::Key(KeyCode::Char(key)), line)
            })
            .collect();

        let reserved = compact
            .iter()
            .map(|(_, line)| self.gap + line.width())
            .sum::<usize>();
        if follow.is_some() && !self.fits_width(choose.width() + reserved) {
            let enter = theme::action_label("Enter", theme::primary_action());
            self.push(Line::from(enter), Some(StatusCommand::Key(KeyCode::Enter)));
        } else {
            self.open_shortcut("Choose");
        }

        for (command, line) in compact {
            self.push(line, Some(command));
        }
    }

    pub(in crate::workspace) fn browse_paper_controls(
        &mut self,
        dismiss: Option<&'static str>,
        escape_available: bool,
        actions: bool,
        queued: bool,
        has_preview_column: bool,
    ) {
        let mut controls = Vec::new();
        if let Some(label) = dismiss {
            controls.push((StatusCommand::Key(KeyCode::Esc), "Esc", label));
        } else if !has_preview_column {
            controls.push(FINDINGS_CONTROL);
        }

        controls.push((
            StatusCommand::Key(KeyCode::Char(ABSTRACT_KEY)),
            ABSTRACT_HINT,
            "Abstract",
        ));
        if actions {
            controls.push((StatusCommand::Actions, ACTIONS_HINT, "Actions"));
        }

        self.paper_controls("Open", controls, queued, escape_available);
    }

    pub(in crate::workspace) fn preview_findings(&mut self, column: u16) {
        let (command, key, label) = FINDINGS_CONTROL;
        let shortcut = theme::shortcuts(&[(key, label)]);
        let start = usize::from(column.saturating_sub(self.area.x));
        if let Some(row) = self.lines.last_mut()
            && start + shortcut.width() <= self.width
            && start >= row.width() + self.gap
        {
            // Leave the normal inter-control gap for push so only the shortcut is clickable.
            let padding = start - row.width() - self.gap;
            row.push_span(" ".repeat(padding));
        }

        self.shortcut(command, key, label);
    }

    fn paper_controls(
        &mut self,
        label: &str,
        mut controls: Vec<(StatusCommand, &str, &'static str)>,
        queued: bool,
        escape_available: bool,
    ) {
        if queued {
            controls.push((
                StatusCommand::OpenQueue,
                OPEN_QUEUE_HINT,
                Command::OpenQueue.label(),
            ));
        }

        let open = theme::keycap_action("Enter", label, theme::primary_action());
        let full_width = open.width()
            + controls
                .iter()
                .map(|(_, key, label)| CONTROL_GAP + theme::shortcuts(&[(key, label)]).width())
                .sum::<usize>();
        if full_width > self.width {
            self.gap = 1;
        }

        // Keep the queue key and label together, then budget for every other
        // mouse target before expanding keycaps to full shortcuts.
        let queue_width =
            theme::shortcuts(&[(OPEN_QUEUE_HINT, Command::OpenQueue.label())]).width();
        let minimum = |command: StatusCommand, key: &str, label: &str, labels: bool| {
            if matches!(command, StatusCommand::OpenQueue) {
                queue_width
            } else if labels || (queued && matches!(command, StatusCommand::Actions)) {
                label.len()
            } else {
                theme::keycap(key).width()
            }
        };
        let controls_width = |labels| {
            controls
                .iter()
                .map(|&(command, key, label)| minimum(command, key, label, labels) + self.gap)
                .sum::<usize>()
        };

        let open_label = theme::action_label(label, theme::primary_action());
        let room_for_labels = open_label.width() + controls_width(true) <= self.width;
        let resume = label != "Open";
        let keep_enter = open.width() + controls_width(true) <= self.width
            || (resume && open.width() + controls_width(false) <= self.width);
        let show_labels = room_for_labels && !resume;
        let mut reserved = controls_width(show_labels);

        if keep_enter {
            self.open_shortcut(label);
        } else {
            let action = if open_label.width() + reserved > self.width && resume {
                theme::action_label("Open", theme::primary_action())
            } else {
                open_label
            };
            self.push(Line::from(action), Some(StatusCommand::Key(KeyCode::Enter)));
        }

        for (command, key, label) in controls {
            reserved -= minimum(command, key, label, show_labels) + self.gap;

            // The prefix consumes Escape, but clicking the label still dismisses Findings.
            if !escape_available && matches!(command, StatusCommand::Key(KeyCode::Esc)) {
                self.link(command, label);
                continue;
            }

            let shortcut = theme::shortcuts(&[(key, label)]);
            let control = if self.fits_width(shortcut.width() + reserved) {
                shortcut
            } else if self.fits_width(label.len() + reserved)
                && !matches!(command, StatusCommand::OpenQueue)
            {
                Line::styled(label, theme::muted())
            } else {
                Line::from(theme::keycap(key))
            };

            self.push(control, Some(command));
        }
    }

    pub(in crate::workspace) fn queue_shortcut(&mut self) {
        let shortcut = theme::shortcuts(&[(OPEN_QUEUE_HINT, Command::OpenQueue.label())]);
        if self.fits(&shortcut) {
            self.push(shortcut, Some(StatusCommand::OpenQueue));
        } else if self.fits_width(theme::keycap(OPEN_QUEUE_HINT).width()) {
            self.push(
                Line::from(theme::keycap(OPEN_QUEUE_HINT)),
                Some(StatusCommand::OpenQueue),
            );
        }
    }

    pub(in crate::workspace) fn link(&mut self, command: StatusCommand, label: &str) {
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
    if workspace.browse.is_some() {
        let framed = super::browse_has_frame(layout.paper);
        let content = if framed {
            pane_content(layout.paper)
        } else {
            layout.paper
        };
        layout.footer = browse_footer(workspace, layout, footer_content(content));
        return;
    }

    if workspace.reader.is_some() {
        place_reader(workspace, layout);
        return;
    }

    // Keep the queue's height and scroll position while its Actions menu is open.
    let queue_actions = workspace.on_reading_queue() && workspace.actions.is_some();
    if workspace.overlay_open() && !workspace.assistant.model_picker_open() && !queue_actions {
        return;
    }

    // Saved can still report library errors and offer Retry in the tree.
    let saved = workspace.saved_landing();
    if layout.paper.is_empty() && !saved {
        return;
    }

    if workspace.project_screen() && workspace.destination == Destination::ManageProjects {
        place_project_manager(workspace, layout);
        return;
    }

    let project_papers = workspace.project_screen()
        && matches!(workspace.destination, Destination::ProjectPapers(_));

    let (pane, framed) = if layout.paper.is_empty() {
        (layout.tree, false)
    } else {
        (layout.paper, true)
    };
    let content = if framed { pane_content(pane) } else { pane };
    let paper_list = saved || project_papers || workspace.notes_screen();
    let min_body_rows = if saved && workspace.dashboard.scope_visible() {
        SAVED_SCOPE_ROWS
    } else {
        MIN_PANE_ROWS
    };
    if content.height <= min_body_rows || content.width == 0 {
        return;
    }

    let available = usize::from(content.height - min_body_rows);
    let content = footer_content(content);
    let max_rows = if paper_list {
        available.min(PAPER_LIST_FOOTER_ROWS)
    } else {
        available.min(1)
    };
    let mut footer = PaneFooter::new(content.width, max_rows);
    if workspace.notes_screen() {
        workspace.note_controls(&mut footer);
    } else if saved {
        saved_controls(workspace, &mut footer, content);
    } else if workspace.on_reading_queue() {
        queue_controls(workspace, &mut footer);
    } else {
        if project_papers {
            project_paper_controls(workspace, &mut footer);
        }
        route_controls(workspace, &mut footer);
    }

    if workspace.focus.get() == Focus::Content && workspace.paper_row_note().is_some() {
        let key = KeyCode::Char(crate::workspace::all_notes::NOTE_KEY);
        footer.push(
            theme::shortcuts(&[("n", "Notes")]),
            Some(StatusCommand::Key(key)),
        );
    }

    footer.place(pane, content, min_body_rows);

    // These views draw their own shortcuts immediately above any route feedback.
    if workspace.inbox_screen() || workspace.notebook_screen() || workspace.question_screen() {
        footer.rule = Rect::default();
    }

    layout.footer = footer;
}

fn browse_footer(workspace: &Workspace, layout: &WorkspaceLayout, content: Rect) -> PaneFooter {
    const MIN_FOOTER_HEIGHT: u16 = 5;
    const MIN_RESULTS_ROWS: u16 = 4;
    const MIN_SUBJECT_ROWS: u16 = 5;

    if content.height < MIN_FOOTER_HEIGHT || content.width == 0 {
        return PaneFooter::default();
    }

    let mut footer = PaneFooter::new(content.width, 1);
    workspace_feedback(workspace, &mut footer);
    if let Some(feedback) = workspace.project_ui.feedback() {
        footer.project_feedback(feedback);
    }

    if let Some(message) = workspace.discovery.page_error() {
        footer.notice(message, true);
    }

    if layout.browse_note_status.is_empty()
        && let Some((paper, source)) = workspace.action_target()
    {
        paper_feedback(workspace, &mut footer, &paper.id, source);
    }

    // A short subject tree needs both the expanded category and its first child.
    let min_body = if workspace.discovery.actions_available() {
        MIN_RESULTS_ROWS
    } else {
        MIN_SUBJECT_ROWS
    };
    let rows = footer.lines.len() as u16 + 1;
    let [body, rule, _] = shortcut_rows(content, rows, min_body);
    let area = super::below_header(content, body.height);

    // Count the divider as a line between feedback and keys so clicks and hover
    // use the same row offsets as the rendered controls.
    if !rule.is_empty() {
        footer.lines.push(footer_rule(rule.width));
    }

    footer.dock(area);
    footer.max_rows = usize::from(area.height);
    footer.new_row();
    // Populate the shortcuts after Browse has measured the visible Preview column.
    footer
}

fn place_project_manager(workspace: &Workspace, layout: &mut WorkspaceLayout) {
    const MIN_MANAGER_BODY_ROWS: u16 = 3;

    let pane = layout.paper;
    let content = pane_content(pane);
    let content = footer_content(content);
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
        if command == KeyCode::Enter {
            footer.open_shortcut(label);

            // Count the green label's trailing space toward the next gap to avoid an extra footer row.
            footer.gap = CONTROL_GAP - 1;
            continue;
        }

        let command = StatusCommand::Key(command);
        let shortcut = theme::shortcuts(&[(key, label)]);
        if !footer.push(shortcut, Some(command)) {
            footer.link(command, label);
        }
        footer.gap = CONTROL_GAP;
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

    footer.place(pane, content, MIN_MANAGER_BODY_ROWS);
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
            let queue = &dashboard.queue;
            let queue_notice = queue.add_notice(&paper.id);
            let warning_needs_room = compact && retry && warning.is_some();
            let show_remove = !compact || (queue_notice.is_none() && project_feedback.is_none());
            if workspace.queue_shortcut_target().is_some() && !warning_needs_room {
                queued_saved_controls(footer, &open_label, show_remove);
            } else {
                footer.open_shortcut(&open_label);
                if !warning_needs_room {
                    if show_remove {
                        footer.shortcut(
                            StatusCommand::Key(KeyCode::Char(REMOVE_PAPER_KEY)),
                            REMOVE_PAPER_HINT,
                            "Remove",
                        );
                    }
                    add_actions(workspace, footer);
                }
            }

            if compact && queue_notice.is_some() {
                footer.new_row();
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

fn queued_saved_controls(footer: &mut PaneFooter, label: &str, show_remove: bool) {
    let actions = (StatusCommand::Actions, ACTIONS_HINT, "Actions");
    if !show_remove {
        footer.paper_controls(label, vec![actions], true, true);
        return;
    }

    let remove = (
        StatusCommand::Key(KeyCode::Char(REMOVE_PAPER_KEY)),
        REMOVE_PAPER_HINT,
        "Remove",
    );
    let remove_link = theme::shortcuts(&[(remove.1, remove.2)]);
    let actions_link = theme::shortcuts(&[(actions.1, actions.2)]);
    let queue_link = theme::shortcuts(&[(OPEN_QUEUE_HINT, Command::OpenQueue.label())]);
    let open = theme::action_label(label, theme::primary_action());

    // A bare removal key next to "Actions" reads as one shortcut. Wrap between
    // controls when each pair fits but the complete row does not.
    let gap = 1;
    let first = open.width() + gap + queue_link.width();
    let second = remove_link.width() + gap + actions_link.width();
    let pairs_fit = footer.max_rows > 1 && first.max(second) <= footer.width;
    if !pairs_fit || first + gap + second <= footer.width {
        footer.paper_controls(label, vec![remove, actions], true, true);
        return;
    }

    footer.gap = gap;
    if first + theme::keycap("Enter").width() <= footer.width {
        footer.open_shortcut(label);
    } else {
        footer.push(Line::from(open), Some(StatusCommand::Key(KeyCode::Enter)));
    }
    footer.push(queue_link, Some(StatusCommand::OpenQueue));

    // Leave room for the optional Notes shortcut after Actions.
    footer.new_row();
    footer.push(remove_link, Some(remove.0));
    footer.push(actions_link, Some(actions.0));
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
        if workspace.queue_shortcut_target().is_some() {
            let controls = vec![
                (add_papers, ADD_PAPERS_HINT, "Add papers"),
                (
                    StatusCommand::Key(KeyCode::Char(REMOVE_PAPER_KEY)),
                    REMOVE_PAPER_HINT,
                    "Remove",
                ),
                (StatusCommand::Actions, ACTIONS_HINT, "Actions"),
            ];
            footer.paper_controls(&open_label, controls, true, true);
            return;
        }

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

fn workspace_feedback(workspace: &Workspace, footer: &mut PaneFooter) {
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
}

fn route_controls(workspace: &Workspace, footer: &mut PaneFooter) {
    workspace_feedback(workspace, footer);
    if workspace.notebook_screen() {
        return;
    }

    if let Some(feedback) = workspace.project_ui.feedback() {
        footer.project_feedback(feedback);
    }
    if workspace.can_retry_saved_library() {
        footer.shortcut(StatusCommand::Key(KeyCode::Char('r')), "r", "Retry");
    }

    if let Some(error) = workspace.notes.error() {
        footer.notice(&error, true);
    }
    if !workspace.on_reading_queue()
        && let Some((paper, source)) = workspace.action_target()
    {
        paper_feedback(workspace, footer, &paper.id, source);
    }

    let queued = workspace.queue_shortcut_target().is_some();
    if !workspace.inbox_screen() && !(queued && workspace.project_screen()) {
        add_actions(workspace, footer);
        if queued {
            footer.queue_shortcut();
        }
    }
}

fn place_reader(workspace: &Workspace, layout: &mut WorkspaceLayout) {
    if workspace.can_retry_saved_library() && !layout.tree.is_empty() {
        let mut retry = PaneFooter::new(layout.tree.width, 1);
        retry.shortcut(StatusCommand::Key(KeyCode::Char('r')), "r", "Retry");
        retry.place(layout.tree, layout.tree, MIN_PANE_ROWS);
        layout.footer = retry;
    }

    let pdf = footer_content(pane_content(layout.paper));
    let side = footer_content(pane_content(layout.chat));
    if pdf.is_empty() && side.is_empty() {
        return;
    }

    let mut paper_keys = PaneFooter::new(pdf.width, 1);
    let mut side_keys = PaneFooter::new(side.width, 1);

    if pdf.height > MIN_PANE_ROWS {
        pdf_controls(workspace, &mut paper_keys);
    }
    if side.height > MIN_PANE_ROWS {
        side_controls(workspace, &mut side_keys, pdf.is_empty());
    }

    if workspace.focus.get() != Focus::Content {
        paper_keys.dim_controls();
    }
    if workspace.focus.get() != Focus::Assistant {
        side_keys.dim_controls();
    }

    let feedback = if pdf.is_empty() {
        &mut side_keys
    } else {
        &mut paper_keys
    };
    if !feedback.lines.is_empty() {
        reader_feedback(workspace, layout, feedback);
    }

    // Queue feedback may wrap. Keep both separators on the same row in columns.
    if pdf.y == side.y && !side.is_empty() && !pdf.is_empty() {
        let rows = paper_keys.lines.len().max(side_keys.lines.len());
        paper_keys.lines.resize(rows, Line::default());
        side_keys.lines.resize(rows, Line::default());
    }

    paper_keys.place(layout.paper, pdf, MIN_PANE_ROWS);
    side_keys.place(layout.chat, side, MIN_SIDE_ROWS);
    layout.pdf_footer = paper_keys;
    layout.side_footer = side_keys;
}

fn pdf_controls(workspace: &Workspace, footer: &mut PaneFooter) {
    let queued = workspace.content_queue_target().is_some();
    let ready = workspace.active_document().is_some();

    if workspace.evidence_target().is_some() {
        evidence_controls(workspace, footer);
    } else if ready {
        pdf_back_control(footer, queued);
    } else {
        footer.shortcut(StatusCommand::Key(KeyCode::Esc), "Esc", "Back");
    }

    if !ready {
        return;
    }

    let actions = theme::shortcuts(&[(ACTIONS_HINT, "Actions")]);
    if !footer.push(actions, Some(StatusCommand::Actions)) {
        let key = Line::from(theme::keycap(ACTIONS_HINT));
        footer.push(key, Some(StatusCommand::Actions));
    }

    if queued {
        footer.queue_shortcut();
    }
}

fn pdf_back_control(footer: &mut PaneFooter, queued: bool) {
    let controls = theme::shortcuts(&[("Esc", "Back"), (ACTIONS_HINT, "Actions")]);
    let mut required = controls.width();
    if queued {
        let queue = theme::shortcuts(&[(OPEN_QUEUE_HINT, Command::OpenQueue.label())]);
        if required + CONTROL_GAP + queue.width() > footer.width {
            footer.gap = 1;
        }
        required += theme::keycap(OPEN_QUEUE_HINT).width();
    }

    // Keep Actions reachable even when a resized PDF only fits one keycap.
    let escape = StatusCommand::Key(KeyCode::Esc);
    if required <= footer.width {
        footer.shortcut(escape, "Esc", "Back");
    } else {
        let back = Line::from(theme::keycap("Esc"));
        let minimum = back.width() + footer.gap + theme::keycap(ACTIONS_HINT).width();
        if minimum <= footer.width {
            footer.push(back, Some(escape));
        }
    }
}

fn side_controls(workspace: &Workspace, footer: &mut PaneFooter, standalone: bool) {
    let escape = if !workspace.notes.visible {
        workspace.assistant.is_pending().then_some("Cancel")
    } else if workspace.editor_input_mode() == EditorInputMode::Vim {
        workspace.notes.vim_escape_label()
    } else {
        None
    };

    footer.shortcut(StatusCommand::Actions, EDITOR_ACTIONS_HINT, "Actions");

    // Back already lives below the PDF. Show Escape here when the editor
    // handles it first, or when the PDF is hidden.
    let command = StatusCommand::Key(KeyCode::Esc);
    if !workspace.notes.visible && workspace.assistant.command_suggestions_open() {
        let mut dismiss = theme::shortcuts(&[("Esc", "Dismiss")]);
        if !footer.fits(&dismiss) {
            dismiss = Line::from(theme::keycap("Esc"));
        }

        footer.push(dismiss, Some(command));
    } else if let Some(label) = escape.or(standalone.then_some("Back")) {
        footer.shortcut(command, "Esc", label);
    }

    if standalone {
        footer.link(StatusCommand::FocusPdf, "PDF");
    }

    let (key, hint, label) = if workspace.notes.visible {
        ('s', EDITOR_SAVE_HINT, workspace.notes.save_label())
    } else if !workspace.assistant.is_pending() {
        ('e', "Ctrl-e", "Explain")
    } else {
        return;
    };

    footer.shortcut(StatusCommand::EditorControl(key), hint, label);
}

fn reader_feedback(workspace: &Workspace, layout: &WorkspaceLayout, footer: &mut PaneFooter) {
    let Some(reader) = &workspace.reader else {
        return;
    };
    let id = &reader.paper.id;
    let side_notice = super::note_error_in_side_pane(layout, workspace);
    if workspace.notes.visible
        && let Some(message) = side_notice
    {
        // A short editor cannot show both the warning and the draft. Move the
        // complete warning to the footer only when it will not fit above.
        let content = footer_content(pane_content(layout.chat));
        footer.place(layout.chat, content, MIN_SIDE_ROWS);
        let body = footer.body_for(layout.chat).unwrap_or(layout.chat);
        let notes = super::notes_content(body, side_notice);

        if notes.height < super::super::notes::MIN_FEEDBACK_ROWS {
            let rows = super::super::notes::feedback_rows(message, content.width);
            footer.max_rows += usize::from(rows);
            footer.notice(message, true);
        }
        return;
    }

    footer.max_rows = READER_FEEDBACK_ROWS;
    workspace_feedback(workspace, footer);
    if let Some(feedback) = workspace.project_ui.feedback() {
        footer.project_feedback(feedback);
    }
    if layout.paper.is_empty()
        && workspace.notes.visible
        && let Some(status) = workspace.dashboard.save_status(id)
    {
        let label = Line::styled(status.to_owned(), theme::muted());
        if footer.fits(&label) {
            footer.push(label, None);
        }
    }

    if (!workspace.notes.visible || layout.chat.is_empty())
        && let Some(error) = workspace.notes.error()
    {
        footer.notice(&error, true);
    }

    paper_feedback(workspace, footer, id, Source::ReaderPdf);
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
        footer.notice(feedback, false);
    } else if !queue.contains(id)
        && matches!(source, Source::Browse | Source::Inbox)
        && let Some(status) = dashboard.browse_save_status(id)
    {
        footer.notice(status, false);
    }
}

fn add_actions(workspace: &Workspace, footer: &mut PaneFooter) {
    if let Some((paper, source)) = workspace.action_target()
        && !workspace.available_actions(paper, source).is_empty()
    {
        footer.shortcut(StatusCommand::Actions, ACTIONS_HINT, "Actions");
    }
}

struct GlobalStatus {
    indicator: Option<Span<'static>>,
    tree: Line<'static>,
    tree_area: Rect,
    controls: PaneFooter,
}

impl GlobalStatus {
    fn new(layout: &WorkspaceLayout, workspace: &Workspace) -> Self {
        let area = layout.status;
        let width = usize::from(area.width);
        let indicator = if workspace.prefix.armed && !workspace.overlay_open() {
            Self::prefix_indicator(width)
        } else {
            None
        };
        let indicator_width = indicator.as_ref().map_or(0, Span::width);
        let width = width - indicator_width;

        let prefix = Prefix::LABEL;
        let tree_key = format!("{prefix} t");
        let tree_label = if layout.tree.is_empty() {
            "Show tree"
        } else {
            "Hide tree"
        };
        let tree = theme::shortcuts(&[(&tree_key, tree_label)]);
        let controls = Self::right_controls(area, width, tree.width());

        let tree_width = if tree.width() + CONTROL_GAP <= width - usize::from(controls.area.width) {
            tree.width() as u16
        } else {
            0
        };
        let tree_area = Rect::new(
            area.x + indicator_width as u16,
            area.y,
            tree_width,
            area.height,
        );

        Self {
            indicator,
            tree,
            tree_area,
            controls,
        }
    }

    fn right_controls(area: Rect, width: usize, tree_width: usize) -> PaneFooter {
        let prefix = Prefix::LABEL;
        let settings_key = format!("{prefix} {SETTINGS_KEY}");
        let keybindings_key = format!("{prefix} {KEYBINDINGS_KEY}");
        let settings = theme::shortcuts(&[(&settings_key, "Settings")]);
        let settings_keycap = Line::from(theme::keycap(&settings_key));
        let keybindings_keycap = Line::from(theme::keycap(&keybindings_key));
        let (settings_keycap, keybindings_keycap) = if settings_keycap.width() > width {
            (
                Line::from(theme::keycap(&SETTINGS_KEY.to_string())),
                Line::from(theme::keycap(&KEYBINDINGS_KEY.to_string())),
            )
        } else {
            (settings_keycap, keybindings_keycap)
        };

        let both_keycaps = settings_keycap.width() + CONTROL_GAP + keybindings_keycap.width();
        let labeled_settings_and_keycap =
            settings.width() + CONTROL_GAP + keybindings_keycap.width();
        let compact_settings = both_keycaps <= width && labeled_settings_and_keycap > width;
        let settings = if compact_settings || settings.width() > width {
            settings_keycap
        } else {
            settings
        };

        let keybindings = Self::keybindings_control(
            &keybindings_key,
            keybindings_keycap,
            width.saturating_sub(settings.width() + CONTROL_GAP),
            tree_width,
        );
        let actions_width = settings.width()
            + keybindings
                .as_ref()
                .map_or(0, |line| CONTROL_GAP + line.width());

        let prefix_hint = theme::shortcuts(&[(prefix, "Prefix")]);
        let mut controls = PaneFooter::new(width as u16, 1);
        if tree_width + CONTROL_GAP + prefix_hint.width() + CONTROL_GAP + actions_width <= width {
            controls.push(prefix_hint, None);
        }

        controls.push(settings, Some(StatusCommand::Prefix(SETTINGS_KEY)));
        if let Some(keybindings) = keybindings {
            controls.push(keybindings, Some(StatusCommand::Prefix(KEYBINDINGS_KEY)));
        }

        let used = controls.lines.first().map_or(0, Line::width) as u16;
        controls.dock(Rect::new(area.right() - used, area.y, used, area.height));
        controls
    }

    fn keybindings_control(
        key: &str,
        keycap: Line<'static>,
        available: usize,
        tree_width: usize,
    ) -> Option<Line<'static>> {
        let keybindings = theme::shortcuts(&[(key, "Keybindings")]);
        let help = theme::shortcuts(&[(key, "Help")]);
        let with_tree = available.saturating_sub(tree_width + CONTROL_GAP);

        // Try shorter labels before dropping the tree toggle.
        if keybindings.width() <= with_tree {
            return Some(keybindings);
        }
        if help.width() <= with_tree {
            return Some(help);
        }
        if keycap.width() <= with_tree {
            return Some(keycap);
        }

        [help, keycap]
            .into_iter()
            .find(|line| line.width() <= available)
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
    if status.tree_area.contains(point) {
        return Some(StatusCommand::Prefix('t'));
    }

    status.controls.command_at(point)
}

pub(super) fn draw_status_bar(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    let area = layout.status;
    if area.is_empty() {
        return;
    }

    let status = GlobalStatus::new(layout, workspace);
    frame.render_widget(Block::default().style(theme::text()), area);
    if let Some(label) = status.indicator {
        let indicator_area = Rect {
            width: label.width() as u16,
            ..area
        };
        frame.render_widget(Line::from(label), indicator_area);
    }

    frame.render_widget(Paragraph::new(status.tree), status.tree_area);
    status.controls.draw(frame);

    if !workspace.overlay_open() {
        let hover = workspace.hover.borrow();
        hover.paint(frame, status.tree_area);
        status.controls.hover_actions(frame, &hover);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_controls_share_one_rule_and_give_it_up_before_the_body() {
        let area = Rect::new(4, 5, 50, 5);
        let [body, rule, keys] = shortcut_rows(area, 2, 2);

        assert_eq!(body, Rect::new(4, 5, 50, 2));
        assert_eq!(rule, Rect::new(4, 7, 50, 1));
        assert_eq!(keys, Rect::new(4, 8, 50, 2));

        let short = Rect { height: 4, ..area };
        let [short_body, short_rule, short_keys] = shortcut_rows(short, 2, 2);

        assert_eq!(short_body, body);
        assert!(short_rule.is_empty());
        assert_eq!(short_keys.height, keys.height);
        assert_eq!(short_keys.bottom(), short.bottom());
    }

    #[test]
    fn open_action_fits_exactly_and_keeps_its_padding_when_compacted() {
        let available =
            theme::keycap_action("Enter", "Open", theme::primary_action()).width() as u16;

        for (width, expected) in [(available, " Enter  Open "), (available - 1, " Open ")] {
            let mut footer = PaneFooter::new(width, 1);
            footer.dock(Rect::new(0, 0, width, 1));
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
