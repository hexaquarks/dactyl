use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph},
};

use crate::{paper::Paper, taxonomy::Kind};

use super::{Discovery, Input, Results};
use crate::workspace::view::{ACCENT, MUTED, SELECTION, TEXT, draw_empty_state};

pub(in crate::workspace) const TITLE: &str = "Results";
const TREE_INDENT: usize = 2;
const FAILED_RESULT_ROWS: u16 = 2;

pub(in crate::workspace) fn draw_tree(frame: &mut Frame, area: Rect, discovery: &Discovery) {
    if area.is_empty() {
        return;
    }

    let tree = &discovery.tree;
    let editing = matches!(&discovery.input, Some(Input::Filter(_)));
    let filter = match &discovery.input {
        Some(Input::Filter(draft)) => draft,
        _ => &tree.filter,
    };

    let mut heading = vec![Line::styled("Subjects", Style::new().fg(MUTED).bold())];
    if editing || !filter.is_empty() {
        let label = input_label("Filter", filter, editing);
        let style = if editing {
            Style::new().fg(ACCENT)
        } else {
            Style::new().fg(MUTED)
        };
        heading.extend(wrap(&label, area.width.into(), style));
    }

    let body = draw_heading(frame, area, heading, 1);
    let visible = tree.visible(filter);
    if visible.is_empty() {
        draw_empty_state(frame, body, "No matching subjects");
        return;
    }

    let cursor = tree
        .cursor
        .and_then(|index| visible.iter().position(|&node| node == index));
    let items = visible
        .into_iter()
        .map(|index| tree_item(discovery, index, filter, body));
    let mut state = ListState::default().with_selected(cursor);

    frame.render_stateful_widget(list(items), body, &mut state);
}

fn tree_item(discovery: &Discovery, index: usize, filter: &str, area: Rect) -> ListItem<'static> {
    let tree = &discovery.tree;
    let node = tree.node(index);
    let marker = match node.kind {
        Kind::Subject if discovery.subject == Some(index) => "• ",
        Kind::Subject => "  ",
        _ if !filter.trim().is_empty() || tree.is_expanded(index) => "▾ ",
        _ => "▸ ",
    };

    let indent = " ".repeat(tree.depth(index) * TREE_INDENT);
    let prefix = format!("{indent}{marker}");
    let width = usize::from(area.width).saturating_sub(prefix.chars().count());
    let style = if discovery.subject == Some(index) {
        Style::new().fg(ACCENT)
    } else {
        Style::new().fg(TEXT)
    };
    let mut lines = wrap(node.name, width, style);

    for (row, line) in lines.iter_mut().enumerate() {
        let leader = if row == 0 {
            prefix.clone()
        } else {
            format!("{indent}  ")
        };
        line.spans.insert(0, leader.into());
    }

    if node.kind != Kind::Group {
        lines.push(Line::styled(
            format!("{indent}  {}", node.code),
            Style::new().fg(MUTED),
        ));
    }

    lines.truncate(usize::from(area.height));
    ListItem::new(lines)
}

pub(in crate::workspace) fn draw_results(frame: &mut Frame, area: Rect, discovery: &Discovery) {
    if area.is_empty() {
        return;
    }

    let editing_search = matches!(&discovery.input, Some(Input::Search(_)));
    let minimum_body_rows = if discovery.can_retry() && !editing_search {
        FAILED_RESULT_ROWS
    } else {
        1
    };

    let header = results_heading(discovery, area.width);
    let body = draw_heading(frame, area, header, minimum_body_rows);

    match &discovery.results {
        Results::Idle => draw_empty_state(
            frame,
            body,
            "No results yet. Choose a subject or press / to search.",
        ),
        Results::Loading => draw_empty_state(frame, body, "Loading papers…"),
        Results::Loaded(papers) if papers.is_empty() => {
            draw_empty_state(frame, body, "No papers found")
        }
        Results::Loaded(papers) => draw_papers(frame, body, papers, discovery.result_cursor),
        Results::Failed(reason) => {
            let message = format!("Could not load papers\n{reason}");
            draw_empty_state(frame, body, &message);
        }
    }
}

fn results_heading(discovery: &Discovery, width: u16) -> Vec<Line<'static>> {
    let scope = discovery.subject.map_or_else(
        || "All arXiv".to_owned(),
        |index| {
            let node = discovery.tree.node(index);
            format!("{} ({})", node.name, node.code)
        },
    );

    let editing = matches!(&discovery.input, Some(Input::Search(_)));
    let mode = if editing || !discovery.text.is_empty() {
        "Search"
    } else {
        "Recent"
    };
    let label = format!("{mode} / {scope}");
    let mut lines = wrap(&label, width.into(), Style::new().fg(ACCENT).bold());

    let input = match &discovery.input {
        Some(Input::Search(draft)) => Some(input_label("Query", draft, true)),
        _ if !discovery.text.is_empty() => Some(input_label("Query", &discovery.text, false)),
        _ => None,
    };
    if let Some(label) = input {
        let style = if editing {
            Style::new().fg(ACCENT)
        } else {
            Style::new().fg(MUTED)
        };
        lines.extend(wrap(&label, width.into(), style));
    }

    lines
}

fn draw_heading(
    frame: &mut Frame,
    area: Rect,
    mut lines: Vec<Line<'static>>,
    minimum_body_rows: u16,
) -> Rect {
    if area.height > 3 {
        lines.push(Line::default());
    }
    let height = lines
        .len()
        .min(usize::from(area.height.saturating_sub(minimum_body_rows)));
    let [heading, body] =
        Layout::vertical([Constraint::Length(height as u16), Constraint::Fill(1)]).areas(area);
    frame.render_widget(Paragraph::new(lines), heading);

    body
}

fn draw_papers(frame: &mut Frame, area: Rect, papers: &[Paper], cursor: usize) {
    let items = papers.iter().map(|paper| {
        let mut title = wrap(
            &paper.title,
            area.width.into(),
            Style::new().fg(TEXT).bold(),
        );
        title.truncate(usize::from(area.height.saturating_sub(1).max(1)));

        if area.height > 1 {
            let details = format!("{}  /  {}", paper.published_at.date(), author_label(paper));
            title.push(Line::styled(details, Style::new().fg(MUTED)));
        }

        ListItem::new(title)
    });
    let mut state = ListState::default().with_selected(Some(cursor));

    frame.render_stateful_widget(list(items), area, &mut state);
}

fn author_label(paper: &Paper) -> String {
    match paper.authors.as_slice() {
        [] => "Unknown author".into(),
        [author] => author.clone(),
        [first, second] => format!("{first}, {second}"),
        [first, ..] => format!("{first} et al."),
    }
}

fn input_label(label: &str, value: &str, editing: bool) -> String {
    let caret = if editing { "▏" } else { "" };
    format!("{label}  {value}{caret}")
}

fn list<'a>(items: impl IntoIterator<Item = ListItem<'a>>) -> List<'a> {
    List::new(items).highlight_style(Style::new().fg(ACCENT).bg(SELECTION))
}

fn wrap(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    textwrap::wrap(text, width.max(1))
        .into_iter()
        .map(|line| Line::styled(line.into_owned(), style))
        .collect()
}
