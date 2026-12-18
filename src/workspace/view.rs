mod footer;
mod overlays;

pub(super) use footer::{
    PaneFooter, StatusCommand, dialog_content, draw_footer_rule, shortcut_rows,
};

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::Line,
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::theme::{self, ACCENT, MUTED};

use super::{
    Focus, PaneSizes, Workspace,
    actions::Command,
    discovery,
    pane_navigation::{MIN_CHAT_HEIGHT, MIN_CHAT_WIDTH, MIN_PANE_WIDTH, clamp_split_size},
    paper_side,
    reader::ReaderPresentation,
};

const MULTIPANE_WIDTH: u16 = 100;
const MULTIPANE_HEIGHT: u16 = 20;
const SIDEBAR_WIDTH: u16 = 24;
const CHAT_PERCENT: u16 = 38;
const UPPER_PERCENT: u16 = 55;
const STATUS_HEIGHT: u16 = 1;
const MIN_BROWSE_FRAME_ROWS: u16 = 16;
const MIN_BROWSE_FRAME_COLUMNS: u16 = 18;

#[derive(Default)]
pub(super) struct WorkspaceLayout {
    pub(super) tree: Rect,
    pub(super) paper: Rect,
    pub(super) chat: Rect,
    browse_note_status: Rect,
    browse_note_retry: Rect,
    footer: PaneFooter,
    pdf_footer: PaneFooter,
    side_footer: PaneFooter,
    status: Rect,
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

        footer::place(self, &mut layout);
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

    fn footers(&self) -> [&PaneFooter; 3] {
        [&self.footer, &self.pdf_footer, &self.side_footer]
    }

    pub(super) fn content_pane(&self, area: Rect) -> Rect {
        self.footers()
            .into_iter()
            .find_map(|footer| footer.body_for(area))
            .unwrap_or(area)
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
    let mut layout = workspace.workspace_layout(area);
    workspace.reader_pane.set(layout.paper);

    frame.render_widget(Block::default().style(theme::text()), area);
    {
        let mut graphics = workspace.graphics.borrow_mut();
        graphics.begin_frame(area.as_size());
        graphics.set_occluded(
            workspace.browse.is_some() || workspace.overlay_open() || layout.paper.is_empty(),
        );
    }

    workspace
        .dashboard
        .begin_frame(workspace.settings.is_some());
    workspace.sidebar.draw(
        frame,
        layout.content_pane(layout.tree),
        &workspace.discovery.favorite_subjects(),
        super::sidebar::Presentation {
            counts: super::sidebar::Counts {
                saved: workspace.dashboard.saved_count(),
                inbox_unseen_editions: workspace.inbox.state.unseen_edition_count(),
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
        discovery::view::draw(frame, inner, workspace, framed, layout.footer.height());
        discovery::view::footer_controls(workspace, &mut layout.footer);
        draw_browse_note_recovery(frame, &layout);
    } else {
        draw_paper(frame, &layout, workspace);
        draw_right_pane(frame, &layout, workspace);
    }

    for footer in layout.footers() {
        footer.draw(frame);
    }

    if !workspace.overlay_open() {
        let hover = workspace.hover.borrow();
        for footer in layout.footers() {
            footer.hover_actions(frame, &hover);
        }
        hover.paint(frame, layout.browse_note_retry);
    }
    footer::draw_status_bar(frame, &layout, workspace);

    if workspace.focus.get() == Focus::Assistant
        && workspace.active_document().is_none()
        && !workspace.notes.visible
        && !workspace.overlay_open()
    {
        let chat = layout.content_pane(layout.chat);
        workspace
            .assistant
            .draw_command_suggestions(frame, pane_content(chat));
    }

    overlays::draw(frame, workspace, &layout);
}

pub(super) fn hover_dialog_actions(frame: &mut Frame, workspace: &Workspace) {
    let hover = workspace.hover.borrow();

    // Use the same precedence as mouse input, including dialogs with no clickable buttons.
    if let Some(dialog) = &workspace.confirmation {
        dialog.hover_actions(frame, &hover);
    } else if workspace.assistant.provider_dialog_open() {
        workspace.assistant.hover_provider_actions(frame, &hover);
    } else if workspace.questions.overlay_open() {
        workspace.questions.hover_overlay_actions(frame, &hover);
    } else if workspace.project_ui.has_dialog() {
        workspace.project_ui.hover_dialog_actions(frame, &hover);
    } else if let Some(capture) = &workspace.notebook.capture {
        capture.hover_actions(frame, &hover);
    } else if let Some(menu) = &workspace.actions {
        menu.hover_actions(frame, &hover);
    } else if workspace.shortcuts.is_none()
        && let Some(dialog) = &workspace.settings
    {
        dialog.hover_actions(frame, &hover);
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
    pane_with_shortcuts(pane_content(area))
}

pub(super) fn pane_with_shortcuts(inner: Rect) -> Rect {
    let top = theme::pane_inset(inner).vertical;
    below_header(footer::footer_content(inner), top)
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
        workspace.draw_question_screen(frame, layout.content_pane(area), focused);
        if !workspace.overlay_open() {
            workspace
                .questions
                .hover_actions(frame, &workspace.hover.borrow());
        }
        return;
    }

    draw_pane_border(frame, area, focused && !workspace.overlay_open());
    let inner = pane_content(layout.content_pane(area));
    let allow_hover = !workspace.overlay_open();
    let hover = workspace.hover.borrow();
    if workspace.notes_screen() {
        workspace.dashboard.hide();
        workspace.draw_notes(
            frame,
            paper_list_content(area, inner),
            focused && allow_hover,
        );
    } else if workspace.notebook_screen() {
        workspace.dashboard.hide();
        let notebook_focused = focused && allow_hover;
        workspace.notebook.draw(
            frame,
            pane_with_shortcuts(inner),
            notebook_focused,
            |id| {
                workspace
                    .notebook_paper(id)
                    .map(|paper| paper.title.clone())
            },
            |frame, area| workspace.draw_citation(frame, area),
        );
        if allow_hover {
            workspace.notebook.hover_actions(frame, &hover);
        }
    } else if let Some(reader) = &workspace.reader {
        workspace.dashboard.hide();
        let presentation = ReaderPresentation {
            focused: focused && !workspace.overlay_open(),
            stacked_above_chat: !layout.chat.is_empty() && area.bottom() == layout.chat.y,
        };
        reader.draw(
            frame,
            inner,
            presentation,
            &workspace.dashboard,
            &mut workspace.graphics.borrow_mut(),
            &workspace.pdf_loading,
        );
        if allow_hover {
            reader.hover_actions(frame, &hover);
        }
    } else if workspace.on_reading_queue() {
        workspace.dashboard.hide();
        workspace
            .dashboard
            .queue
            .draw(frame, pane_with_shortcuts(inner), workspace, focused);
    } else if workspace.inbox_screen() {
        workspace.dashboard.hide();
        let actions_available = workspace
            .action_target()
            .is_some_and(|(paper, source)| !workspace.available_actions(paper, source).is_empty());
        workspace.inbox.view.draw(
            frame,
            inbox_content(layout.content_pane(area)),
            &workspace.inbox.state,
            &workspace.inbox.status(),
            super::inbox::view::Controls {
                icon: workspace.sidebar.inbox_icon(),
                focused,
                actions_available,
                queued: workspace.queue_shortcut_target().is_some(),
                loading: &workspace.pdf_loading,
                preview: &workspace.discovery.preview,
                visible: allow_hover,
            },
        );
        if allow_hover {
            workspace.inbox.view.hover_actions(frame, &hover);
        }
    } else if workspace.project_screen() {
        workspace.dashboard.hide();
        workspace.draw_project_screen(frame, paper_list_content(area, inner));
        if allow_hover && workspace.destination == super::sidebar::Destination::ManageProjects {
            workspace.project_ui.hover_manager_action(frame, &hover);
        }
    } else {
        workspace.dashboard.draw(
            frame,
            paper_list_content(area, inner),
            super::library::browser::CardPresentation {
                show_progress: true,
                focused,
                workspace_visible: allow_hover,
                hover: &hover,
                loading: &workspace.pdf_loading,
            },
            layout.footer.saved_warning,
        );
        if allow_hover {
            workspace.dashboard.hover_actions(frame, &hover);
        }
    }
}

fn paper_list_content(pane: Rect, available: Rect) -> Rect {
    // A route's footer must not move the heading when controls wrap or status appears.
    below_header(available, theme::pane_inset(pane_content(pane)).vertical)
}

fn draw_right_pane(frame: &mut Frame, layout: &WorkspaceLayout, workspace: &Workspace) {
    let area = layout.content_pane(layout.chat);
    if area.is_empty() {
        return;
    }

    let focused = workspace.focus.get() == Focus::Assistant;
    let active = workspace.paper_side_mode();
    let inner = right_pane_inner(workspace, area);
    if inner != area {
        draw_pane_border(frame, layout.chat, focused && !workspace.overlay_open());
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
        workspace.notes.draw(
            frame,
            notes_content(area, notice),
            accepts_input,
            notice,
            workspace.editor_input_mode(),
            false,
        );
    } else {
        let prefix_handles_escape = workspace.prefix.armed && workspace.assistant.is_pending();
        workspace.assistant.draw(
            frame,
            inner,
            current_page,
            accepts_input && !prefix_handles_escape,
            ACCENT,
            MUTED,
        );
    }

    if let Some(page) = current_page {
        let heading = paper_side_heading(workspace, area);
        paper_side::draw_heading(frame, heading, active, page);
        if !workspace.overlay_open() {
            let hover = workspace.hover.borrow();
            if workspace.notes.visible {
                workspace.notes.hover_page_links(frame, &hover);
            } else {
                workspace.assistant.hover_citations(frame, &hover);
            }
            hover.paint_all(
                frame,
                paper_side::segments(heading).map(|(_, bounds)| bounds),
            );
        }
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

pub(super) fn status_command(
    layout: &mut WorkspaceLayout,
    workspace: &Workspace,
    point: Position,
) -> Option<StatusCommand> {
    if layout.browse_note_retry.contains(point) {
        return Some(StatusCommand::RetryNoteMembership);
    }

    if workspace.browse.is_some() {
        discovery::view::footer_controls(workspace, &mut layout.footer);
    }

    layout
        .footers()
        .into_iter()
        .find_map(|footer| footer.command_at(point))
        .or_else(|| footer::global_command(layout, workspace, point))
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
