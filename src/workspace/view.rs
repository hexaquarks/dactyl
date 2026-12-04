use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::{
    taxonomy::Taxonomy,
    theme::{self, ACCENT, MUTED},
};

use super::{
    Focus, PaneSizes, Workspace, discovery,
    keybindings::Prefix,
    library,
    pane_navigation::{MIN_CHAT_HEIGHT, MIN_CHAT_WIDTH, MIN_PANE_WIDTH, clamp_split_size},
    paper_side,
    text::wrapped_excerpt,
};

const MULTIPANE_WIDTH: u16 = 100;
const MULTIPANE_HEIGHT: u16 = 20;
const SIDEBAR_WIDTH: u16 = 24;
const CHAT_PERCENT: u16 = 38;
const UPPER_PERCENT: u16 = 55;
const STATUS_HEIGHT: u16 = 1;
// Keep room for two compact paper rows before adding the dashboard heading gutter.
const MIN_DASHBOARD_HEIGHT_WITH_GUTTER: u16 = 8;

#[derive(Default)]
pub(super) struct WorkspaceLayout {
    pub(super) tree: Rect,
    pub(super) paper: Rect,
    pub(super) chat: Rect,
    status: Rect,
}

impl Workspace {
    pub(super) fn workspace_layout(&self, area: Rect) -> WorkspaceLayout {
        let mut layout = WorkspaceLayout::with_sizes(area, self);
        if let Some(focus) = self.zoom {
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

        let paper_open = workspace.active_document().is_some();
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
        graphics.set_occluded(workspace.overlay_open() || layout.paper.is_empty());
    }

    workspace.dashboard.begin_frame();
    workspace.sidebar.draw(
        frame,
        layout.tree,
        &workspace.discovery.favorite_subjects(),
        workspace.dashboard.saved_count(),
        workspace.focus.get() == Focus::Navigation,
    );
    draw_paper(frame, &layout, workspace);
    draw_right_pane(frame, layout.chat, workspace);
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

    if workspace.discover_open {
        let thumbnail_visible = workspace.shortcuts.is_none() && workspace.confirmation.is_none();
        discovery::view::draw(
            frame,
            area,
            &workspace.discovery,
            thumbnail_visible,
            &workspace.pdf_loading,
        );
    }
    if let Some(help) = &workspace.shortcuts {
        help.draw(frame);
    }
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
    let inner = draw_pane_border(frame, area, focused);
    if let Some(reader) = &workspace.reader {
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
    } else {
        let content = draw_dashboard_title(frame, inner, &workspace.dashboard, focused);
        workspace.dashboard.draw(
            frame,
            content,
            focused,
            !workspace.overlay_open(),
            &workspace.pdf_loading,
        );
    }
}

fn draw_right_pane(frame: &mut Frame, area: Rect, workspace: &Workspace) {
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
        workspace
            .notes
            .draw(frame, notes_content(area), accepts_input);
    } else {
        workspace
            .assistant
            .draw(frame, inner, current_page, accepts_input, ACCENT, MUTED);
    }

    if let Some(page) = current_page {
        paper_side::draw_heading(frame, paper_side_heading(workspace, area), active, page);
    }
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

pub(super) fn notes_content(area: Rect) -> Rect {
    let inner = theme::paper_side_content(paper_side_inner(area));
    let header_rows = match inner.height {
        0 | 1 => 0,
        2 | 3 => 1,
        _ => 2,
    };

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

fn draw_dashboard_title(
    frame: &mut Frame,
    area: Rect,
    dashboard: &library::Dashboard,
    focused: bool,
) -> Rect {
    if area.height <= 1 {
        dashboard.draw_filter_controls(frame, Rect::default(), 0);
        return area;
    }

    let (heading, label) = if dashboard.selecting_subject() {
        (library::FILTER_TITLE, None)
    } else {
        (
            library::TITLE,
            dashboard
                .subject()
                .map(|code| Taxonomy::bundled().subject_label(code)),
        )
    };
    let title = label.as_ref().map_or_else(
        || heading.to_owned(),
        |label| format!("{heading}  /  {label}"),
    );
    let title_width = Line::raw(&title).width();
    let padded = if usize::from(area.width) >= title_width + 2 * usize::from(theme::PANEL_PADDING) {
        area.inner(Margin::new(theme::PANEL_PADDING, 0))
    } else {
        area
    };
    let width = usize::from(padded.width);
    let title_capacity = usize::from(area.height - 1);
    let wrap_for_controls =
        title_capacity > 1 && title_width + dashboard.clear_control_width() > width;
    let lines = if let Some(label) = label
        && (title_width > width || wrap_for_controls)
    {
        let mut lines = Vec::new();
        if title_capacity > 1 {
            lines.extend(wrapped_excerpt(library::TITLE, width, 1));
        }

        lines.extend(wrapped_excerpt(&label, width, title_capacity - lines.len()));
        lines
    } else {
        wrapped_excerpt(&title, width, 1)
    };
    let title_rows = lines.len() as u16;
    let first_line_width = lines.first().map_or(0, |line| Span::raw(line).width());
    let title_area = Rect {
        height: title_rows,
        ..padded
    };
    let lines = lines.into_iter().map(Line::raw).collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).style(theme::pane_title(focused)),
        title_area,
    );
    dashboard.draw_filter_controls(frame, title_area, first_line_width);

    let gap = u16::from(area.height - title_rows + 1 >= MIN_DASHBOARD_HEIGHT_WITH_GUTTER);
    below_header(area, title_rows + gap)
}

pub(super) fn draw_empty_state(frame: &mut Frame, area: Rect, message: &str) {
    frame.render_widget(
        Paragraph::new(message)
            .style(theme::muted())
            .wrap(Wrap { trim: true }),
        area,
    );
}

pub(super) enum StatusCommand {
    Prefix(char),
    Remove,
}

struct StatusBar {
    remove_width: u16,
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

        let focus_pdf = layout.paper.is_empty() && workspace.reader.is_some();
        let pdf = format!("{prefix} p");
        let full_help = theme::shortcuts(&[(&help, "Shortcuts")]);
        let short_help = theme::shortcuts(&[(&help, "Help")]);
        let (message, remove_width, has_error) = status_message(workspace, layout.chat);
        let error_needs_space = has_error && message.width() + short_help.width() > width;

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
            } else {
                (short_help.clone(), short_help.width())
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
            remove_width,
            controls,
            message,
            help_width: help_width as u16,
            focus_pdf,
        }
    }

    fn command_at(&self, point: Position) -> Option<StatusCommand> {
        let [tree, message, controls] = self.areas;
        if message.contains(point) && point.x - message.x < self.remove_width {
            return Some(StatusCommand::Remove);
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

fn status_message(workspace: &Workspace, right_pane: Rect) -> (Line<'static>, u16, bool) {
    let mut message = Line::default();
    if !workspace.overlay_open() && workspace.selected_library_paper().is_some() {
        message = theme::shortcuts(&[("Del", "Remove")]);
    }
    let remove_width = message.width() as u16;

    let in_library = workspace.focus.get() == Focus::Navigation
        || (workspace.focus.get() == Focus::Content && workspace.reader.is_none());
    let notes_need_status = !workspace.notes.visible || notes_content(right_pane).height <= 1;
    let error = if notes_need_status && let Some(error) = workspace.notes.error() {
        Some(error)
    } else if in_library {
        workspace.dashboard.removal_error.clone()
    } else {
        None
    };

    if let Some(error) = error {
        if remove_width > 0 {
            message.push_span("  ");
        }
        message.push_span(Span::styled(error, Style::default().fg(theme::ERROR)));
        return (message, remove_width, true);
    }

    let retry = match workspace.focus.get() {
        Focus::Navigation => workspace.dashboard.can_retry(),
        Focus::Content => match &workspace.reader {
            Some(reader) => reader.can_retry() || workspace.graphics.borrow().can_retry(),
            None => workspace.dashboard.can_retry(),
        },
        Focus::Assistant => false,
    };
    if retry {
        message
            .spans
            .extend(theme::shortcuts(&[("r", "Retry")]).spans);
    }
    if !retry && workspace.dashboard.pane_save_failed {
        if remove_width > 0 {
            message.push_span("  ");
        }
        message.push_span(Span::styled(
            "Could not save pane sizes",
            Style::default().fg(theme::ERROR),
        ));
        return (message, remove_width, true);
    }

    (message, remove_width, false)
}

pub(super) fn status_command(
    layout: &WorkspaceLayout,
    workspace: &Workspace,
    point: Position,
) -> Option<StatusCommand> {
    StatusBar::new(layout, workspace).command_at(point)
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
