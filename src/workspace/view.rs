use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Padding, Paragraph, Wrap},
};

use super::{Destination, Focus, Workspace, discovery, library, reader};

const NAVIGATION_WIDTH: u16 = 22;
const MAX_NAVIGATION_WIDTH: u16 = 36;
const MIN_CONTENT_WIDTH: u16 = 38;
const ASSISTANT_WIDTH: u16 = 26;
const PANE_GAP: u16 = 1;
const WIDE_LAYOUT_WIDTH: u16 =
    NAVIGATION_WIDTH + MIN_CONTENT_WIDTH + ASSISTANT_WIDTH + 2 * PANE_GAP;
const MIN_BORDERED_WIDTH: u16 = 16;
const MIN_BORDERED_HEIGHT: u16 = 4;
const NAVIGATION_ROWS: u16 = 2;
const STATUS_HEIGHT: u16 = 1;
const RETRY_HINT: (&str, &str) = ("r", "Retry");

const BACKGROUND: Color = Color::Rgb(17, 19, 24);
pub(super) const SELECTION: Color = Color::Rgb(31, 42, 61);
const DIVIDER: Color = Color::Rgb(77, 87, 108);
pub(super) const TEXT: Color = Color::Rgb(220, 225, 239);
pub(super) const MUTED: Color = Color::Rgb(165, 175, 196);
pub(super) const ACCENT: Color = Color::Rgb(146, 188, 255);
const KEYCAP: Color = Color::Rgb(39, 45, 58);

pub(super) fn draw(frame: &mut Frame, workspace: &Workspace) {
    let area = frame.area();
    if area.is_empty() {
        workspace.graphics.borrow_mut().clear();
        return;
    }

    frame.render_widget(Block::new().bg(BACKGROUND).fg(TEXT), area);

    let (body, status) = if area.height >= NAVIGATION_ROWS + STATUS_HEIGHT {
        let [body, status] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(STATUS_HEIGHT)]).areas(area);
        (body, status)
    } else {
        (area, Rect::default())
    };

    let wide = body.width >= WIDE_LAYOUT_WIDTH && body.height >= MIN_BORDERED_HEIGHT;
    if workspace.reader.is_none() || (!wide && workspace.focus != Focus::Content) {
        workspace.graphics.borrow_mut().clear();
    }

    if wide {
        draw_wide(frame, body, workspace);
    } else {
        draw_pane(frame, body, workspace, workspace.focus);
    }

    if !status.is_empty() {
        draw_status(frame, status, workspace);
    }
}

fn draw_wide(frame: &mut Frame, area: Rect, workspace: &Workspace) {
    let navigation_width = (area.width - MIN_CONTENT_WIDTH - ASSISTANT_WIDTH - 2 * PANE_GAP)
        .clamp(NAVIGATION_WIDTH, MAX_NAVIGATION_WIDTH);
    let [navigation, content, assistant] = Layout::horizontal([
        Constraint::Length(navigation_width),
        Constraint::Fill(1),
        Constraint::Length(ASSISTANT_WIDTH),
    ])
    .spacing(PANE_GAP)
    .areas(area);

    draw_pane(frame, navigation, workspace, Focus::Navigation);
    draw_pane(frame, content, workspace, Focus::Content);
    draw_pane(frame, assistant, workspace, Focus::Assistant);
}

fn draw_pane(frame: &mut Frame, area: Rect, workspace: &Workspace, pane: Focus) {
    let focused = pane == workspace.focus;
    let active_assistant = pane == Focus::Assistant && workspace.active_document().is_some();

    let title = match pane {
        Focus::Navigation => "Dactyl",
        Focus::Content if workspace.reader.is_some() => reader::TITLE,
        Focus::Content => match workspace.destination {
            Destination::Dashboard => library::TITLE,
            Destination::Discover => discovery::view::TITLE,
        },
        Focus::Assistant => "Assistant",
    };

    if area.width < MIN_BORDERED_WIDTH || area.height < MIN_BORDERED_HEIGHT {
        if active_assistant {
            draw_assistant(frame, area, workspace, focused);
            return;
        }

        if pane == Focus::Content {
            workspace.graphics.borrow_mut().clear();
        }

        if pane == Focus::Navigation
            && area.height >= NAVIGATION_ROWS
            && area.width >= MIN_BORDERED_WIDTH
        {
            draw_navigation(frame, area, workspace);
            return;
        }

        let label = if pane == Focus::Navigation {
            workspace.destination.label()
        } else {
            title
        };

        frame.render_widget(Paragraph::new(label).fg(ACCENT), area);
        return;
    }

    let title_color = if focused { ACCENT } else { TEXT };
    let border_color = if focused { ACCENT } else { DIVIDER };
    let border = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border_color))
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(title_color).bold(),
        ))
        .padding(Padding::horizontal(1));

    let inner = border.inner(area);
    if active_assistant && !workspace.assistant.feedback_fits(inner) {
        draw_assistant(frame, area, workspace, focused);
        return;
    }

    frame.render_widget(border, area);

    match pane {
        Focus::Navigation => draw_navigation(frame, inner, workspace),
        Focus::Content if let Some(reader) = &workspace.reader => {
            reader.draw(
                frame,
                inner,
                &workspace.dashboard,
                &mut workspace.graphics.borrow_mut(),
            );
        }
        Focus::Content => match workspace.destination {
            Destination::Dashboard => workspace.dashboard.draw(frame, inner),
            Destination::Discover => {
                discovery::view::draw_results(frame, inner, &workspace.discovery)
            }
        },
        Focus::Assistant => draw_assistant(frame, inner, workspace, focused),
    }
}

fn draw_assistant(frame: &mut Frame, area: Rect, workspace: &Workspace, focused: bool) {
    if let Some((_, _, position)) = workspace.active_document() {
        workspace
            .assistant
            .draw(frame, area, Some(position.page), focused, ACCENT, MUTED);
    } else if workspace.reader.is_some() {
        draw_empty_state(frame, area, "Paper text is unavailable.");
    } else {
        draw_empty_state(frame, area, "No paper open");
    }
}

fn draw_navigation(frame: &mut Frame, area: Rect, workspace: &Workspace) {
    let destinations = [Destination::Dashboard, Destination::Discover];
    let lines = destinations.map(|destination| {
        if destination == workspace.destination {
            Line::styled(
                format!(" ▸ {} ", destination.label()),
                Style::new().fg(ACCENT).bg(SELECTION).bold(),
            )
        } else {
            Line::styled(format!("   {}", destination.label()), Style::new().fg(TEXT))
        }
    });

    let [destinations, subjects] =
        Layout::vertical([Constraint::Length(NAVIGATION_ROWS), Constraint::Fill(1)]).areas(area);
    frame.render_widget(Paragraph::new(lines.to_vec()), destinations);

    if workspace.destination == Destination::Discover {
        discovery::view::draw_tree(frame, subjects, &workspace.discovery);
    }
}

pub(super) fn draw_empty_state(frame: &mut Frame, area: Rect, message: &str) {
    frame.render_widget(
        Paragraph::new(message).fg(MUTED).wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_status(frame: &mut Frame, area: Rect, workspace: &Workspace) {
    let mut hints = bindings(workspace);

    let compact = shortcut_line(&hints);
    let plain_hints = hints.iter().map(|(key, action)| format!("{key} {action}"));
    let plain = Line::from(plain_hints.collect::<Vec<_>>().join("  "));

    if let Some(tab) = hints.iter().position(|(key, _)| *key == "Tab") {
        hints.insert(tab + 1, ("Shift+Tab", "Back"));
    }
    let full = shortcut_line(&hints);

    let width = usize::from(area.width);
    let line = if full.width() <= width {
        full
    } else if compact.width() <= width {
        compact
    } else if plain.width() <= width {
        plain
    } else {
        let keys = hints.iter().map(|&(key, action)| {
            if (key, action) == RETRY_HINT {
                format!("{key} {action}")
            } else {
                key.to_owned()
            }
        });
        Line::from(keys.collect::<Vec<_>>().join("  "))
    };

    frame.render_widget(Paragraph::new(line), area);
}

fn bindings(workspace: &Workspace) -> Vec<(&'static str, &'static str)> {
    if workspace.discovery.is_editing() {
        return vec![("Enter", "Apply"), ("Esc", "Cancel"), ("Ctrl+U", "Clear")];
    }

    let discovering = workspace.destination == Destination::Discover && workspace.reader.is_none();
    let reader_can_retry = workspace.focus == Focus::Content
        && workspace
            .reader
            .as_ref()
            .is_some_and(|reader| reader.can_retry() || workspace.graphics.borrow().can_retry());

    let mut hints = Vec::new();
    if reader_can_retry || (discovering && workspace.discovery.can_retry()) {
        hints.push(RETRY_HINT);
    }

    hints.push(("Tab", "Focus"));
    match workspace.focus {
        Focus::Navigation if discovering => hints.extend([
            ("↑↓", "Navigate"),
            ("Enter", "Choose"),
            ("f", "Filter"),
            ("/", "Search"),
        ]),
        Focus::Navigation => hints.push(("↑↓", "Navigate")),
        Focus::Content if discovering => hints.extend([
            ("↑↓", "Select"),
            ("Enter", "Open"),
            ("/", "Search"),
            ("g", "All arXiv"),
            ("x", "Clear query"),
        ]),
        Focus::Content => append_content_shortcuts(&mut hints, workspace),
        Focus::Assistant => {}
    }

    let quit_key = if workspace.focus == Focus::Assistant && workspace.active_document().is_some() {
        "Ctrl+C"
    } else {
        "q"
    };
    hints.push((quit_key, "Quit"));

    hints
}

fn append_content_shortcuts(hints: &mut Vec<(&'static str, &'static str)>, workspace: &Workspace) {
    if let Some(reader) = &workspace.reader {
        hints.push(("Esc", "Return"));
        if reader.document().is_some() {
            hints.extend([
                ("←→", "Page"),
                ("↑↓", "Scroll"),
                ("s", "Save"),
                ("p", "PDF path"),
            ]);
            if workspace.graphics.borrow().can_toggle() {
                hints.push(("v", "PDF/Text"));
            }
        }
    } else if workspace.destination == Destination::Dashboard {
        if workspace.dashboard.can_retry() {
            hints.push(RETRY_HINT);
        } else if workspace.dashboard.has_papers() {
            hints.extend([("↑↓", "Select"), ("Enter", "Open")]);
        }
    }
}

fn shortcut_line(bindings: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();

    for (key, action) in bindings {
        spans.push(Span::styled(
            format!(" {key} "),
            Style::new().fg(TEXT).bg(KEYCAP),
        ));
        spans.push(Span::styled(format!(" {action}  "), Style::new().fg(MUTED)));
    }

    Line::from(spans)
}
