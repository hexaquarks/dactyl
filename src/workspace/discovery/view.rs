use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, List, ListItem, ListState, Padding, Paragraph, Wrap},
};

use crate::{paper::Paper, taxonomy::Kind};

use super::{Discovery, Input, Pane, Results};
use crate::workspace::view::{ACCENT, KEYCAP, MUTED, SELECTION, TEXT, draw_empty_state};

const BACKDROP: Color = Color::Rgb(12, 14, 19);
const SURFACE: Color = Color::Rgb(23, 26, 34);
const RULE: Color = Color::Rgb(56, 65, 83);
const MIN_BORDER_WIDTH: u16 = 24;
const MIN_BORDER_HEIGHT: u16 = 6;
const MIN_SPLIT_WIDTH: u16 = 72;
const MIN_SPLIT_HEIGHT: u16 = 6;
const CATEGORY_COLUMNS: std::ops::RangeInclusive<u16> = 26..=38;
const COLUMN_GUTTER: u16 = 5;
const TREE_INDENT: usize = 2;
const CURSOR_WIDTH: usize = 2;
const CATEGORY_NAME_ROWS: usize = 2;
const LIST_TITLE_ROWS: usize = 2;
const MIN_SPACED_LIST_ROWS: usize = 8;
const MIN_PREVIEW_BODY_ROWS: u16 = 9;
const MAX_PREVIEW_ROWS: u16 = 6;
const ABSTRACT_MEASURE: u16 = 76;
const ABSTRACT_TITLE_ROWS: u16 = 3;
const MIN_DRAFT_COLUMNS: u16 = 6;
const PROMPT_GAP: &str = "  ";

pub(in crate::workspace) fn draw(frame: &mut Frame, screen: Rect, discovery: &Discovery) {
    frame.render_widget(Block::new().style(Style::new().bg(BACKDROP)), screen);

    let dialog = dialog_rect(screen);
    let bordered = dialog.width >= MIN_BORDER_WIDTH && dialog.height >= MIN_BORDER_HEIGHT;
    let surface = Block::new().style(Style::new().fg(TEXT).bg(SURFACE));
    let surface = if bordered {
        let horizontal_padding = if dialog.width >= MIN_SPLIT_WIDTH {
            2
        } else {
            1
        };
        surface
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ACCENT))
            .title(Span::styled(" Discover ", Style::new().fg(ACCENT).bold()))
            .padding(Padding::horizontal(horizontal_padding))
    } else {
        surface
    };

    let inner = surface.inner(dialog);
    frame.render_widget(surface, dialog);

    let body = draw_footer(frame, inner, discovery);
    let body = if bordered {
        body
    } else {
        let [title, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(body);
        let title_text = format!("Discover / {}", discovery.visible_pane().label());
        frame.render_widget(
            Line::styled(title_text, Style::new().fg(ACCENT).bold()),
            title,
        );
        body
    };

    if let Some(scroll) = discovery.abstract_scroll.get()
        && let Some(paper) = discovery.selected_paper()
    {
        let scroll = draw_abstract(frame, body, paper, scroll);
        discovery.abstract_scroll.set(Some(scroll));
        return;
    }

    if body.width >= MIN_SPLIT_WIDTH && body.height >= MIN_SPLIT_HEIGHT {
        draw_split(frame, body, discovery);
    } else if bordered || body.height > 0 {
        match discovery.visible_pane() {
            Pane::Categories => draw_tree(frame, body, discovery, bordered),
            Pane::Papers => draw_results(frame, body, discovery, bordered),
        }
    }
}

fn dialog_rect(screen: Rect) -> Rect {
    let columns = match screen.width {
        0..=47 => 0,
        48..=75 => 2,
        _ => (screen.width / 16).clamp(4, 10),
    };
    let rows = match screen.height {
        0..=11 => 0,
        12..=29 => 1,
        _ => (screen.height / 14).min(3),
    };

    Rect::new(
        screen.x + columns,
        screen.y + rows,
        screen.width - columns * 2,
        screen.height - rows * 2,
    )
}

fn draw_split(frame: &mut Frame, area: Rect, discovery: &Discovery) {
    let category_width = (area.width / 3).clamp(*CATEGORY_COLUMNS.start(), *CATEGORY_COLUMNS.end());
    let [categories, gutter, papers] = Layout::horizontal([
        Constraint::Length(category_width),
        Constraint::Length(COLUMN_GUTTER),
        Constraint::Fill(1),
    ])
    .areas(area);

    let rule = Rect::new(gutter.x + gutter.width / 2, gutter.y, 1, gutter.height);
    frame.render_widget(
        Block::new()
            .borders(Borders::LEFT)
            .border_style(Style::new().fg(RULE)),
        rule,
    );
    draw_tree(frame, categories, discovery, true);
    draw_results(frame, papers, discovery, true);
}

fn draw_tree(frame: &mut Frame, area: Rect, discovery: &Discovery, show_heading: bool) {
    if area.is_empty() {
        return;
    }

    let tree = &discovery.tree;
    let editing = matches!(&discovery.input, Some(Input::Filter(_)));
    let filter = match &discovery.input {
        Some(Input::Filter(draft)) => draft,
        _ => &tree.filter,
    };
    let active = discovery.pane == Pane::Categories && discovery.input.is_none();
    let heading = show_heading.then(|| category_heading(discovery, area.width, active));
    let body = draw_heading(frame, area, heading, "Filter", filter, editing);

    let visible = tree.visible(filter);
    if visible.is_empty() {
        draw_empty_state(frame, body, "No matching categories");
        return;
    }

    let anchor = tree.cursor.or(discovery.subject);
    let cursor = anchor.and_then(|index| visible.iter().position(|&node| node == index));
    let items = visible.into_iter().map(|index| {
        tree_item(
            discovery,
            index,
            filter,
            body,
            active && tree.cursor == Some(index),
        )
    });
    let mut state = ListState::default().with_selected(cursor);
    frame.render_stateful_widget(List::new(items), body, &mut state);
}

fn tree_item(
    discovery: &Discovery,
    index: usize,
    filter: &str,
    area: Rect,
    active: bool,
) -> ListItem<'static> {
    let tree = &discovery.tree;
    let node = tree.node(index);
    let selected = discovery.subject == Some(index);
    let branch = match node.kind {
        Kind::Subject => "  ",
        _ if !filter.trim().is_empty() || tree.is_expanded(index) => "▾ ",
        _ => "▸ ",
    };
    let indent = " ".repeat(tree.depth(index) * TREE_INDENT);
    let marker = if active { "› " } else { "  " };
    let prefix = format!("{marker}{indent}{branch}");

    let style = if active {
        Style::new().fg(ACCENT).bg(SELECTION).bold()
    } else if selected {
        Style::new().fg(ACCENT)
    } else {
        Style::new().fg(TEXT)
    };

    let prefix_width = Span::raw(&prefix).width();
    let width = usize::from(area.width).saturating_sub(prefix_width);
    if width == 0 {
        return ListItem::new(Line::styled(prefix, style));
    }

    let rows = usize::from(area.height).min(CATEGORY_NAME_ROWS);
    let lines = wrapped_excerpt(node.name, width, rows)
        .into_iter()
        .enumerate()
        .map(|(row, name)| {
            let leader = if row == 0 {
                prefix.clone()
            } else {
                " ".repeat(prefix_width)
            };
            Line::styled(format!("{leader}{name}"), style)
        })
        .collect::<Vec<_>>();

    ListItem::new(lines)
}

fn draw_results(frame: &mut Frame, area: Rect, discovery: &Discovery, show_heading: bool) {
    if area.is_empty() {
        return;
    }

    let editing = matches!(&discovery.input, Some(Input::Search(_)));
    let query = match &discovery.input {
        Some(Input::Search(draft)) => draft,
        _ => &discovery.text,
    };
    let heading = show_heading.then(|| papers_heading(discovery, area.width));
    let prompt = if editing {
        search_prompt(discovery, area.width)
    } else {
        "Query".to_owned()
    };
    let body = draw_heading(frame, area, heading, &prompt, query, editing);
    let body = if !editing && body.height > 2 {
        draw_scope(frame, body, discovery)
    } else {
        body
    };

    match &discovery.results {
        Results::Idle => {
            draw_empty_state(frame, body, "Choose a category or press / to search arXiv.")
        }
        Results::Loading => draw_empty_state(frame, body, "Loading papers…"),
        Results::Loaded(papers) if papers.is_empty() => {
            draw_empty_state(frame, body, "No papers found")
        }
        Results::Loaded(papers) => draw_papers(frame, body, discovery, papers),
        Results::Failed(reason) => {
            draw_empty_state(frame, body, &format!("Could not load papers\n{reason}"));
        }
    }
}

fn section_title(pane: Pane) -> Line<'static> {
    Line::from(Span::styled(pane.label(), Style::new().fg(TEXT).bold()))
}

fn category_heading(discovery: &Discovery, width: u16, active: bool) -> Line<'static> {
    let mut heading = section_title(Pane::Categories);
    if active && let Some(index) = discovery.tree.cursor {
        let node = discovery.tree.node(index);
        if node.kind != Kind::Group {
            append_heading_detail(&mut heading, node.code, width);
        }
    }

    heading
}

fn papers_heading(discovery: &Discovery, width: u16) -> Line<'static> {
    let mut heading = section_title(Pane::Papers);
    let Results::Loaded(papers) = &discovery.results else {
        return heading;
    };
    if papers.is_empty() {
        return heading;
    }

    let position = discovery.result_cursor + 1;
    let count = format!("{position} of {}", papers.len());
    append_heading_detail(&mut heading, &count, width);

    heading
}

fn append_heading_detail(heading: &mut Line<'static>, detail: &str, width: u16) {
    let detail = Span::styled(format!("  {detail}"), Style::new().fg(MUTED));
    if heading.width() + detail.width() <= usize::from(width) {
        heading.spans.push(detail);
    }
}

fn draw_heading(
    frame: &mut Frame,
    area: Rect,
    title: Option<Line<'_>>,
    prompt: &str,
    value: &str,
    editing: bool,
) -> Rect {
    let heading_rows = u16::from(title.is_some());
    let input_rows = u16::from(editing || (!value.is_empty() && area.height >= 5));
    let [heading, input, body] = Layout::vertical([
        Constraint::Length(heading_rows),
        Constraint::Length(input_rows),
        Constraint::Fill(1),
    ])
    .areas(area);

    if let Some(title) = title {
        frame.render_widget(title, heading);
    }
    if !input.is_empty() {
        draw_input(frame, input, prompt, value, editing);
    }

    body
}

fn search_prompt(discovery: &Discovery, width: u16) -> String {
    let scope = discovery.subject_code().unwrap_or("All arXiv");
    let prompt = format!("Query [{scope}]");
    let label_width = Span::raw(&prompt).width() + PROMPT_GAP.len();

    if label_width <= usize::from(width.saturating_sub(MIN_DRAFT_COLUMNS)) {
        prompt
    } else {
        scope.to_owned()
    }
}

fn draw_input(frame: &mut Frame, area: Rect, prompt: &str, value: &str, editing: bool) {
    let prompt_width = usize::from(area.width.saturating_sub(MIN_DRAFT_COLUMNS));
    let label = truncate(&format!("{prompt}{PROMPT_GAP}"), prompt_width);
    let label = Span::styled(label, Style::new().fg(MUTED));
    let [label_area, draft] = Layout::horizontal([
        Constraint::Length(label.width() as u16),
        Constraint::Fill(1),
    ])
    .areas(area);
    frame.render_widget(label, label_area);

    let style = if editing {
        Style::new().fg(ACCENT)
    } else {
        Style::new().fg(MUTED)
    };
    let line = Line::styled(value, style);
    let length = u16::try_from(line.width()).unwrap_or(u16::MAX);
    let last_column = draft.width.saturating_sub(1);
    let offset = if editing {
        length.saturating_sub(last_column)
    } else {
        0
    };

    frame.render_widget(Paragraph::new(line).scroll((0, offset)), draft);
    if editing {
        frame.set_cursor_position(Position::new(draft.x + length.min(last_column), draft.y));
    }
}

fn draw_scope(frame: &mut Frame, area: Rect, discovery: &Discovery) -> Rect {
    let scope = discovery.subject.map_or_else(
        || "All arXiv".to_owned(),
        |index| {
            let node = discovery.tree.node(index);
            format!("{} ({})", node.name, node.code)
        },
    );
    let mode = if discovery.text.is_empty() {
        "Recent"
    } else {
        "Search"
    };
    let gap = u16::from(area.height >= 7);
    let [context, body] =
        Layout::vertical([Constraint::Length(1 + gap), Constraint::Fill(1)]).areas(area);

    let label = truncate(&format!("{mode} / {scope}"), usize::from(area.width));
    frame.render_widget(Line::styled(label, Style::new().fg(MUTED)), context);

    body
}

fn draw_papers(frame: &mut Frame, area: Rect, discovery: &Discovery, papers: &[Paper]) {
    if area.is_empty() {
        return;
    }

    let preview_height = if area.height >= MIN_PREVIEW_BODY_ROWS {
        (area.height / 4).clamp(3, MAX_PREVIEW_ROWS)
    } else {
        0
    };
    let [list, preview] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(preview_height)]).areas(area);

    let active = discovery.pane == Pane::Papers && discovery.input.is_none();
    let items = papers
        .iter()
        .enumerate()
        .map(|(index, paper)| paper_item(paper, list, active && index == discovery.result_cursor));
    let mut state = ListState::default().with_selected(Some(discovery.result_cursor));
    frame.render_stateful_widget(List::new(items), list, &mut state);

    if let Some(paper) = discovery.selected_paper().filter(|_| !preview.is_empty()) {
        draw_preview(frame, preview, paper);
    }
}

fn paper_item(paper: &Paper, area: Rect, active: bool) -> ListItem<'static> {
    let width = usize::from(area.width).saturating_sub(CURSOR_WIDTH);
    let available_rows = usize::from(area.height);
    let metadata_rows = usize::from(available_rows >= 2);
    // In short lists, keep room for two full records before adding blank rows.
    let gap = available_rows >= MIN_SPACED_LIST_ROWS;
    let title_rows = available_rows
        .saturating_sub(metadata_rows)
        .min(LIST_TITLE_ROWS);
    let title_style = if active {
        Style::new().fg(TEXT).bg(SELECTION).bold()
    } else {
        Style::new().fg(TEXT)
    };

    let mut lines: Vec<_> = wrapped_excerpt(&paper.title, width, title_rows)
        .into_iter()
        .enumerate()
        .map(|(index, title)| {
            let marker = if active && index == 0 { "› " } else { "  " };
            Line::from(vec![
                Span::styled(marker, Style::new().fg(ACCENT)),
                Span::raw(title),
            ])
            .style(title_style)
        })
        .collect();

    if metadata_rows > 0 {
        let date = paper.published_at.date().to_string();
        let separator = "  /  ";
        let author_width = width.saturating_sub(date.len() + separator.len());
        let authors = truncate(&author_label(paper), author_width);
        let details = if authors.is_empty() {
            date
        } else {
            format!("{authors}{separator}{date}")
        };

        let mut style = Style::new().fg(MUTED);
        if active {
            style = style.bg(SELECTION);
        }
        lines.push(Line::styled(format!("  {details}"), style));
    }

    if gap {
        lines.push(Line::default());
    }

    ListItem::new(lines)
}

fn draw_preview(frame: &mut Frame, area: Rect, paper: &Paper) {
    let [rule, heading, excerpt] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(area);
    draw_rule(frame, rule);

    let width = usize::from(excerpt.width);
    let capacity = usize::from(excerpt.height);
    let (label, text) = if paper.summary.is_empty() {
        ("Selected paper", &paper.title)
    } else {
        ("Abstract", &paper.summary)
    };
    frame.render_widget(Line::styled(label, Style::new().fg(TEXT).bold()), heading);

    let lines = wrapped_excerpt(text, width, capacity)
        .into_iter()
        .map(|line| Line::styled(line, Style::new().fg(MUTED)))
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), excerpt);
}

fn draw_abstract(frame: &mut Frame, mut area: Rect, paper: &Paper, scroll: u16) -> u16 {
    if area.is_empty() {
        return scroll;
    }

    area.width = area.width.min(ABSTRACT_MEASURE);
    let gap = u16::from(area.height >= 6);
    let title_rows = area.height.saturating_sub(2 + gap).min(ABSTRACT_TITLE_ROWS);
    let title = wrapped_excerpt(
        &paper.title,
        usize::from(area.width),
        usize::from(title_rows),
    );
    let [heading, title_area, _, body] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(title.len() as u16),
        Constraint::Length(gap),
        Constraint::Fill(1),
    ])
    .areas(area);

    frame.render_widget(
        Line::styled("Abstract", Style::new().fg(TEXT).bold()),
        heading,
    );
    frame.render_widget(Paragraph::new(title.join("\n")), title_area);

    let text = if paper.summary.is_empty() {
        "No abstract available."
    } else {
        &paper.summary
    };
    let abstract_text = Paragraph::new(text)
        .style(Style::new().fg(MUTED))
        .wrap(Wrap { trim: true });

    let last_line = abstract_text
        .line_count(body.width)
        .saturating_sub(usize::from(body.height));
    let scroll = scroll.min(u16::try_from(last_line).unwrap_or(u16::MAX));
    frame.render_widget(abstract_text.scroll((scroll, 0)), body);

    scroll
}

fn draw_rule(frame: &mut Frame, area: Rect) {
    frame.render_widget(
        Block::new()
            .borders(Borders::TOP)
            .border_style(Style::new().fg(RULE)),
        area,
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, discovery: &Discovery) -> Rect {
    let (primary, mut secondary) = bindings(discovery);
    let has_abstract_hint = secondary.first() == Some(&ABSTRACT_HINT);
    let width = usize::from(area.width);
    let plain = hint_line(&primary, false);

    let mut all = primary.clone();
    all.extend(secondary.iter().copied());
    let full = hint_line(&all, true);
    let fits_one_row = full.width() <= width;
    let mut extra = hint_line(&secondary, false);
    while extra.width() > width {
        secondary.pop();
        extra = hint_line(&secondary, false);
    }

    let extra_row = !fits_one_row && !secondary.is_empty() && area.height >= 10;
    let main = if fits_one_row {
        full
    } else if has_abstract_hint && !extra_row {
        short_paper_hints(width)
    } else {
        let styled = hint_line(&primary, true);
        if styled.width() <= width {
            styled
        } else {
            plain
        }
    };

    let footer_rows = 1 + u16::from(extra_row);
    let separator_rows = u16::from(area.height >= 12);
    let [body, rule, footer] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(separator_rows),
        Constraint::Length(footer_rows),
    ])
    .areas(area);

    draw_rule(frame, rule);
    let mut lines = vec![main];
    if extra_row {
        lines.push(extra);
    }
    frame.render_widget(Paragraph::new(lines), footer);

    body
}

type Binding = (&'static str, &'static str);

const ABSTRACT_HINT: Binding = ("a", "Abstract");
const OPEN_HINT: Binding = ("Enter", "Open");

fn short_paper_hints(width: usize) -> Line<'static> {
    let hints = [
        OPEN_HINT,
        ABSTRACT_HINT,
        ("Esc", "Close"),
        ("Tab", ""),
        ("/", ""),
    ];
    let line = hint_line(&hints, false);
    if line.width() <= width {
        return line;
    }

    let hints = [OPEN_HINT, ABSTRACT_HINT, ("Esc", ""), ("Tab", "")];
    hint_line(&hints, false)
}

fn bindings(discovery: &Discovery) -> (Vec<Binding>, Vec<Binding>) {
    if discovery.abstract_scroll.get().is_some() {
        return (vec![("Esc", "Papers"), ("↑↓", "Scroll")], vec![]);
    }

    if discovery.input.is_some() {
        return (
            vec![("Enter", "Apply"), ("Esc", "Cancel"), ("Ctrl+U", "Clear")],
            vec![],
        );
    }

    let pane = discovery.pane;
    let mut primary = Vec::new();
    if discovery.can_retry() {
        primary.push(("r", "Retry"));
    }

    primary.push(("Tab", pane.other().label()));
    let mut secondary = vec![("↑↓", "Move")];
    match pane {
        Pane::Categories => {
            primary.push(("Enter", "Choose"));
            primary.push(("f", "Filter"));
            secondary.push(("/", "Search"));
        }
        Pane::Papers => {
            if discovery.selected_paper().is_some() {
                primary.push(OPEN_HINT);
                secondary.insert(0, ABSTRACT_HINT);
            }
            primary.push(("/", "Search"));
            if discovery.subject.is_some() {
                secondary.push(("g", "All arXiv"));
            }
            if !discovery.text.is_empty() {
                secondary.push(("x", "Clear query"));
            }
        }
    }
    primary.push(("Esc", "Close"));

    (primary, secondary)
}

fn hint_line(bindings: &[Binding], keycaps: bool) -> Line<'static> {
    let mut spans = Vec::new();

    for (index, &(key, action)) in bindings.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }

        let key = if keycaps {
            Span::styled(format!(" {key} "), Style::new().fg(TEXT).bg(KEYCAP))
        } else {
            Span::styled(key, Style::new().fg(TEXT).bold())
        };
        spans.push(key);
        if !action.is_empty() {
            spans.push(Span::styled(format!(" {action}"), Style::new().fg(MUTED)));
        }
    }

    Line::from(spans)
}

fn author_label(paper: &Paper) -> String {
    match paper.authors.as_slice() {
        [] => "Unknown author".into(),
        [author] => author.clone(),
        [first, second] => format!("{first}, {second}"),
        [first, ..] => format!("{first} et al."),
    }
}

fn wrapped_excerpt(text: &str, width: usize, rows: usize) -> Vec<String> {
    if width == 0 || rows == 0 {
        return Vec::new();
    }

    let wrapped = textwrap::wrap(text, width);
    let mut lines: Vec<_> = wrapped.iter().take(rows).map(ToString::to_string).collect();
    if wrapped.len() > rows
        && let Some(last) = lines.last_mut()
    {
        *last = with_ellipsis(last, width);
    }

    lines
}

fn truncate(text: &str, width: usize) -> String {
    let span = Span::raw(text);
    if span.width() <= width {
        return text.to_owned();
    }

    with_ellipsis(text, width)
}

fn with_ellipsis(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }

    let mut remaining = width - 1;
    let mut shortened = String::new();
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        let columns = Span::raw(grapheme.symbol).width();
        if columns > remaining {
            break;
        }

        shortened.push_str(grapheme.symbol);
        remaining -= columns;
    }

    format!("{}…", shortened.trim_end())
}

#[cfg(test)]
mod tests {
    use super::{truncate, wrapped_excerpt};

    #[test]
    fn excerpts_use_the_last_available_column_for_the_ellipsis() {
        assert_eq!(wrapped_excerpt("abcdefghijk", 6, 1), ["abcde…"]);
        assert_eq!(truncate("銀河研究", 5), "銀河…");
    }
}
