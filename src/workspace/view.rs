use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::theme::{self, ACCENT, MUTED};

use super::{
    Focus, PaneSizes, Workspace,
    actions::{Command, Source},
    discovery,
    keybindings::Prefix,
    navigation::ReaderOrigin,
    pane_navigation::{MIN_CHAT_HEIGHT, MIN_CHAT_WIDTH, MIN_PANE_WIDTH, clamp_split_size},
    paper_side,
    text::trailing_excerpt,
};

const MULTIPANE_WIDTH: u16 = 100;
const MULTIPANE_HEIGHT: u16 = 20;
const SIDEBAR_WIDTH: u16 = 24;
const CHAT_PERCENT: u16 = 38;
const UPPER_PERCENT: u16 = 55;
const STATUS_HEIGHT: u16 = 1;
// Two borders, the Saved heading, and one row for the selected edition.
const MIN_SAVED_HEIGHT_WITH_FEEDBACK: u16 = 4;
const MIN_BROWSE_FRAME_ROWS: u16 = 16;
const MIN_BROWSE_FRAME_COLUMNS: u16 = 18;

#[derive(Default)]
pub(super) struct WorkspaceLayout {
    pub(super) tree: Rect,
    pub(super) paper: Rect,
    pub(super) chat: Rect,
    browse_note_status: Rect,
    browse_note_retry: Rect,
    saved_queue_feedback: Rect,
    saved_queue_open: Rect,
    saved_project_feedback: Option<SavedProjectFeedback>,
    status: Rect,
}

struct SavedProjectFeedback {
    area: Rect,
    paragraph: Paragraph<'static>,
}

impl Workspace {
    pub(super) fn workspace_layout(&self, area: Rect) -> WorkspaceLayout {
        let mut layout = WorkspaceLayout::with_sizes(area, self);
        if self.browse.is_some()
            && self.discovery.actions_available()
            && self
                .discovery
                .selected_paper()
                .is_some_and(|paper| self.dashboard.note_membership_failed(&paper.id))
        {
            layout.reserve_browse_note_recovery();
        }
        if area.width < MULTIPANE_WIDTH {
            if let Some((feedback, can_open)) = saved_queue_feedback(self) {
                layout.reserve_saved_queue_feedback(feedback, can_open);
            }
            if let Some(feedback) = saved_project_feedback(self) {
                layout.reserve_saved_project_feedback(feedback);
            }
        }

        if self.browse.is_none()
            && let Some(focus) = self.zoom
        {
            let workspace = [layout.paper, layout.chat]
                .into_iter()
                .filter(|pane| !pane.is_empty())
                .reduce(Rect::union)
                .unwrap_or_default();
            layout.paper = Rect::default();
            layout.chat = Rect::default();

            match focus {
                Focus::Content => layout.paper = workspace,
                Focus::Assistant => layout.chat = workspace,
                Focus::Navigation => {}
            }
        }

        layout
    }
}

pub(super) fn fits_wide_panes(area: Rect) -> bool {
    area.width >= MULTIPANE_WIDTH && area.height.saturating_sub(STATUS_HEIGHT) >= MULTIPANE_HEIGHT
}

impl WorkspaceLayout {
    fn with_sizes(area: Rect, workspace: &Workspace) -> Self {
        let focus = workspace.focus.get();
        let sizes = workspace.pane_sizes;
        let status_height = if area.height > STATUS_HEIGHT {
            STATUS_HEIGHT
        } else {
            0
        };
        let [body, status] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(status_height)]).areas(area);
        let mut layout = Self {
            status,
            ..Self::default()
        };

        if body.height < MULTIPANE_HEIGHT {
            layout.set_pane(focus, body);
            return layout;
        }

        let paper_open = workspace.browse.is_none() && workspace.active_document().is_some();
        // Texo keeps chat below the focused upper workspace when columns do not fit.
        if !fits_wide_panes(area) {
            if !paper_open || focus == Focus::Navigation {
                layout.set_pane(focus, body);
                return layout;
            }

            let upper_height = match sizes.upper {
                Some(height) => {
                    let height = clamp_split_size(
                        i32::from(height),
                        body.height,
                        workspace.minimum_upper_height(),
                        MIN_CHAT_HEIGHT,
                    );
                    Constraint::Length(height)
                }
                None => Constraint::Percentage(UPPER_PERCENT),
            };
            let [upper, chat] =
                Layout::vertical([upper_height, Constraint::Min(MIN_CHAT_HEIGHT)]).areas(body);
            layout.paper = upper;
            layout.chat = chat;
            return layout;
        }

        let visible_sidebar = sidebar_width(body.width, sizes, paper_open);
        if !paper_open {
            let sidebar = if workspace.wide_tree_visible {
                visible_sidebar
            } else {
                0
            };
            [layout.tree, layout.paper] =
                Layout::horizontal([Constraint::Length(sidebar), Constraint::Fill(1)]).areas(body);
            return layout;
        }

        let visible_content = body.width - visible_sidebar;
        let chat_width = sizes
            .chat
            .unwrap_or_else(|| (u32::from(body.width) * u32::from(CHAT_PERCENT) / 100) as u16);
        let (sidebar, chat) = if workspace.wide_tree_visible {
            (visible_sidebar, chat_width)
        } else {
            (
                0,
                scale_pane_width(chat_width.min(visible_content), visible_content, body.width),
            )
        };
        let chat = chat.clamp(MIN_CHAT_WIDTH, body.width - sidebar - MIN_PANE_WIDTH);
        [layout.tree, layout.paper, layout.chat] = Layout::horizontal([
            Constraint::Length(sidebar),
            Constraint::Min(MIN_PANE_WIDTH),
            Constraint::Length(chat),
        ])
        .areas(body);
        layout
    }

    pub(super) fn panes(&self) -> [(Focus, Rect); 3] {
        [
            (Focus::Navigation, self.tree),
            (Focus::Content, self.paper),
            (Focus::Assistant, self.chat),
        ]
    }

    fn reserve_browse_note_recovery(&mut self) {
        let width = self.paper.width.saturating_sub(2);
        if width == 0 {
            return;
        }

        let [status, retry] = browse_note_recovery_labels();
        let status_width = Line::from(status).width() as u16;
        let retry_width = Line::from(retry).width() as u16;
        let stacked = status_width + retry_width > width;
        let status_rows = super::notes::feedback_rows(status, width);
        let retry_rows = super::notes::feedback_rows(retry, width);
        let height = if stacked { status_rows + retry_rows } else { 1 };
        if self.paper.height <= height {
            return;
        }

        self.paper.height -= height;
        let x = self.paper.x + 1;
        let y = self.paper.bottom();
        self.browse_note_status = Rect::new(x, y, status_width.min(width), status_rows);
        let (retry_x, retry_y) = if stacked {
            (x, y + status_rows)
        } else {
            (x + status_width, y)
        };
        self.browse_note_retry = Rect::new(retry_x, retry_y, retry_width.min(width), retry_rows);
    }

    fn reserve_saved_queue_feedback(&mut self, feedback: &str, can_open: bool) {
        let width = self.status.width.saturating_sub(1);
        if width == 0 {
            return;
        }

        let feedback_width = Line::from(feedback).width() as u16;
        let feedback_rows = super::notes::feedback_rows(feedback, width);
        let open_width = Line::from(Command::OpenQueue.label()).width() as u16;
        let show_open = can_open && open_width <= width;
        let inline_open = show_open && feedback_width + 2 + open_width <= width;
        let height = feedback_rows + u16::from(show_open && !inline_open);
        // Leave room for the library heading, filter controls and selected row.
        if self.paper.height <= height + 2 {
            return;
        }

        self.paper.height -= height;
        let x = self.status.x + 1;
        let y = self.status.y - height;
        self.saved_queue_feedback = Rect::new(x, y, feedback_width.min(width), feedback_rows);
        if show_open {
            let (open_x, open_y) = if inline_open {
                (x + feedback_width + 2, y)
            } else {
                (x, y + feedback_rows)
            };
            self.saved_queue_open = Rect::new(open_x, open_y, open_width, 1);
        }
    }

    fn reserve_saved_project_feedback(&mut self, feedback: &str) {
        let width = self.paper.width.saturating_sub(1);
        let available_rows = usize::from(
            self.paper
                .height
                .saturating_sub(MIN_SAVED_HEIGHT_WITH_FEEDBACK),
        );
        if width <= 1 || available_rows == 0 {
            return;
        }

        // Leave one column for the omission marker if the full destination cannot fit.
        let wrap_width = usize::from(width - 1);
        let mut rows = textwrap::wrap(feedback, wrap_width);
        let omitted = rows.len().saturating_sub(available_rows);
        if omitted > 0 {
            if available_rows == 1 {
                let suffix = trailing_excerpt(feedback, wrap_width);
                rows = vec![format!("…{suffix}").into()];
            } else {
                rows.drain(1..=omitted);
                rows[0] = format!("{}…", rows[0]).into();
                if available_rows == 2 {
                    rows[1] = trailing_excerpt(feedback, wrap_width).into();
                }
            }
        }

        let height = rows.len() as u16;
        let lines: Vec<_> = rows
            .into_iter()
            .map(|row| Line::raw(row.into_owned()))
            .collect();
        self.paper.height -= height;
        self.saved_project_feedback = Some(SavedProjectFeedback {
            area: Rect::new(self.paper.x + 1, self.paper.bottom(), width, height),
            paragraph: Paragraph::new(lines).style(theme::muted().bg(theme::ELEVATED)),
        });
    }

    pub(super) fn pane(&self, focus: Focus) -> Rect {
        match focus {
            Focus::Navigation => self.tree,
            Focus::Content => self.paper,
            Focus::Assistant => self.chat,
        }
    }

    fn set_pane(&mut self, focus: Focus, area: Rect) {
        match focus {
            Focus::Navigation => self.tree = area,
            Focus::Content => self.paper = area,
            Focus::Assistant => self.chat = area,
        }
    }
}

pub(super) fn sidebar_width(workspace_width: u16, sizes: PaneSizes, paper_open: bool) -> u16 {
    let minimum_workspace = MIN_PANE_WIDTH + if paper_open { MIN_CHAT_WIDTH } else { 0 };

    sizes
        .sidebar
        .unwrap_or(SIDEBAR_WIDTH)
        .clamp(MIN_PANE_WIDTH, workspace_width - minimum_workspace)
}

pub(super) fn scale_pane_width(width: u16, old_total: u16, new_total: u16) -> u16 {
    let scaled = u32::from(width) * u32::from(new_total);
    let rounded = (scaled + u32::from(old_total) / 2) / u32::from(old_total);
    rounded as u16
}

pub(super) fn draw(frame: &mut Frame, workspace: &Workspace) {
    let area = frame.area();
    let layout = workspace.workspace_layout(area);
    frame.render_widget(Block::default().style(theme::text()), area);
    {
        let mut graphics = workspace.graphics.borrow_mut();
        graphics.begin_frame(area.as_size());
        graphics.set_occluded(
            workspace.browse.is_some() || workspace.overlay_open() || layout.paper.is_empty(),
        );
    }

    workspace.dashboard.begin_frame();
    workspace.sidebar.draw(
        frame,
        layout.tree,
        &workspace.discovery.favorite_subjects(),
        super::sidebar::Presentation {
            counts: super::sidebar::Counts {
                saved: workspace.dashboard.saved_count(),
                inbox_unread: workspace.inbox.state.unread_count(),
                up_next: workspace.dashboard.queue.up_next_count(),
            },
            active: workspace.destination,
            focused: workspace.focus.get() == Focus::Navigation,
            allow_hover: !workspace.overlay_open(),
        },
    );
    if workspace.browse.is_some() {
        workspace.dashboard.hide();
        let focused = workspace.focus.get() == Focus::Content;
        let framed = browse_has_frame(layout.paper);
        let inner = if framed {
            draw_pane_border(frame, layout.paper, focused)
        } else {
            layout.paper
        };
        discovery::view::draw(
            frame,
            inner,
            &workspace.discovery,
            framed,
            workspace.discovery_has_focus(),
            !workspace.overlay_open(),
            &workspace.pdf_loading,
        );
        draw_browse_note_recovery(frame, &layout);
    } else {
        draw_paper(frame, &layout, workspace);
        draw_right_pane(frame, &layout, workspace);
    }
    draw_saved_queue_feedback(frame, &layout, workspace);
    if let Some(feedback) = &layout.saved_project_feedback {
        frame.render_widget(&feedback.paragraph, feedback.area);
    }
    draw_status_bar(frame, &layout, workspace);

    if workspace.focus.get() == Focus::Assistant
        && !workspace.notes.visible
        && !workspace.overlay_open()
    {
        workspace
            .assistant
            .draw_command_suggestions(frame, chat_suggestions_area(workspace, layout.chat));
    }
    workspace.assistant.draw_provider_dialog(frame);

    if let Some(capture) = &workspace.notebook.capture {
        capture.draw(frame);
    }
    if let Some(help) = &workspace.shortcuts {
        help.draw(frame);
    }
    if let Some(menu) = &workspace.actions {
        menu.draw(frame);
    }
    workspace.questions.draw_overlay(frame, area);
    workspace
        .project_ui
        .draw_dialog(frame, workspace.dashboard.saved());
    if let Some(dialog) = &workspace.confirmation {
        dialog.draw(frame);
    }
}

pub(super) fn below_header(area: Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    Rect {
        y: area.y + height,
        height: area.height - height,
        ..area
    }
}

pub(super) fn pane_content(area: Rect) -> Rect {
    if area.width < 3 || area.height < 3 {
        return area;
    }
    Block::bordered().inner(area)
}

pub(super) fn inbox_content(area: Rect) -> Rect {
    super::inbox::view::inset_content(pane_content(area))
}

pub(super) fn browse_has_frame(area: Rect) -> bool {
    // Keep search, results and their actions available in very small terminals.
    area.height >= MIN_BROWSE_FRAME_ROWS && area.width >= MIN_BROWSE_FRAME_COLUMNS
}

fn draw_pane_border(frame: &mut Frame, area: Rect, focused: bool) -> Rect {
    let body = pane_content(area);
    if body != area {
        let color = if focused {
            theme::ACCENT
        } else {
            theme::DIVIDER
        };
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(color)),
            area,
        );
    }
    body
}

fn draw_paper(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    let area = layout.paper;
    if area.is_empty() {
        workspace.dashboard.hide();
        return;
    }

    let focused = workspace.focus.get() == Focus::Content;
    if workspace.question_screen() {
        workspace.dashboard.hide();
        workspace.draw_question_screen(frame, area, focused);
        return;
    }

    let inner = draw_pane_border(frame, area, focused);
    let inset = inner.inner(theme::pane_inset(inner));
    if workspace.notebook_screen() {
        workspace.dashboard.hide();
        workspace.notebook.draw(frame, inset, focused, |id| {
            workspace
                .notebook_paper(id)
                .map(|paper| paper.title.clone())
        });
    } else if let Some(reader) = &workspace.reader {
        workspace.dashboard.hide();
        let stacked_above_chat = !layout.chat.is_empty() && area.bottom() == layout.chat.y;
        reader.draw(
            frame,
            inner,
            stacked_above_chat,
            &workspace.dashboard,
            &mut workspace.graphics.borrow_mut(),
            &workspace.pdf_loading,
        );
    } else if workspace.on_reading_queue() {
        workspace.dashboard.hide();
        workspace
            .dashboard
            .queue
            .draw(frame, inset, &workspace.dashboard, focused);
    } else if workspace.inbox_screen() {
        workspace.dashboard.hide();
        let actions_available = workspace
            .action_target()
            .is_some_and(|(paper, source)| !workspace.available_actions(paper, source).is_empty());
        workspace.inbox.view.draw(
            frame,
            inbox_content(area),
            &workspace.inbox.state,
            &workspace.inbox.status(),
            super::inbox::view::Controls {
                focused,
                actions_available,
            },
            &mut workspace.dashboard.thumbnails.borrow_mut(),
        );
    } else if workspace.project_screen() {
        workspace.dashboard.hide();
        workspace.draw_project_screen(frame, inset);
    } else {
        workspace.dashboard.draw(
            frame,
            inner,
            focused,
            !workspace.overlay_open(),
            &workspace.pdf_loading,
        );
    }
}

fn draw_right_pane(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    let area = layout.chat;
    if area.is_empty() {
        return;
    }

    let focused = workspace.focus.get() == Focus::Assistant;
    let active = workspace.paper_side_mode();
    let inner = right_pane_inner(workspace, area);
    if inner != area {
        draw_pane_border(frame, area, focused);
    }

    let current_page = workspace.active_document().map(|(_, _, requested)| {
        workspace
            .graphics
            .borrow()
            .displayed_position()
            .unwrap_or(requested)
            .page
    });
    let accepts_input = focused && !workspace.overlay_open();
    if workspace.notes.visible {
        let notice = note_error_in_side_pane(layout, workspace);
        workspace
            .notes
            .draw(frame, notes_content(area, notice), accepts_input, notice);
    } else {
        workspace
            .assistant
            .draw(frame, inner, current_page, accepts_input, ACCENT, MUTED);
    }

    if let Some(page) = current_page {
        paper_side::draw_heading(frame, paper_side_heading(workspace, area), active, page);
    }
}

pub(super) fn note_error_in_side_pane(
    layout: &WorkspaceLayout,
    workspace: &Workspace,
) -> Option<&'static str> {
    if !layout.paper.is_empty() {
        return None;
    }

    let reader = workspace.reader.as_ref()?;
    workspace
        .dashboard
        .note_membership_failed(&reader.paper.id)
        .then_some(super::library::NOTE_MEMBERSHIP_ERROR)
}

pub(super) fn paper_side_heading(workspace: &Workspace, area: Rect) -> Rect {
    if workspace.active_document().is_none() {
        return Rect::default();
    }

    let inner = theme::paper_side_content(right_pane_inner(workspace, area));
    let fits = if workspace.notes.visible {
        inner.height > 1
    } else {
        workspace.assistant.heading_fits(inner)
    };
    Rect {
        height: u16::from(fits),
        ..inner
    }
}

pub(super) fn chat_suggestions_area(workspace: &Workspace, area: Rect) -> Rect {
    let inner = pane_content(area);
    let heading = paper_side_heading(workspace, area);
    if !heading.is_empty() && (inner.y..inner.bottom()).contains(&heading.y) {
        return below_header(inner, heading.bottom() - inner.y);
    }

    inner
}

fn right_pane_inner(workspace: &Workspace, area: Rect) -> Rect {
    if workspace.notes.visible {
        paper_side_inner(area)
    } else {
        chat_pane_content(workspace, area)
    }
}

pub(super) fn notes_content(area: Rect, notice: Option<&str>) -> Rect {
    let inner = theme::paper_side_content(paper_side_inner(area));
    let mut header_rows = match inner.height {
        0 | 1 => 0,
        2 | 3 => 1,
        _ => 2,
    };
    if header_rows > 1
        && let Some(notice) = notice
    {
        let rows_with_editor = super::notes::feedback_rows(notice, inner.width) + 1;
        if inner.height.saturating_sub(header_rows) < rows_with_editor {
            // Use the gap below the mode switch when the warning needs another line.
            header_rows -= 1;
        }
    }

    below_header(inner, header_rows)
}

fn paper_side_inner(area: Rect) -> Rect {
    let inner = pane_content(area);
    if inner.height >= 2 { inner } else { area }
}

pub(super) fn chat_pane_content(workspace: &Workspace, area: Rect) -> Rect {
    let inner = paper_side_inner(area);
    if workspace.assistant.feedback_fits(inner) {
        inner
    } else {
        area
    }
}

pub(super) fn draw_empty_state(frame: &mut Frame, area: Rect, message: &str) {
    frame.render_widget(
        Paragraph::new(message)
            .style(theme::muted())
            .wrap(Wrap { trim: true }),
        area,
    );
}

#[derive(Clone, Copy)]
pub(super) enum StatusCommand {
    Prefix(char),
    AttachEvidence,
    CancelEvidence,
    Key(KeyCode),
    RetryNoteMembership,
    OpenQueue,
}

struct StatusBar {
    actions: Vec<(u16, u16, StatusCommand)>,
    areas: [Rect; 3],
    tree: Line<'static>,
    controls: Line<'static>,
    message: Line<'static>,
    help_width: u16,
    focus_pdf: bool,
}

impl StatusBar {
    fn new(layout: &WorkspaceLayout, workspace: &Workspace) -> Self {
        let area = layout.status;
        let width = usize::from(area.width);
        let prefix = Prefix::LABEL;
        let help = format!("{prefix} ?");
        let tree = format!("{prefix} t");
        let tree_action = if layout.tree.is_empty() {
            "Show tree"
        } else {
            "Hide tree"
        };
        let mut tree = theme::shortcuts(&[(&tree, tree_action)]);
        tree.push_span("  ");

        let focus_pdf =
            workspace.browse.is_none() && layout.paper.is_empty() && workspace.reader.is_some();
        let pdf = format!("{prefix} p");
        let full_help = theme::shortcuts(&[(&help, "Shortcuts")]);
        let short_help = theme::shortcuts(&[(&help, "Help")]);
        let help_key = Line::from(theme::keycap(&help));
        let message_budget = width.saturating_sub(short_help.width());
        let status = status_message(workspace, layout, message_budget);
        let message = status.line;
        let error_needs_space = status.has_error && message.width() + help_key.width() > width;

        let (mut controls, help_width) = if error_needs_space {
            (Line::default(), 0)
        } else if focus_pdf {
            let both = theme::shortcuts(&[(&pdf, "PDF"), (&help, "Help")]);
            let pdf_only = theme::shortcuts(&[(&pdf, "PDF")]);
            if both.width() + message.width() > width {
                (pdf_only, 0)
            } else {
                (both, short_help.width())
            }
        } else {
            let full = theme::shortcuts(&[(prefix, "Prefix"), (&help, "Shortcuts")]);
            if tree.width() + full.width() + message.width() <= width {
                (full, full_help.width())
            } else if message.width() + short_help.width() <= width {
                let help_width = short_help.width();
                (short_help, help_width)
            } else {
                // Keep complete labeled actions clickable on the shortest footer.
                let help_width = help_key.width();
                (help_key, help_width)
            }
        };

        if tree.width() + controls.width() + message.width() > width {
            tree = Line::default();
        }

        if workspace.prefix.armed
            && let Some(key) = controls.spans.first_mut()
        {
            key.style = theme::text().fg(theme::BACKGROUND).bg(theme::ACCENT);
        }

        let areas = Layout::horizontal([
            Constraint::Length(tree.width() as u16),
            Constraint::Min(0),
            Constraint::Length(controls.width().min(width) as u16),
        ])
        .areas(area);
        Self {
            areas,
            tree,
            actions: status.actions,
            controls,
            message,
            help_width: help_width as u16,
            focus_pdf,
        }
    }

    fn command_at(&self, point: Position) -> Option<StatusCommand> {
        let [tree, message, controls] = self.areas;
        if message.contains(point) {
            let x = point.x - message.x;
            if let Some(&(_, _, command)) = self
                .actions
                .iter()
                .find(|&&(start, end, _)| start <= x && x < end && end <= message.width)
            {
                return Some(command);
            }
        }
        if tree.contains(point) {
            return Some(StatusCommand::Prefix('t'));
        }
        if controls.contains(point) {
            if point.x >= controls.right().saturating_sub(self.help_width) {
                return Some(StatusCommand::Prefix('?'));
            }
            if self.focus_pdf {
                return Some(StatusCommand::Prefix('p'));
            }
        }
        None
    }
}

#[derive(Default)]
struct StatusMessage {
    line: Line<'static>,
    actions: Vec<(u16, u16, StatusCommand)>,
    has_error: bool,
}

impl StatusMessage {
    fn separate(&mut self) {
        if self.line.width() > 0 {
            self.line.push_span("  ");
        }
    }

    fn add_action(&mut self, command: StatusCommand, binding: &str, description: &str) {
        self.separate();
        let start = self.line.width() as u16;
        self.line
            .spans
            .extend(theme::shortcuts(&[(binding, description)]).spans);
        self.actions
            .push((start, self.line.width() as u16, command));
    }

    fn fits_action(&self, binding: &str, label: &str, width: usize) -> bool {
        let control = theme::shortcuts(&[(binding, label)]);
        self.line.width() == 0 || self.line.width() + 2 + control.width() <= width
    }

    fn show_queue_feedback(&mut self, feedback: &str, can_open: bool, width: usize) {
        self.separate();
        self.line.push_span(feedback.to_owned());

        let open_label = Command::OpenQueue.label();
        if can_open && self.line.width() + 2 + open_label.len() <= width {
            self.add_link(StatusCommand::OpenQueue, open_label);
        }
    }

    fn add_link(&mut self, command: StatusCommand, label: &'static str) {
        self.separate();
        let start = self.line.width() as u16;
        self.line
            .push_span(Span::styled(label, theme::pane_title(true)));
        self.actions
            .push((start, self.line.width() as u16, command));
    }

    fn show_error(&mut self, message: String) {
        self.separate();
        self.line
            .push_span(Span::styled(message, Style::default().fg(theme::ERROR)));
        self.has_error = true;
    }
}

fn status_message(
    workspace: &Workspace,
    layout: &WorkspaceLayout,
    width_with_help: usize,
) -> StatusMessage {
    let mut message = StatusMessage::default();
    if !workspace.overlay_open() && workspace.notebook.appended.is_some() {
        if message.fits_action("Ctrl-x o", "Open notebook", width_with_help) {
            message.add_action(StatusCommand::Prefix('o'), "Ctrl-x o", "Open notebook");
        } else {
            message.add_link(StatusCommand::Prefix('o'), "Open notebook");
        }
    }
    if workspace.notebook_screen() {
        return message;
    }

    if workspace.evidence_target().is_some() && !workspace.overlay_open() {
        const ATTACH: &str = "Attach this page";
        const CANCEL: &str = "Cancel";
        let ready = workspace.active_document().is_some();
        let cancel = StatusCommand::CancelEvidence;
        let with_shortcuts = theme::shortcuts(&[("a", ATTACH), ("Esc", CANCEL)]);

        if ready && with_shortcuts.width() > width_with_help {
            message.add_link(StatusCommand::AttachEvidence, ATTACH);
            message.add_link(cancel, CANCEL);
        } else {
            if ready {
                message.add_action(StatusCommand::AttachEvidence, "a", ATTACH);
            }
            // Escape returns to the inner Browse route before leaving the evidence chooser.
            if matches!(workspace.reader_origin, Some(ReaderOrigin::Browse(_))) {
                message.add_link(cancel, CANCEL);
            } else {
                message.add_action(cancel, "Esc", CANCEL);
            }
        }

        return message;
    }

    if workspace.browse.is_some() {
        if layout.browse_note_status.is_empty()
            && let Some(paper) = workspace.discovery.selected_paper()
        {
            if let Some(error) = workspace.dashboard.membership_error(&paper.id) {
                message.show_error(error.to_owned());
            } else if let Some(feedback) = workspace.dashboard.queue.add_notice(&paper.id) {
                let can_open = workspace.dashboard.queue.contains(&paper.id);
                message.show_queue_feedback(feedback, can_open, width_with_help);
            } else if let Some(status) = workspace.dashboard.browse_save_status(&paper.id) {
                message
                    .line
                    .push_span(Span::styled(status, theme::pane_title(false)));
            }
        }

        append_actions_control(workspace, width_with_help, &mut message);
        if workspace.browse_can_go_back() && message.fits_action("Esc", "Back", width_with_help) {
            message.add_action(StatusCommand::Key(KeyCode::Esc), "Esc", "Back");
        }
        append_project_feedback(workspace, width_with_help, &mut message);
        return message;
    }

    if workspace.inbox_screen() {
        if let Some(paper) = workspace.selected_inbox_paper() {
            if let Some(error) = workspace.dashboard.membership_error(&paper.id) {
                message.show_error(error.to_owned());
            } else if let Some(feedback) = workspace.dashboard.queue.add_notice(&paper.id) {
                let can_open = workspace.dashboard.queue.contains(&paper.id);
                message.show_queue_feedback(feedback, can_open, width_with_help);
            } else if let Some(status) = workspace.dashboard.browse_save_status(&paper.id) {
                message.line.push_span(Span::styled(status, theme::muted()));
            }
        }
        return message;
    }

    if workspace.reader.is_some() {
        message.add_action(StatusCommand::Key(KeyCode::Esc), "Esc", "Back");
    }
    if layout.paper.is_empty()
        && workspace.notes.visible
        && workspace.focus.get() == Focus::Assistant
        && let Some(reader) = &workspace.reader
        && let Some(status) = workspace.dashboard.save_status(&reader.paper.id)
    {
        message.separate();
        message
            .line
            .push_span(Span::styled(status, theme::pane_title(false)));
    }

    let saved_list_focused = workspace.destination == super::sidebar::Destination::Saved
        && workspace.reader.is_none()
        && workspace.focus.get() == Focus::Content
        && !workspace.overlay_open()
        && !workspace.dashboard.editing_filter();
    let show_open = saved_list_focused && workspace.dashboard.openable_paper().is_some();
    if show_open {
        message.add_action(StatusCommand::Key(KeyCode::Enter), "Enter", "Open");
    } else if saved_list_focused && workspace.dashboard.is_refreshing() {
        message.line.push_span("Refreshing…");
    }

    let retry_reader = workspace.focus.get() == Focus::Content
        && !workspace.overlay_open()
        && workspace
            .reader
            .as_ref()
            .is_some_and(|reader| reader.can_retry() || workspace.graphics.borrow().can_retry());
    let retry = workspace.can_retry_saved_library() || retry_reader;
    if retry {
        message.add_action(StatusCommand::Key(KeyCode::Char('r')), "r", "Retry");
    }

    if show_open && workspace.selected_library_paper().is_some() {
        let actions_with_remove = theme::shortcuts(&[("Del", "Remove"), ("Ctrl-x a", "Actions")]);
        if message.line.width() + 2 + actions_with_remove.width() <= width_with_help {
            message.add_action(StatusCommand::Key(KeyCode::Delete), "Del", "Remove");
        }
    }

    append_actions_control(workspace, width_with_help, &mut message);
    if !workspace.overlay_open()
        && !workspace.on_reading_queue()
        && let Some((paper, _)) = workspace.action_target()
    {
        if workspace.dashboard.queue.retry_opened(&paper.id).is_some() {
            message.show_error("Could not record successful open".into());
        }
        if layout.saved_queue_feedback.is_empty()
            && let Some(feedback) = workspace.dashboard.queue.add_notice(&paper.id)
        {
            let can_open = workspace.dashboard.queue.contains(&paper.id);
            message.show_queue_feedback(feedback, can_open, width_with_help);
        }
    }

    let in_library = workspace.focus.get() == Focus::Navigation
        || (workspace.focus.get() == Focus::Content && workspace.reader.is_none());
    let side_notice = note_error_in_side_pane(layout, workspace);
    let note_area = notes_content(layout.chat, side_notice);
    let notes_need_status = !workspace.notes.visible || note_area.height <= 1;
    let failed_note_membership = workspace
        .reader
        .as_ref()
        .is_some_and(|reader| workspace.dashboard.note_membership_failed(&reader.paper.id));
    let note_error_is_visible = workspace.notes.visible
        && note_area.height >= super::notes::MIN_FEEDBACK_ROWS
        && side_notice.is_some();
    let error = if failed_note_membership && !note_error_is_visible {
        Some(super::library::NOTE_MEMBERSHIP_ERROR.into())
    } else if notes_need_status && let Some(error) = workspace.notes.error() {
        Some(error)
    } else if in_library {
        workspace.dashboard.removal_error.clone().or_else(|| {
            workspace
                .dashboard
                .compact_load_warning(pane_content(layout.paper))
                .map(str::to_owned)
        })
    } else {
        None
    };

    if let Some(error) = error {
        message.show_error(error);
    } else if !retry && workspace.dashboard.pane_save_failed {
        message.show_error("Could not save pane sizes".into());
    } else if layout.saved_project_feedback.is_none() {
        append_project_feedback(workspace, width_with_help, &mut message);
    }

    message
}

fn append_project_feedback(workspace: &Workspace, width: usize, message: &mut StatusMessage) {
    let Some(feedback) = workspace.project_ui.feedback() else {
        return;
    };
    let remaining = width.saturating_sub(message.line.width() + 2);
    if remaining > 0 {
        message.separate();
        message.line.push_span(Span::styled(
            super::text::truncate(feedback, remaining),
            theme::muted(),
        ));
    }
}

fn append_actions_control(
    workspace: &Workspace,
    width_with_help: usize,
    message: &mut StatusMessage,
) {
    if !workspace.overlay_open()
        && let Some((paper, source)) = workspace.action_target()
        && !workspace.available_actions(paper, source).is_empty()
    {
        let actions = StatusCommand::Prefix('a');
        if message.fits_action("Ctrl-x a", "Actions", width_with_help) {
            message.add_action(actions, "Ctrl-x a", "Actions");
        } else if matches!(source, Source::Saved)
            && message.line.width() + 2 + "Actions".len() <= width_with_help
        {
            message.add_link(actions, "Actions");
        }
    }
}

pub(super) fn status_command(
    layout: &WorkspaceLayout,
    workspace: &Workspace,
    point: Position,
) -> Option<StatusCommand> {
    if layout.browse_note_retry.contains(point) {
        return Some(StatusCommand::RetryNoteMembership);
    }
    if layout.saved_queue_open.contains(point) {
        return Some(StatusCommand::OpenQueue);
    }

    StatusBar::new(layout, workspace).command_at(point)
}

fn browse_note_recovery_labels() -> [&'static str; 2] {
    let retry = Command::RetryLibraryMembership.label();
    let status = super::library::NOTE_MEMBERSHIP_ERROR
        .strip_suffix(retry)
        .expect("The note recovery message ends with the retry label");
    [status, retry]
}

fn draw_browse_note_recovery(frame: &mut Frame, layout: &WorkspaceLayout) {
    if layout.browse_note_status.is_empty() {
        return;
    }

    let [status, retry] = browse_note_recovery_labels();
    frame.render_widget(
        Paragraph::new(status)
            .style(theme::text().fg(theme::ERROR))
            .wrap(Wrap { trim: true }),
        layout.browse_note_status,
    );
    frame.render_widget(
        Paragraph::new(retry)
            .style(theme::text().fg(theme::BACKGROUND).bg(theme::ACCENT))
            .wrap(Wrap { trim: true }),
        layout.browse_note_retry,
    );
}

fn saved_queue_feedback(workspace: &Workspace) -> Option<(&str, bool)> {
    if workspace.overlay_open() {
        return None;
    }

    let (paper, Source::Saved) = workspace.action_target()? else {
        return None;
    };
    let queue = &workspace.dashboard.queue;
    Some((queue.add_notice(&paper.id)?, queue.contains(&paper.id)))
}

fn saved_project_feedback(workspace: &Workspace) -> Option<&str> {
    if workspace.overlay_open() {
        return None;
    }

    let (_, Source::Saved) = workspace.action_target()? else {
        return None;
    };
    workspace.project_ui.feedback()
}

fn draw_saved_queue_feedback(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    if layout.saved_queue_feedback.is_empty() {
        return;
    }

    let Some((feedback, _)) = saved_queue_feedback(workspace) else {
        return;
    };
    let y = layout.saved_queue_feedback.y;
    let area = Rect::new(layout.status.x, y, layout.status.width, layout.status.y - y);
    frame.render_widget(
        Block::default().style(theme::muted().bg(theme::ELEVATED)),
        area,
    );
    frame.render_widget(
        Paragraph::new(feedback).wrap(Wrap { trim: true }),
        layout.saved_queue_feedback,
    );
    frame.render_widget(
        Line::styled(Command::OpenQueue.label(), theme::pane_title(true)),
        layout.saved_queue_open,
    );
}

fn draw_status_bar(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    let area = layout.status;
    if area.is_empty() {
        return;
    }
    let status = StatusBar::new(layout, workspace);
    frame.render_widget(
        Block::default().style(theme::muted().bg(theme::ELEVATED)),
        area,
    );
    for (line, area) in [status.tree, status.message, status.controls]
        .into_iter()
        .zip(status.areas)
    {
        frame.render_widget(Paragraph::new(line).style(theme::muted()), area);
    }
}
