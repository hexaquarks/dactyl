use std::{borrow::Cow, collections::HashMap};

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect, Size},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};

use crate::{
    arxiv::RANKING_SAMPLE_SIZE,
    discovery::{Feed, MAX_RESULTS, Provider},
    math::render_prose,
    paper::Paper,
    scrollbar::{ListRows, ListScroll},
    theme,
    workspace::{
        Workspace,
        library::row::publication_line,
        pdf_loading::{PdfLoading, Surface},
        sidebar::{Destination, guide_style, tree_branch},
        terminal_icons::ghostty_icons_available,
        text::{trailing_excerpt, wrapped_excerpt},
        view::{PaneFooter, StatusCommand, below_header, draw_empty_state},
    },
};

use super::{
    Discovery, Input, Pane, Results,
    form::{FormLayout, SUBJECT_SCROLLBAR_COLUMNS, SearchControl, draw_rule},
    mouse::{ChoiceHit, HitAreas, Panel},
    preview::{ResultList, Status},
    tree::{CategoryList, SubjectTree},
};

const TREE_STEP: usize = 2;
const TREE_NAME_OFFSET: usize = 9;
const DISCLOSURE_COLUMNS: usize = 2; // Arrow and the space before the star.
const FAVORITE_ROW_INSET: usize = 1;
const STAR_TARGET_COLUMNS: u16 = 2;
const MIN_SUBJECT_CODE_COLUMNS: usize = 5;
const SUBJECT_CODE_GAP: usize = 2;
// Stacking a code above its name still counts toward the same row budget.
const MAX_TREE_ITEM_ROWS: usize = 3;
const MAX_FAVORITE_NAME_ROWS: usize = 2;
const MIN_SUBJECT_NAME_COLUMNS: usize = 10;
// Ghostty bundles the matching filled and outlined Material Design stars.
const GHOSTTY_FAVORITE_STAR: &str = "󰓎";
const GHOSTTY_UNSTARRED: &str = "󰓒";
const PORTABLE_FAVORITE_STAR: &str = "★";
const PORTABLE_UNSTARRED: &str = "☆";
const CATEGORY_TAB_LABELS: [(CategoryList, &str); 2] = [
    (CategoryList::All, "All"),
    (CategoryList::Favorites, "Favorites"),
];
const PAPER_CURSOR_WIDTH: usize = 2;
const PAPER_SELECTION_BAR: &str = "▌";
// Ghostty bundles these Font Awesome tag, text document and image symbols.
const SUBJECTS_ICON: &str = "";
const RESULTS_ICON: &str = "";
const PREVIEW_ICON: &str = "";
const MIN_CATEGORY_BODY_ROWS: u16 = 3;
const MIN_CATEGORY_ROWS_AFTER_GAP: u16 = 2;
// Keep a row available below the tab bar.
const MIN_CATEGORY_TAB_ROWS: u16 = 2;
const LIST_TITLE_ROWS: usize = 2;
const LIST_TITLE_ROWS_WITH_DETAILS: usize = 4;
const MIN_COMPACT_PAPER_LIST_ROWS: u16 = 2 * (LIST_TITLE_ROWS as u16 + 1);
const MIN_SPACED_LIST_ROWS: u16 = 8;
const MIN_PREVIEW_BODY_ROWS: u16 = 9;
const MIN_EXCERPT_ROWS: u16 = 3;
const MAX_EXCERPT_ROWS: u16 = 6;
const DETAILS_WIDTH: u16 = 28;
const DETAILS_GUTTER: u16 = 3;
const MIN_PAPER_LIST_WIDTH: u16 = 39;
pub(super) const MIN_DETAILS_COLUMNS: u16 = MIN_PAPER_LIST_WIDTH + DETAILS_GUTTER + DETAILS_WIDTH;
const MIN_DETAILS_ROWS: u16 = 16;
const ALIGNED_HEADING_ROWS: u16 = 1;
const ALIGNED_HEADING_GAP: u16 = 1;
const MIN_THUMBNAIL_ROWS: u16 = 6;
const MAX_THUMBNAIL_ROWS: u16 = 10;
const MAX_DETAILS_THUMBNAIL_ROWS: u16 = 15;
const MIN_DETAILS_ABSTRACT_ROWS: u16 = 2;
const DETAILS_EXCERPT_AND_GAP_ROWS: u16 = 7;
pub(super) const THUMBNAIL_SIDE_INSET: u16 = 2;
const THUMBNAIL_MARGIN: Margin = Margin::new(THUMBNAIL_SIDE_INSET, 0);
const COMPACT_THUMBNAIL_WIDTH: u16 = 16;
pub(super) const COMPACT_THUMBNAIL_BOUNDS: Size = Size::new(
    COMPACT_THUMBNAIL_WIDTH - 2 * THUMBNAIL_SIDE_INSET,
    MAX_THUMBNAIL_ROWS,
);
pub(super) const DETAILS_THUMBNAIL_BOUNDS: Size = Size::new(
    DETAILS_WIDTH - 2 * THUMBNAIL_SIDE_INSET,
    MAX_DETAILS_THUMBNAIL_ROWS,
);
const MIN_COMPACT_LIST_WIDTH: u16 = 28;
const COMPACT_GUTTER: u16 = 1;
pub(super) const MIN_INLINE_PREVIEW_COLUMNS: u16 =
    MIN_COMPACT_LIST_WIDTH + COMPACT_GUTTER + COMPACT_THUMBNAIL_WIDTH;
const MAX_DETAILS_TITLE_ROWS: usize = 3;
const ABSTRACT_MEASURE: u16 = 76;
const ABSTRACT_TITLE_ROWS: u16 = 3;
pub(super) const MIN_DRAFT_COLUMNS: u16 = 6;
const FILTER_PROMPT: &str = "Filter";
const PROMPT_GAP: &str = "  ";
const MAX_BROWSE_SCOPE_ROWS: u16 = 2;
const POPULAR_SOURCE: &str = "Hugging Face monthly picks by votes";
const MIN_SCOPE_NAME_COLUMNS: u16 = 12;
const SCOPE_COUNT_GAP: u16 = 2;
const FEED_CONTROL_GAP: u16 = 2;
const CONTROL_GAP_ROWS: u16 = 1;
const MIN_ROWS_WITH_FEED_CONTROLS: u16 = 4;
const ANNOUNCEMENTS_SOURCE: &str = "arXiv daily announcements";
pub(super) const MIN_FINDINGS_COLUMNS: u16 = 70;
const FINDINGS_LIST_WIDTH: u16 = 30;
const MIN_FINDINGS_LIST_ROWS: u16 = 3;
const MIN_COMPACT_FINDINGS_ROWS_WITH_FILTERS: u16 = 15;

pub(in crate::workspace) fn draw(
    frame: &mut Frame,
    area: Rect,
    workspace: &Workspace,
    framed: bool,
    footer_rows: u16,
) {
    let discovery = &workspace.discovery;
    let focused = workspace.discovery_has_focus();
    let workspace_visible = !workspace.overlay_open();
    let loading = &workspace.pdf_loading;

    let pane = discovery.visible_pane();
    let layout = FormLayout::new(area, framed, footer_rows);
    let subject_split = layout.subject_split(discovery.subject_width);
    let [categories, papers] = layout.content_areas(pane, subject_split);
    let split = !categories.is_empty() && !papers.is_empty();
    let browsing = discovery.input.is_none() && discovery.abstract_scroll.get().is_none();
    let needs_toggle =
        !split || (pane == Pane::Papers && matches!(discovery.results, Results::Idle));
    let toggle = (browsing && needs_toggle).then_some(pane.other());

    let mut hits = discovery.hits.borrow_mut();
    hits.reset(frame.area());

    // Allow a wrapped title, one metadata line and one blank line.
    let rows_per_paper = LIST_TITLE_ROWS + 2;
    hits.paper_capacity = usize::from(layout.body.height).div_ceil(rows_per_paper);

    let search = if discovery.abstract_scroll.get().is_some()
        || matches!(discovery.input, Some(Input::Search(_)))
    {
        SearchControl::Hidden
    } else if !papers.is_empty() && !discovery.text.is_empty() {
        SearchControl::Applied
    } else if browsing {
        SearchControl::Shortcut
    } else {
        SearchControl::Hidden
    };

    layout.draw_heading(
        frame,
        workspace.destination,
        focused,
        toggle,
        search,
        &mut hits,
    );

    if !hits.papers.field.is_empty() {
        if browsing {
            draw_clear_query(frame, &mut hits);
        }
        draw_input(frame, hits.papers.field, "Query", &discovery.text, false);
    }

    if let Some(scroll) = discovery.abstract_scroll.get()
        && let Some(paper) = discovery.selected_paper()
    {
        let scroll = draw_abstract(frame, layout.body, paper, scroll, &mut hits);
        discovery.abstract_scroll.set(Some(scroll));
        if workspace_visible {
            hits.hover_actions(frame, &workspace.hover.borrow());
        }
        return;
    }

    hits.subject_split = subject_split;
    if let Some(split) = subject_split {
        let handle = split.handle;
        let divider = Block::default()
            .borders(Borders::LEFT)
            .border_style(theme::muted());
        frame.render_widget(divider, handle);
    }

    let results_column = ResultsColumn {
        area: papers,
        split,
    };
    let results = draw_results(frame, results_column, workspace, focused, &mut hits);
    draw_tree(
        frame,
        categories,
        discovery,
        focused,
        &mut hits,
        results.column_rows,
    );
    if workspace_visible {
        hits.hover_actions(frame, &workspace.hover.borrow());
    }

    if workspace_visible
        && let Some(bounds) = results.thumbnail
        && let Results::Loaded { papers, .. } = &discovery.results
        && let Some(paper) = papers.get(discovery.result_cursor)
    {
        hits.preview_bounds = bounds;
        let mut preview = discovery.preview.borrow_mut();
        draw_preview_thumbnail(
            frame,
            bounds,
            paper,
            &mut preview,
            loading,
            Surface::Discover,
        );
        let row = discovery.result_cursor;
        preview.preload(
            ResultList::Browse(discovery.generation),
            row,
            papers[..row].iter().rev(),
            papers[row + 1..].iter(),
        );
    }
}

pub(in crate::workspace) fn draw_preview_thumbnail(
    frame: &mut Frame,
    bounds: Rect,
    paper: &Paper,
    preview: &mut super::preview::Preview,
    loading: &PdfLoading,
    surface: Surface,
) {
    let image = bounds.inner(THUMBNAIL_MARGIN);
    if image.is_empty() {
        return;
    }

    let label = match preview.draw(frame, image, paper) {
        Status::Ready => return,
        Status::Loading => {
            if !loading.draw(frame, image, surface, &paper.id, None) {
                return;
            }
            "Loading preview…"
        }
        Status::Unavailable if bounds.width <= COMPACT_THUMBNAIL_WIDTH => "No preview",
        Status::Unavailable => "PDF preview unavailable",
    };

    let status_row = Rect::new(bounds.x, bounds.bottom() - 1, bounds.width, 1);
    frame.render_widget(Line::styled(label, theme::muted()), status_row);
}

#[derive(Clone, Copy)]
struct BrowseColumnRows {
    heading: u16,
    list_top: u16,
}

#[derive(Default)]
struct DrawnResults {
    thumbnail: Option<Rect>,
    column_rows: Option<BrowseColumnRows>,
}

fn draw_tree(
    frame: &mut Frame,
    area: Rect,
    discovery: &Discovery,
    focused: bool,
    hits: &mut HitAreas,
    column_rows: Option<BrowseColumnRows>,
) {
    if area.is_empty() {
        return;
    }

    let tree = &discovery.tree;
    let editing = matches!(&discovery.input, Some(Input::Filter { .. }));
    let filter = match &discovery.input {
        Some(Input::Filter { draft, .. }) => draft,
        _ => &tree.filter,
    };
    let active = focused && discovery.pane == Pane::Categories && discovery.input.is_none();
    let error = tree.favorites_error();
    let (heading, mut body) = if let Some(rows) = column_rows.filter(|_| error.is_none()) {
        let mut tabs = area;
        draw_category_tabs(frame, &mut tabs, tree.list, hits);
        let heading = Rect::new(area.x, rows.heading, area.width, 1);
        (heading, below_header(area, rows.list_top - area.y))
    } else {
        let (heading, mut body) = split_heading(area, MIN_CATEGORY_BODY_ROWS);
        let before_tabs = body;
        draw_category_tabs(frame, &mut body, tree.list, hits);
        let reserved_rows = MIN_CATEGORY_ROWS_AFTER_GAP + u16::from(error.is_some());
        if body != before_tabs && body.height > reserved_rows {
            body = below_header(body, 1);
        }

        (heading, body)
    };

    let title = subjects_heading(heading.width);
    let offset = title.width() as u16 + FEED_CONTROL_GAP;
    let show_filter = editing || !filter.is_empty();
    let beside_title = heading.width >= offset + MIN_DRAFT_COLUMNS;
    if !show_filter || beside_title {
        frame.render_widget(title, heading);
    }

    if show_filter {
        let mut field = heading;
        if beside_title {
            field.x += offset;
            field.width -= offset;
        }
        hits.categories.field = field;
        draw_input(frame, field, FILTER_PROMPT, filter, editing && focused);
    }

    if let Some(error) = error {
        let [message, remaining] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(body);
        frame.render_widget(
            Line::styled(error, theme::dialog().fg(theme::ERROR)),
            message,
        );
        body = remaining;
    }

    let visible = tree.visible(filter);
    if visible.is_empty() {
        let message = match tree.list {
            CategoryList::All => "No matching categories",
            CategoryList::Favorites if tree.visible("").is_empty() => "No favorites yet",
            CategoryList::Favorites => "No matching favorites",
        };
        draw_empty_state(frame, body, message);
        return;
    }

    let filtering = !filter.trim().is_empty();
    let anchor = if editing && filtering {
        visible.first().copied()
    } else {
        tree.cursor.or(discovery.subject)
    };
    let cursor = anchor.and_then(|index| visible.iter().position(|&node| node == index));
    let siblings = sibling_columns(tree, &visible);
    let normalized = filter.to_lowercase();
    let words = normalized.split_whitespace().collect::<Vec<_>>();
    let guides = SubjectGuides::new(tree, &visible, words);

    let items = |area: Rect| {
        visible
            .iter()
            .map(|&index| {
                let selected = active && tree.cursor == Some(index);
                let disclosure = guides.disclosure(tree, index);
                let columns = siblings.get(&column_group(tree, index));
                let lines = tree_item(
                    discovery, index, disclosure, area, selected, columns, &guides,
                );
                Choice::new(index, lines, 0)
            })
            .collect()
    };

    draw_choices(
        frame,
        body,
        items,
        cursor,
        Pane::Categories,
        &mut hits.categories,
        active,
    );
    for hit in &hits.categories.choices {
        let ChoiceHit {
            area: row,
            index,
            first_line_visible,
        } = *hit;
        let column = star_column(tree, index) as u16;
        if first_line_visible
            && !filtering
            && tree.list == CategoryList::All
            && tree.has_children(index)
        {
            let arrow = row.x + column - DISCLOSURE_COLUMNS as u16;
            let disclosure = Rect::new(arrow, row.y, DISCLOSURE_COLUMNS as u16, 1);
            hits.branches.push((disclosure.intersection(row), index));
        }

        if first_line_visible && column + STAR_TARGET_COLUMNS <= row.width {
            let star = Rect::new(row.x + column, row.y, STAR_TARGET_COLUMNS, 1);
            hits.stars.push((star, index));
        }
    }
}

fn draw_category_tabs(
    frame: &mut Frame,
    body: &mut Rect,
    current: CategoryList,
    hits: &mut HitAreas,
) {
    let gap = 1;
    let [(_, all), (_, favorites)] = CATEGORY_TAB_LABELS;
    let all_width = Line::raw(all).width() as u16;
    let favorites_width = Line::raw(favorites).width() as u16;
    let label_width = all_width + favorites_width + gap;
    if body.height < MIN_CATEGORY_TAB_ROWS || body.width < label_width {
        return;
    }

    let tab_star =
        subject_star(true).patch_style(theme::attention(current == CategoryList::Favorites));
    let favorites_with_star = Line::from(vec![tab_star, Span::raw(" "), Span::raw(favorites)]);
    let marker_width = favorites_with_star.width() as u16 - favorites_width;
    let show_star = body.width >= label_width + marker_width;
    let marker_columns = if show_star { marker_width } else { 0 };
    let padding = u16::from(body.width >= label_width + marker_columns + 4);

    let [toolbar, remaining] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(*body);
    let [all_area, _, favorites_area, _] = Layout::horizontal([
        Constraint::Length(all_width + 2 * padding),
        Constraint::Length(gap),
        Constraint::Length(favorites_width + marker_columns + 2 * padding),
        Constraint::Fill(1),
    ])
    .areas(toolbar);

    for (slot, ((list, label), area)) in CATEGORY_TAB_LABELS
        .into_iter()
        .zip([all_area, favorites_area])
        .enumerate()
    {
        let style = theme::active_tab(list == current);

        let line = if list == CategoryList::Favorites && show_star {
            favorites_with_star.clone()
        } else {
            Line::raw(label)
        };

        frame.render_widget(Paragraph::new(line.centered()).style(style), area);
        hits.category_tabs[slot] = (area, list);
    }

    *body = remaining;
}

#[derive(Clone, Copy)]
struct SubjectColumns {
    shortest_code: usize,
    longest_code: usize,
    longest_word: usize,
}

impl SubjectColumns {
    fn longest_word_width(name: &str) -> usize {
        name.split_whitespace()
            .map(|word| Span::raw(word).width())
            .max()
            .unwrap_or_default()
    }

    fn measure(code_width: usize, name: &str) -> Self {
        Self {
            shortest_code: code_width,
            longest_code: code_width,
            longest_word: Self::longest_word_width(name),
        }
    }

    fn include(&mut self, other: Self) {
        self.shortest_code = self.shortest_code.min(other.shortest_code);
        self.longest_code = self.longest_code.max(other.longest_code);
        self.longest_word = self.longest_word.max(other.longest_word);
    }

    fn name_offset(self) -> usize {
        // Longer codes can borrow one gap cell before moving every name.
        let usual = self.shortest_code.max(MIN_SUBJECT_CODE_COLUMNS) + SUBJECT_CODE_GAP;
        usual.max(self.longest_code + 1)
    }
}

fn column_group(tree: &SubjectTree, index: usize) -> Option<usize> {
    match tree.list {
        CategoryList::All => Some(tree.depth(index)),
        CategoryList::Favorites => None,
    }
}

fn subject_label(tree: &SubjectTree, index: usize) -> (Cow<'static, str>, &'static str) {
    let node = tree.node(index);
    if node.folded() {
        let code = node.code.strip_prefix("topic:").unwrap_or(node.code);
        return (Cow::Borrowed(code), node.name);
    }

    let native = match tree.list {
        CategoryList::All => None,
        CategoryList::Favorites => tree.requested_route(index),
    };
    (
        Cow::Borrowed(node.scope_code(native)),
        node.scope_name(native),
    )
}

// Measure before scrolling clips the list. Favorites are one flat group, even
// when their saved routes come from different branches or providers.
fn sibling_columns(
    tree: &SubjectTree,
    visible: &[usize],
) -> HashMap<Option<usize>, SubjectColumns> {
    let mut groups = HashMap::<_, SubjectColumns>::new();
    let mut longest_field_word = 0;

    for &index in visible {
        let node = tree.node(index);
        if node.field() {
            if tree.list == CategoryList::Favorites {
                let width = SubjectColumns::longest_word_width(node.name);
                longest_field_word = longest_field_word.max(width);
            }
            continue;
        }

        let (code, name) = subject_label(tree, index);
        let columns = SubjectColumns::measure(Span::raw(code).width(), name);
        groups
            .entry(column_group(tree, index))
            .and_modify(|group| group.include(columns))
            .or_insert(columns);
    }

    // Fields influence wrapping only when sharing a column with coded favorites.
    if let Some(columns) = groups.get_mut(&None) {
        columns.longest_word = columns.longest_word.max(longest_field_word);
    }

    groups
}

fn star_column(tree: &SubjectTree, index: usize) -> usize {
    if tree.list == CategoryList::Favorites {
        return FAVORITE_ROW_INSET;
    }

    // A nested arrow replaces the final stroke of the guide.
    let depth = tree.depth(index);
    if depth == 0 {
        DISCLOSURE_COLUMNS
    } else {
        depth * TREE_STEP + 1
    }
}

fn subject_star(favorite: bool) -> Span<'static> {
    let glyph = match (ghostty_icons_available(), favorite) {
        (true, true) => GHOSTTY_FAVORITE_STAR,
        (true, false) => GHOSTTY_UNSTARRED,
        (false, true) => PORTABLE_FAVORITE_STAR,
        (false, false) => PORTABLE_UNSTARRED,
    };

    Span::styled(glyph, theme::attention(favorite).bold())
}

struct SubjectGuides<'a> {
    last_child: HashMap<usize, usize>,
    words: Vec<&'a str>,
}

impl<'a> SubjectGuides<'a> {
    fn new(tree: &SubjectTree, visible: &[usize], words: Vec<&'a str>) -> Self {
        let mut last_child = HashMap::new();
        if tree.list == CategoryList::All {
            // The last visible child can differ from the last catalog child after filtering.
            for &index in visible {
                if let Some(parent) = tree.node(index).parent {
                    last_child.insert(parent, index);
                }
            }
        }

        Self { last_child, words }
    }

    fn disclosure(&self, tree: &SubjectTree, index: usize) -> Option<&'static str> {
        if tree.list == CategoryList::Favorites || !tree.has_children(index) {
            return None;
        }

        if !self.words.is_empty() {
            return self.last_child.contains_key(&index).then_some("▾");
        }

        Some(if tree.is_expanded(index) {
            "▾"
        } else {
            "▸"
        })
    }

    fn prefix(&self, tree: &SubjectTree, index: usize, title: bool) -> String {
        let mut segments = Vec::new();
        let mut child = index;
        while let Some(parent) = tree.node(child).parent {
            let last = self.last_child.get(&parent) == Some(&child);
            let branch = tree_branch(title && child == index, last);
            segments.push(format!("{branch:<TREE_STEP$}"));
            child = parent;
        }

        segments.reverse();
        segments.concat()
    }
}

fn tree_item(
    discovery: &Discovery,
    index: usize,
    disclosure: Option<&'static str>,
    area: Rect,
    active: bool,
    siblings: Option<&SubjectColumns>,
    guides: &SubjectGuides<'_>,
) -> Vec<Line<'static>> {
    let tree = &discovery.tree;
    let node = tree.node(index);
    let current = discovery.subject == Some(index);
    let favorite = tree.is_favorite(index);
    let indent = star_column(tree, index);
    let style = if active {
        theme::title(true)
    } else if current {
        Style::new().fg(theme::REFERENCE_TEXT)
    } else {
        theme::title(false)
    };

    let in_tree = tree.list == CategoryList::All;
    let mut name_style = style;
    if in_tree && !guides.words.is_empty() && !tree.matches_filter(index, &guides.words) {
        name_style = name_style.fg(theme::MUTED);
    }
    if in_tree && node.field() {
        name_style = name_style.bold();
    }

    let line_start = |width: usize, title: bool| {
        let mut line = Line::default().style(style);
        if in_tree {
            let mut guide = guides.prefix(tree, index, title);
            let arrow = disclosure.filter(|_| title);
            if arrow.is_some() && guide.ends_with('─') {
                guide.pop();
            }

            line.push_span(Span::styled(guide, guide_style()));
            if let Some(arrow) = arrow {
                line.push_span(arrow);
            }
        }

        line.push_span(" ".repeat(width.saturating_sub(line.width())));
        line
    };

    let mut prefix = line_start(indent, true);

    // Keep the bell outside the two-cell star target.
    prefix.spans.push(subject_star(favorite));
    prefix.push_span(" ");
    if tree.is_followed(index) {
        prefix.push_span(Span::styled(
            Destination::Inbox.icon(),
            theme::text().fg(theme::GREEN),
        ));
    } else {
        prefix.push_span(" ");
    }

    prefix.push_span(" ");

    let (code, name) = subject_label(tree, index);
    let mut max_rows = usize::from(area.height).min(MAX_TREE_ITEM_ROWS);
    let mut lines = Vec::new();
    if let Some(columns) = siblings {
        let available = usize::from(area.width).saturating_sub(prefix.width());
        // All shares a code column by depth, but only long names need to stack.
        let (code_columns, longest_word) = if in_tree {
            (
                TREE_NAME_OFFSET.max(columns.longest_code + 1),
                SubjectColumns::longest_word_width(name),
            )
        } else {
            (columns.name_offset(), columns.longest_word)
        };
        let inline_width = available.saturating_sub(code_columns);
        let fits_inline = inline_width >= longest_word;

        // A field has no code, but its name still shares the Favorites column.
        let code = if node.field() {
            Span::default()
        } else {
            Span::styled(code, Style::new().fg(theme::ACCENT).bold())
        };
        let code_width = code.width();

        if inline_width >= MIN_SUBJECT_NAME_COLUMNS && (max_rows == 1 || fits_inline) {
            prefix.spans.push(code);
            prefix.push_span(" ".repeat(code_columns - code_width));
        } else if !node.field() && available >= code_width && max_rows > 1 {
            // Keep long codes intact and give the name the full remaining width.
            let name_indent = prefix.width();
            prefix.spans.push(code);
            lines.push(prefix);
            prefix = line_start(name_indent, false);
            max_rows -= 1;
        }
    }

    if tree.list == CategoryList::Favorites && !node.field() {
        max_rows = max_rows.min(MAX_FAVORITE_NAME_ROWS);
    }

    let name_column = prefix.width();
    let width = usize::from(area.width).saturating_sub(name_column);
    let mut wrapped_name = wrapped_excerpt(name, width, max_rows).into_iter();
    if let Some(first) = wrapped_name.next() {
        prefix.push_span(Span::styled(first, name_style));
    }
    lines.push(prefix);

    for name in wrapped_name {
        let mut continuation = line_start(name_column, false);
        continuation.push_span(Span::styled(name, name_style));
        lines.push(continuation);
    }

    lines
}

#[derive(Clone, Copy)]
struct ResultsColumn {
    area: Rect,
    split: bool,
}

fn draw_results(
    frame: &mut Frame,
    column: ResultsColumn,
    workspace: &Workspace,
    focused: bool,
    hits: &mut HitAreas,
) -> DrawnResults {
    if column.area.is_empty() {
        return DrawnResults::default();
    }

    let discovery = &workspace.discovery;
    let announcements = matches!(
        &discovery.results,
        Results::Loaded {
            announcements: true,
            ..
        }
    );
    let ResultsHeader {
        body,
        controls_fit,
        has_findings_room,
        top_toolbar,
        fallback_position,
    } = draw_results_header(frame, column, discovery, announcements, focused, hits);

    let show_scope = discovery.active_query.is_some() && body.height > 3 && has_findings_room;
    let show_announcement_scope = announcements && body.height > 1;
    let scope =
        (show_scope || show_announcement_scope).then(|| scope_line(discovery, announcements));

    // Use the same heading width as papers load and their position appears.
    let capacity = match &discovery.results {
        Results::Loaded { papers, .. } => papers.len().max(MAX_RESULTS),
        _ => MAX_RESULTS,
    };
    let count_width = paper_position(capacity, capacity).width() as u16;
    let position_columns = count_width + SCOPE_COUNT_GAP;
    // A disambiguating group name is more important than a position count.
    let name = scope_label(discovery);
    let name_rows = |width| scope_text_paragraph(Line::raw(name.clone())).line_count(width);
    let heading_width_at = |width: u16| {
        let available = width.saturating_sub(position_columns);
        if available >= MIN_SCOPE_NAME_COLUMNS
            && name_rows(available) <= usize::from(MAX_BROWSE_SCOPE_ROWS)
        {
            available
        } else {
            width
        }
    };
    let scope_rows_at = |width: u16| {
        scope.as_ref().map_or(0, |scope| {
            scope_text_paragraph(scope.clone())
                .line_count(heading_width_at(width))
                .min(usize::from(MAX_BROWSE_SCOPE_ROWS))
                .min(usize::from(body.height.saturating_sub(1))) as u16
        })
    };
    let detail_scope_width = body.width.saturating_sub(DETAILS_WIDTH + DETAILS_GUTTER);
    let can_show_details = discovery.findings.is_none() && body.width >= MIN_DETAILS_COLUMNS;
    let min_aligned_body_rows = MIN_DETAILS_ROWS + ALIGNED_HEADING_ROWS;
    let aligned_columns = column.split && can_show_details && body.height >= min_aligned_body_rows;
    let has_papers =
        matches!(&discovery.results, Results::Loaded { papers, .. } if !papers.is_empty());
    let details_scope_rows = scope_rows_at(detail_scope_width);
    // Keep attribution on one line when the preview would otherwise wrap it in a short pane.
    let min_details_rows =
        if top_toolbar && announcements && details_scope_rows > scope_rows_at(body.width) {
            MIN_DETAILS_ROWS + CONTROL_GAP_ROWS + ALIGNED_HEADING_GAP
        } else {
            MIN_DETAILS_ROWS
        };
    let details_fit = has_papers
        && can_show_details
        && body.height.saturating_sub(details_scope_rows) >= min_details_rows;
    let scope_width = if details_fit {
        detail_scope_width
    } else {
        body.width
    };
    let scope_rows = scope_rows_at(scope_width);

    if let Some(Input::Search(draft)) = &discovery.input {
        let field = hits.papers.field;
        let full_scope =
            scope_rows > 0 && name_rows(heading_width_at(scope_width)) <= usize::from(scope_rows);
        let prompt = search_prompt(discovery, full_scope, field.width);
        draw_input(frame, field, &prompt, draft, focused);
    }

    let aligned_heading_rows = if aligned_columns {
        ALIGNED_HEADING_ROWS
    } else {
        0
    };

    // Reserve scope and results space before adding a gap below the controls.
    let content = below_header(body, scope_rows.max(aligned_heading_rows));
    let has_scope_heading = scope_rows > 0;
    let preview = if details_fit {
        PaperPreviewLayout::Details { heading_row: None }
    } else {
        // Leave space on both sides of the scope before growing the compact excerpt.
        let mut scope_spacing = if top_toolbar && has_scope_heading {
            CONTROL_GAP_ROWS + ALIGNED_HEADING_GAP
        } else {
            0
        };
        if content.width >= MIN_INLINE_PREVIEW_COLUMNS
            && content.height >= MAX_THUMBNAIL_ROWS + CONTROL_GAP_ROWS
        {
            scope_spacing = scope_spacing.min(content.height - MAX_THUMBNAIL_ROWS);
        }

        PaperPreviewLayout::inline(below_header(content, scope_spacing))
    };
    let reserved_rows = match &discovery.results {
        Results::Loaded { papers, .. } if !papers.is_empty() && discovery.findings.is_some() => {
            // Keep the Findings heading and its first line below a compact list.
            MIN_FINDINGS_LIST_ROWS + 2
        }
        Results::Loaded { papers, .. } if !papers.is_empty() => preview.reserved_rows(),
        Results::Loading if has_scope_heading => preview.reserved_rows(),
        Results::Failed(_) => 2,
        _ => 1,
    };
    // In aligned columns, the Subjects tabs need the toolbar row and its spacer.
    let room_below_controls = aligned_columns || content.height > reserved_rows;
    let controls_gap = if controls_fit && room_below_controls {
        CONTROL_GAP_ROWS
    } else {
        0
    };
    // The details pane starts at the scope heading, so this gap only costs the lists a row.
    let scope_gap = if aligned_columns {
        ALIGNED_HEADING_GAP
    } else {
        u16::from(
            has_scope_heading && (details_fit || content.height > reserved_rows + controls_gap),
        )
    };
    let scope_top = body.y + controls_gap;
    let mut position_area = fallback_position;
    if let Some(scope) = scope {
        let heading_width = heading_width_at(scope_width);
        let mut scope_area = Rect {
            width: heading_width,
            height: scope_rows,
            y: scope_top,
            ..body
        };
        let scope = if has_scope_heading {
            with_heading_icon(
                scope,
                RESULTS_ICON,
                heading_width,
                ghostty_icons_available(),
            )
        } else {
            scope
        };
        let mut paragraph = scope_text_paragraph(scope);
        if discovery.feed == Feed::Popular
            && discovery.results_provider() == Provider::Arxiv
            && !announcements
            && scope_rows == 2
        {
            // The position only occupies the first row. Give the source and limit the full second row.
            let subject = Span::styled(name, theme::title(true));
            let attribution = popular_attribution(scope_width);

            if subject.width() <= usize::from(heading_width)
                && attribution.width() <= usize::from(scope_width)
            {
                scope_area.width = scope_width;
                paragraph = Paragraph::new(vec![Line::from(subject), Line::from(attribution)]);
            } else {
                let compact = Line::from(vec![subject, Span::raw(" / "), attribution]);
                paragraph = scope_text_paragraph(compact);
            }
        }

        frame.render_widget(paragraph, scope_area);

        if has_scope_heading && heading_width < scope_width {
            position_area = Rect::new(
                scope_area.x + heading_width,
                scope_top,
                scope_width - heading_width,
                1,
            );
        }
    }

    if !position_area.is_empty()
        && let Results::Loaded { papers, .. } = &discovery.results
        && !papers.is_empty()
    {
        let mut count = paper_position(discovery.result_cursor + 1, papers.len());
        if discovery.paging.verified && matches!(discovery.pending, Some(super::Fetch::Next)) {
            count.push_span(Span::styled("…", theme::muted()));
        }
        if count.width() <= usize::from(position_area.width) {
            frame.render_widget(count.right_aligned(), position_area);
        }
    }

    let heading_row = (details_fit && has_scope_heading).then_some(scope_top);
    let preview = if details_fit {
        PaperPreviewLayout::Details { heading_row }
    } else {
        preview
    };
    // The subject list keeps its own first row when the scope wraps or the preview is absent.
    let column_rows = aligned_columns.then_some(BrowseColumnRows {
        heading: scope_top,
        list_top: scope_top + ALIGNED_HEADING_ROWS + ALIGNED_HEADING_GAP,
    });
    let body = below_header(content, controls_gap + scope_gap);
    if has_papers {
        let focused = focused && discovery.pane == Pane::Papers && discovery.input.is_none();
        let needs_list_gap = has_scope_heading && scope_gap == 0;
        let thumbnail = draw_papers(
            frame,
            body,
            workspace,
            hits,
            preview,
            focused,
            needs_list_gap,
        );
        if details_fit {
            hits.preview_column = thumbnail.map(|area| area.x);
        }

        return DrawnResults {
            thumbnail,
            column_rows,
        };
    }

    match &discovery.results {
        Results::Idle => {
            if !matches!(discovery.input, Some(Input::Search(_))) {
                draw_empty_state(frame, body, "Choose a subject or search papers");
            }
        }
        Results::Loading => draw_loading_papers(frame, body, &workspace.pdf_loading, false),
        Results::Loaded { announcements, .. } => {
            let message = if *announcements {
                "No papers announced"
            } else {
                "No papers found"
            };
            draw_empty_state(frame, body, message);
        }
        Results::ScoresUnavailable => {
            draw_empty_state(frame, body, "No Hugging Face scores for this period")
        }
        Results::NoRankedMatches => {
            draw_empty_state(frame, body, "Matching papers have no ranking here")
        }
        Results::Failed(reason) => {
            let message = vec![
                Line::styled("Could not load papers", Style::new().fg(theme::ERROR)),
                Line::styled(reason.as_str(), theme::muted()),
            ];
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), body);
        }
    }

    DrawnResults {
        thumbnail: None,
        column_rows,
    }
}

struct ResultsHeader {
    body: Rect,
    controls_fit: bool,
    has_findings_room: bool,
    top_toolbar: bool,
    fallback_position: Rect,
}

fn draw_results_header(
    frame: &mut Frame,
    column: ResultsColumn,
    discovery: &Discovery,
    announcements: bool,
    focused: bool,
    hits: &mut HitAreas,
) -> ResultsHeader {
    let area = column.area;
    let editing = matches!(&discovery.input, Some(Input::Search(_)));
    let heading = if announcements && area.height == 2 {
        Line::styled(ANNOUNCEMENTS_SOURCE, theme::muted())
    } else {
        section_title(Pane::Papers)
    };

    let sort_key_available = focused && discovery.subject_for_star().is_none();
    let [feed, date] = feed_controls(discovery, sort_key_available);
    let controls_width = feed.width() + usize::from(FEED_CONTROL_GAP) + date.width();
    let hidden_sort_key = if sort_key_available {
        0
    } else {
        theme::keycap("s").width()
    };
    let top_toolbar = discovery.findings.is_none()
        && area.height > MIN_ROWS_WITH_FEED_CONTROLS
        && controls_width + hidden_sort_key <= usize::from(area.width);

    let (heading_area, body) = if top_toolbar {
        (Rect::default(), area)
    } else {
        split_heading(area, MIN_ROWS_WITH_FEED_CONTROLS)
    };

    let has_findings_room = discovery.findings.is_none()
        || body.width >= MIN_FINDINGS_COLUMNS
        || body.height >= MIN_COMPACT_FINDINGS_ROWS_WITH_FILTERS;
    let controls_fit = body.height >= MIN_ROWS_WITH_FEED_CONTROLS
        && has_findings_room
        && controls_width <= usize::from(body.width);
    let (toolbar, body) = if controls_fit {
        (
            Rect::new(body.x, body.y, body.width, 1),
            below_header(body, 1),
        )
    } else {
        (heading_area, body)
    };

    let mut fallback_position = Rect::default();
    if !heading_area.is_empty() && (!editing || controls_fit) {
        let offset = (heading.width() as u16 + SCOPE_COUNT_GAP).min(heading_area.width);
        fallback_position = Rect::new(
            heading_area.x + offset,
            heading_area.y,
            heading_area.width - offset,
            1,
        );
        frame.render_widget(heading, heading_area);
    }

    if editing {
        hits.papers.field = toolbar;
    } else if controls_fit {
        draw_feed_controls(frame, toolbar, feed, date, &mut hits.papers);
    }

    ResultsHeader {
        body,
        controls_fit,
        has_findings_room,
        top_toolbar,
        fallback_position,
    }
}

fn draw_loading_papers(frame: &mut Frame, area: Rect, loading: &PdfLoading, centered: bool) {
    if area.is_empty() {
        return;
    }

    let glyph = loading.text_glyph(Surface::Discover, area);
    let line = Line::from(vec![
        Span::styled(glyph, Style::new().fg(theme::ACCENT)),
        Span::styled(" Loading papers…", theme::muted()),
    ]);
    let label = Paragraph::new(line).wrap(Wrap { trim: true });
    frame.render_widget(if centered { label.centered() } else { label }, area);
}

fn draw_clear_query(frame: &mut Frame, hits: &mut HitAreas) {
    let field = &mut hits.papers.field;
    let clear = theme::shortcuts(&[("x", "Clear")]);
    let width = clear.width() as u16;
    let required = width + MIN_DRAFT_COLUMNS + "Query ".len() as u16;

    if field.width >= required {
        hits.clear_query = Rect::new(field.right() - width, field.y, width, 1);
        field.width -= width;
        frame.render_widget(clear, hits.clear_query);
    }
}

fn section_title(pane: Pane) -> Line<'static> {
    Line::from(Span::styled(
        pane.label(),
        theme::text().add_modifier(Modifier::BOLD),
    ))
}

fn subjects_heading(width: u16) -> Line<'static> {
    with_heading_icon(
        section_title(Pane::Categories),
        SUBJECTS_ICON,
        width,
        ghostty_icons_available(),
    )
}

fn with_heading_icon(
    mut heading: Line<'static>,
    glyph: &'static str,
    width: u16,
    icons_available: bool,
) -> Line<'static> {
    if !icons_available {
        return heading;
    }

    let icon = Span::styled(format!("{glyph} "), Style::new().fg(theme::TEXT));
    // Keep the full heading on its current row, including any feed attribution.
    if heading.width() + icon.width() <= usize::from(width) {
        heading.spans.insert(0, icon);
    }

    heading
}

fn paper_position(position: usize, total: usize) -> Line<'static> {
    Line::styled(format!("({position}/{total})"), theme::muted())
}

fn split_heading(area: Rect, min_body_rows: u16) -> (Rect, Rect) {
    let gap = u16::from(area.height > 1 + min_body_rows);
    let [heading, _, body] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(gap),
        Constraint::Fill(1),
    ])
    .areas(area);

    (heading, body)
}

fn search_prompt(discovery: &Discovery, full_scope: bool, width: u16) -> Cow<'static, str> {
    if full_scope {
        return Cow::Borrowed("Search");
    }

    let scope = scope_label(discovery);
    let prompt = format!("Search [{scope}]");
    let available = usize::from(width.saturating_sub(MIN_DRAFT_COLUMNS));
    if Line::raw(&prompt).width() + PROMPT_GAP.len() <= available {
        return Cow::Owned(prompt);
    }

    discovery.subject_code().map_or(scope, Cow::Borrowed)
}

fn draw_input(frame: &mut Frame, area: Rect, prompt: &str, value: &str, editing: bool) {
    if area.is_empty() {
        return;
    }

    // Keep the scope visible in tiny editors, even if only the caret fits after it.
    let reserved = if editing { 1 } else { MIN_DRAFT_COLUMNS };
    let prompt_width = usize::from(area.width.saturating_sub(reserved));
    let label_width = Span::raw(prompt).width();
    let label = if label_width + PROMPT_GAP.len() <= prompt_width {
        format!("{prompt}{PROMPT_GAP}")
    } else if label_width < prompt_width {
        format!("{prompt} ")
    } else {
        String::new()
    };

    let label = Span::styled(label, theme::pane_title(editing));
    let [label_area, draft] = Layout::horizontal([
        Constraint::Length(label.width() as u16),
        Constraint::Fill(1),
    ])
    .areas(area);

    let style = if editing {
        theme::text()
    } else {
        theme::muted()
    };
    frame.render_widget(label, label_area);

    let line = Line::styled(value, style);
    let length = u16::try_from(line.width()).unwrap_or(u16::MAX);
    let last_column = draft.width.saturating_sub(1);
    if !editing && prompt == FILTER_PROMPT && length > draft.width {
        // Native codes often differ only at the end, as in physics.acc-ph and physics.bio-ph.
        let suffix = trailing_excerpt(value, usize::from(last_column));
        frame.render_widget(Line::styled(format!("…{suffix}"), style), draft);
        return;
    }

    let offset = if editing {
        length.saturating_sub(last_column)
    } else {
        0
    };

    frame.render_widget(Paragraph::new(line).scroll((0, offset)), draft);
    if editing && !draft.is_empty() {
        let caret = Rect::new(draft.x + length.min(last_column), draft.y, 1, 1);
        frame.render_widget(Span::styled("▏", theme::pane_title(true)), caret);
    }
}

fn feed_controls(discovery: &Discovery, sort_key_available: bool) -> [Line<'static>; 2] {
    let feed_label = match discovery.feed {
        Feed::Recent if !discovery.text.is_empty() => "Relevance",
        Feed::Recent => "Recent",
        Feed::Popular => "Popular",
        Feed::Hot => "Hot",
    };
    let feed_key = sort_key_available.then_some("s");
    let feed = feed_control(feed_key, feed_label, discovery.feed != Feed::Recent);
    let window = discovery.publication_window;
    let date = feed_control(Some("d"), &window.label(), window != Default::default());

    [feed, date]
}

fn draw_feed_controls(
    frame: &mut Frame,
    toolbar: Rect,
    feed: Line<'_>,
    date: Line<'_>,
    panel: &mut Panel,
) {
    panel.feed = Rect::new(toolbar.x, toolbar.y, feed.width() as u16, 1);
    panel.date = Rect::new(
        panel.feed.right() + FEED_CONTROL_GAP,
        toolbar.y,
        date.width() as u16,
        1,
    );
    frame.render_widget(feed, panel.feed);
    frame.render_widget(date, panel.date);
}

fn feed_control(key: Option<&str>, label: &str, active: bool) -> Line<'static> {
    let style = theme::active_tab(active);
    match key {
        Some(key) => theme::keycap_action(key, label, style),
        None => Line::from(theme::action_label(label, style)),
    }
}

fn scope_label(discovery: &Discovery) -> Cow<'static, str> {
    discovery.subject.map_or_else(
        || Cow::Borrowed("All subjects"),
        |index| discovery.tree.subject_label(index),
    )
}

fn popular_attribution(width: u16) -> Span<'static> {
    let full = format!("{POPULAR_SOURCE} (max {RANKING_SAMPLE_SIZE})");
    let label = if full.len() <= usize::from(width) {
        full
    } else {
        format!("Hugging Face monthly votes (max {RANKING_SAMPLE_SIZE})")
    };

    Span::styled(label, theme::muted())
}

impl Discovery {
    fn results_provider(&self) -> Provider {
        self.active_query
            .as_ref()
            .map_or_else(|| self.route(self.feed), |query| query.route())
            .provider()
    }
}

fn scope_line(discovery: &Discovery, announcements: bool) -> Line<'static> {
    let scope = scope_label(discovery);
    let heading_style = theme::title(true);
    let heading = Span::styled(scope, heading_style);

    let provider = discovery.results_provider();
    let ranking = match discovery.feed {
        Feed::Recent => None,
        Feed::Popular if provider == Provider::OpenAlex => None,
        Feed::Popular => Some(POPULAR_SOURCE),
        Feed::Hot => Some("Hugging Face weekly picks by votes/day"),
    };

    let mut line = Line::from(heading);
    if announcements {
        line.push_span(format!(" / {ANNOUNCEMENTS_SOURCE}"));
    } else if provider == Provider::OpenAlex && discovery.feed == Feed::Popular {
        line.push_span(" / Most cited");
    } else if let Some(source) = ranking {
        line.push_span(format!(" / {source} (max {RANKING_SAMPLE_SIZE})"));
    }

    line
}

fn scope_text_paragraph(line: Line<'static>) -> Paragraph<'static> {
    Paragraph::new(line)
        .style(theme::muted())
        .wrap(Wrap { trim: true })
}

#[derive(PartialEq)]
pub(super) struct LoadingTail {
    generation: u64,
    count: usize,
    list: Rect,
}

fn draw_papers(
    frame: &mut Frame,
    area: Rect,
    workspace: &Workspace,
    hits: &mut HitAreas,
    preview: PaperPreviewLayout,
    focused: bool,
    needs_list_gap: bool,
) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }

    let discovery = &workspace.discovery;
    let Results::Loaded { papers, .. } = &discovery.results else {
        return None;
    };
    let paper = discovery.selected_paper()?;
    let (mut list, thumbnail) = if let Some(findings) = &discovery.findings {
        let [list, reply] = findings_layout(frame, area);
        hits.findings.draw(frame, reply, findings);
        (list, None)
    } else {
        let abstract_scroll = hits.preview_abstract(&paper.id);
        draw_paper_layout(frame, area, paper, preview, abstract_scroll)
    };

    // A compact cover can need the full height even when the adjacent list has room.
    if needs_list_gap && thumbnail.is_some() && list.height > MIN_COMPACT_PAPER_LIST_ROWS {
        list = below_header(list, ALIGNED_HEADING_GAP);
    }

    let gap = u16::from(list.height >= MIN_SPACED_LIST_ROWS);
    let title_limit = if thumbnail.is_some() {
        LIST_TITLE_ROWS_WITH_DETAILS
    } else {
        LIST_TITLE_ROWS
    };

    // The loader and its blank line scroll with the last paper, outside its hit area.
    const LOADING_ROWS: u16 = 2;
    let loading_more =
        matches!(discovery.pending, Some(super::Fetch::Next)) && list.height > LOADING_ROWS;

    // Removing the space on timeout would pull earlier papers back into view.
    // Keep it only while the same tail is still visible in the same viewport.
    let tail = LoadingTail {
        generation: discovery.generation,
        count: papers.len(),
        list,
    };
    let previous_tail = hits.loading_tail.take();
    let reserve_tail = loading_more || previous_tail.as_ref() == Some(&tail);

    let items = |area: Rect| {
        papers
            .iter()
            .enumerate()
            .map(|(index, paper)| {
                let mut area = area;
                let gap = if reserve_tail && index + 1 == papers.len() {
                    area.height -= LOADING_ROWS;
                    LOADING_ROWS
                } else {
                    gap
                };

                let selected = index == discovery.result_cursor;
                Choice::new(
                    index,
                    paper_item(paper, area, gap, title_limit, selected, focused),
                    gap,
                )
            })
            .collect()
    };

    hits.papers.show_partial_tail = discovery.paging.verified;
    draw_choices(
        frame,
        list,
        items,
        Some(discovery.result_cursor),
        Pane::Papers,
        &mut hits.papers,
        focused,
    );

    if reserve_tail
        && let Some(last) = hits.papers.choices.last()
        && last.index + 1 == papers.len()
        && last.area.bottom() + LOADING_ROWS <= list.bottom()
    {
        let position = hits.papers.scroll.position();
        if position.record > 0 || position.skipped_lines > 0 {
            hits.loading_tail = Some(tail);
        }

        if loading_more {
            let row = Rect::new(last.area.x, last.area.bottom() + 1, last.area.width, 1);
            draw_loading_papers(frame, row, &workspace.pdf_loading, true);
        }
    }

    thumbnail
}

fn findings_layout(frame: &mut Frame, area: Rect) -> [Rect; 2] {
    if area.width >= MIN_FINDINGS_COLUMNS {
        let [list, gutter, findings] = Layout::horizontal([
            Constraint::Length(FINDINGS_LIST_WIDTH),
            Constraint::Length(DETAILS_GUTTER),
            Constraint::Fill(1),
        ])
        .areas(area);

        let divider = Rect::new(gutter.x + gutter.width / 2, gutter.y, 1, gutter.height);
        frame.render_widget(
            Block::default()
                .borders(Borders::LEFT)
                .border_style(theme::muted()),
            divider,
        );
        return [list, findings];
    }

    let list_rows = (area.height / 3)
        .max(MIN_FINDINGS_LIST_ROWS)
        .min(area.height.saturating_sub(2));
    Layout::vertical([Constraint::Length(list_rows), Constraint::Fill(1)]).areas(area)
}

enum PaperPreviewLayout {
    Details { heading_row: Option<u16> },
    Inline { thumbnail: bool, excerpt_rows: u16 },
}

impl PaperPreviewLayout {
    fn inline(area: Rect) -> Self {
        let thumbnail =
            area.width >= MIN_INLINE_PREVIEW_COLUMNS && area.height >= MIN_THUMBNAIL_ROWS;

        // Give the abstract up to a quarter of the body when the page still fits beside the list.
        let excerpt_rows = (area.height / 4).clamp(MIN_EXCERPT_ROWS, MAX_EXCERPT_ROWS);
        let fits_excerpt = area.height >= MIN_PREVIEW_BODY_ROWS
            && (!thumbnail || area.height >= MAX_THUMBNAIL_ROWS + excerpt_rows);

        Self::Inline {
            thumbnail,
            excerpt_rows: if fits_excerpt { excerpt_rows } else { 0 },
        }
    }

    fn reserved_rows(&self) -> u16 {
        match *self {
            Self::Details { .. } => MIN_DETAILS_ROWS,
            Self::Inline {
                thumbnail,
                excerpt_rows,
            } => {
                // Keep two wrapped records, or the rows for a preview when it already fits.
                let list_rows = if thumbnail {
                    MIN_THUMBNAIL_ROWS
                } else {
                    MIN_COMPACT_PAPER_LIST_ROWS
                };
                list_rows + excerpt_rows
            }
        }
    }
}

fn draw_paper_layout(
    frame: &mut Frame,
    area: Rect,
    paper: &Paper,
    preview: PaperPreviewLayout,
    abstract_scroll: &mut ListScroll,
) -> (Rect, Option<Rect>) {
    let (thumbnail, excerpt_rows) = match preview {
        PaperPreviewLayout::Details { heading_row } => {
            let [list, _, mut details] = Layout::horizontal([
                Constraint::Min(MIN_PAPER_LIST_WIDTH),
                Constraint::Length(DETAILS_GUTTER),
                Constraint::Length(DETAILS_WIDTH),
            ])
            .areas(area);
            if let Some(heading_row) = heading_row {
                details.height = details.bottom() - heading_row;
                details.y = heading_row;
            }

            return (
                list,
                Some(draw_paper_details(frame, details, paper, abstract_scroll)),
            );
        }
        PaperPreviewLayout::Inline {
            thumbnail,
            excerpt_rows,
        } => (thumbnail, excerpt_rows),
    };
    let results = if excerpt_rows > 0 {
        let [list, excerpt] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(excerpt_rows)]).areas(area);
        draw_preview(frame, excerpt, paper, abstract_scroll);
        list
    } else {
        area
    };

    if !thumbnail {
        return (results, None);
    }

    let [list, _, preview] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(COMPACT_GUTTER),
        Constraint::Length(COMPACT_THUMBNAIL_WIDTH),
    ])
    .areas(results);
    let thumbnail = Rect {
        height: preview.height.min(MAX_THUMBNAIL_ROWS),
        ..preview
    };

    (list, Some(thumbnail))
}

pub(in crate::workspace) fn draw_paper_details(
    frame: &mut Frame,
    area: Rect,
    paper: &Paper,
    abstract_scroll: &mut ListScroll,
) -> Rect {
    let title = wrapped_excerpt(
        &render_prose(&paper.title),
        usize::from(area.width),
        MAX_DETAILS_TITLE_ROWS,
    );

    let heading_rows = 1;
    let heading_gap = 1;
    let title_rows = title.len() as u16;
    let text_rows = heading_rows + heading_gap + title_rows;

    // In a short preview leave at least one scrollable row below the title.
    let summary_row = u16::from(!paper.summary.is_empty());
    let image_budget = area.height.saturating_sub(text_rows + summary_row);
    let base_image_rows = (area.height / 2).min(MAX_THUMBNAIL_ROWS).min(image_budget);
    let short_image_rows = area
        .height
        .saturating_sub(text_rows + MIN_DETAILS_ABSTRACT_ROWS)
        .min(MAX_THUMBNAIL_ROWS)
        .max(base_image_rows);

    // Grow the cover only after reserving a gap and six rows of abstract.
    let image_rows = area
        .height
        .saturating_sub(text_rows + DETAILS_EXCERPT_AND_GAP_ROWS)
        .min(MAX_DETAILS_THUMBNAIL_ROWS)
        .max(short_image_rows);

    // Spend the row on the abstract when the larger page uses the remaining space.
    let title_gap = u16::from(area.height > text_rows + image_rows + MIN_DETAILS_ABSTRACT_ROWS);
    let [heading, _, image, _, title_area, abstract_area] = Layout::vertical([
        Constraint::Length(heading_rows),
        Constraint::Length(heading_gap),
        Constraint::Length(image_rows),
        Constraint::Length(title_gap),
        Constraint::Length(title_rows),
        Constraint::Min(0),
    ])
    .areas(area);

    let heading_line = Line::styled("Preview", theme::title(true));
    let heading_line = with_heading_icon(
        heading_line,
        PREVIEW_ICON,
        heading.width,
        ghostty_icons_available(),
    );
    frame.render_widget(heading_line, heading);

    let title = title.into_iter().map(Line::raw).collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(title).style(theme::title(true)), title_area);
    if !paper.summary.is_empty() {
        draw_preview_abstract(frame, abstract_area, &paper.summary, abstract_scroll);
    }

    image
}

struct Choice<'a> {
    index: usize,
    lines: Vec<Line<'a>>,
    gap: u16,
}

impl<'a> Choice<'a> {
    fn new(index: usize, lines: Vec<Line<'a>>, gap: u16) -> Self {
        Self { index, lines, gap }
    }

    fn height(&self) -> usize {
        self.lines.len()
    }
}

fn draw_choices<'a>(
    frame: &mut Frame,
    area: Rect,
    choices: impl Fn(Rect) -> Vec<Choice<'a>>,
    cursor: Option<usize>,
    pane: Pane,
    panel: &mut Panel,
    focused: bool,
) {
    if area.is_empty() {
        return;
    }

    let highlight = if pane == Pane::Papers || focused {
        Style::new().bg(theme::SELECTION)
    } else {
        Style::default()
    };
    let list = List::default().highlight_style(highlight);

    let mut body = area;
    if pane == Pane::Categories && area.width > SUBJECT_SCROLLBAR_COLUMNS {
        // Keep the subject labels' wrapping stable when the track appears.
        body.width -= SUBJECT_SCROLLBAR_COLUMNS;
    }

    let mut choices_at_width = choices(body);
    let mut rows = choice_rows(&choices_at_width, area.height);
    let scrolling_body = rows.body(area);
    if scrolling_body.width < body.width {
        body = scrolling_body;
        choices_at_width = choices(body);
        rows = choice_rows(&choices_at_width, area.height);
    }

    // Show the start of the next wrapped title in any remaining rows.
    let visible = if panel.show_partial_tail {
        panel.scroll.visible_with_partial_tail(&rows, cursor)
    } else {
        panel.scroll.visible(&rows, cursor)
    };

    let selection = cursor
        .filter(|index| visible.contains(index))
        .map(|index| index - visible.start);
    let mut state = ListState::default().with_selected(selection);
    panel
        .items
        .extend(choices_at_width.iter().map(|choice| choice.index));

    // Slice the lines before handing them to Ratatui so its record-based list
    // and the mouse targets agree when the viewport cuts through a record.
    let mut gaps = Vec::new();
    let items = choices_at_width
        .into_iter()
        .enumerate()
        .skip(visible.start)
        .take(visible.len())
        .map(|(index, choice)| {
            let (area, lines) = panel.scroll.clip_record(&rows, body, visible.start, index);
            let gap_start = choice.height().saturating_sub(usize::from(choice.gap));
            let content_height = gap_start.min(lines.end).saturating_sub(lines.start) as u16;
            if content_height > 0 {
                panel.choices.push(ChoiceHit {
                    area: Rect {
                        height: content_height,
                        ..area
                    },
                    index: choice.index,
                    first_line_visible: lines.start == 0,
                });
            }
            if content_height < area.height {
                gaps.push(Rect::new(
                    area.x,
                    area.y + content_height,
                    area.width,
                    area.height - content_height,
                ));
            }
            ListItem::new(
                choice
                    .lines
                    .into_iter()
                    .skip(lines.start)
                    .take(lines.len())
                    .collect::<Vec<_>>(),
            )
        });
    frame.render_stateful_widget(list.items(items), body, &mut state);

    // Clear the selection tint from gaps before drawing the scrollbar.
    for gap in gaps {
        frame.render_widget(Block::default().style(theme::text()), gap);
    }
    panel.scroll.draw(frame, area, rows, visible.start, focused);
}

fn choice_rows(choices: &[Choice<'_>], height: u16) -> ListRows {
    ListRows::new(choices.iter().map(Choice::height), height).with_clipped_records()
}

fn paper_item(
    paper: &Paper,
    area: Rect,
    gap: u16,
    title_limit: usize,
    selected: bool,
    focused: bool,
) -> Vec<Line<'static>> {
    let width = usize::from(area.width).saturating_sub(PAPER_CURSOR_WIDTH);
    let available_rows = usize::from(area.height);
    let metadata_rows = usize::from(available_rows >= 2);
    let title_rows = available_rows
        .saturating_sub(metadata_rows)
        .min(title_limit);
    let title_style = theme::title(selected && focused);
    // Give every content row the same prefix so clipped records keep the selection bar.
    let prefix = if selected {
        Span::styled(
            format!("{PAPER_SELECTION_BAR} "),
            theme::focus_rail(focused),
        )
    } else {
        Span::raw(" ".repeat(PAPER_CURSOR_WIDTH))
    };
    let content_line = |content| Line::from(vec![prefix.clone(), content]);
    let mut lines: Vec<_> = paper_title_lines(paper, width, title_rows)
        .into_iter()
        .map(|title| content_line(Span::styled(title, title_style)))
        .collect();

    if metadata_rows > 0 {
        let mut metadata = publication_line(paper, width);
        metadata.spans.insert(0, prefix);
        lines.push(metadata);
    }

    for _ in 0..gap {
        lines.push(Line::default());
    }

    lines
}

pub(in crate::workspace) fn paper_title_lines(
    paper: &Paper,
    width: usize,
    height: usize,
) -> Vec<String> {
    wrapped_excerpt(&render_prose(&paper.title), width, height)
}

fn draw_preview(frame: &mut Frame, area: Rect, paper: &Paper, abstract_scroll: &mut ListScroll) {
    let gap = u16::from(area.height > MIN_EXCERPT_ROWS);
    let [rule, heading, _, excerpt] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(gap),
        Constraint::Fill(1),
    ])
    .areas(area);
    draw_rule(frame, rule);

    let (label, text) = if paper.summary.is_empty() {
        ("Selected paper", &paper.title)
    } else {
        ("Preview", &paper.summary)
    };
    frame.render_widget(
        Line::styled(label, theme::muted().add_modifier(Modifier::BOLD)),
        heading,
    );

    draw_preview_abstract(frame, excerpt, text, abstract_scroll);
}

fn draw_preview_abstract(frame: &mut Frame, area: Rect, text: &str, scroll: &mut ListScroll) {
    if area.is_empty() {
        return;
    }

    let text = Paragraph::new(render_prose(text))
        .style(theme::muted())
        .wrap(Wrap { trim: true });
    let mut rows = ListRows::single_lines(text.line_count(area.width), area.height);
    let body = rows.body(area);
    if body != area {
        rows = ListRows::single_lines(text.line_count(body.width), area.height);
    }

    let visible = scroll.visible(&rows, None);
    let offset = u16::try_from(visible.start).unwrap_or(u16::MAX);
    frame.render_widget(text.scroll((offset, 0)), body);
    scroll.draw(frame, area, rows, visible.start, true);
}

fn draw_abstract(
    frame: &mut Frame,
    mut area: Rect,
    paper: &Paper,
    scroll: u16,
    hits: &mut HitAreas,
) -> u16 {
    if area.is_empty() {
        return scroll;
    }

    area.width = area.width.min(ABSTRACT_MEASURE);
    let heading_gap = u16::from(area.height >= 5);
    let body_gap = u16::from(area.height >= 7);
    let title_rows = area
        .height
        .saturating_sub(2 + heading_gap + body_gap)
        .min(ABSTRACT_TITLE_ROWS);
    let title = wrapped_excerpt(
        &render_prose(&paper.title),
        usize::from(area.width),
        usize::from(title_rows),
    );
    let [heading, _, title_area, _, body] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(heading_gap),
        Constraint::Length(title.len() as u16),
        Constraint::Length(body_gap),
        Constraint::Fill(1),
    ])
    .areas(area);

    frame.render_widget(
        Line::styled("Abstract", theme::muted().add_modifier(Modifier::BOLD)),
        heading,
    );
    frame.render_widget(Paragraph::new(title.join("\n")), title_area);

    let text = if paper.summary.is_empty() {
        "No abstract available."
    } else {
        &paper.summary
    };
    let abstract_text = Paragraph::new(render_prose(text))
        .style(theme::muted())
        .wrap(Wrap { trim: true });

    let last_line = abstract_text
        .line_count(body.width)
        .saturating_sub(usize::from(body.height));
    hits.abstract_body = body;
    hits.abstract_scroll_limit = u16::try_from(last_line).unwrap_or(u16::MAX);

    let scroll = scroll.min(hits.abstract_scroll_limit);
    frame.render_widget(abstract_text.scroll((scroll, 0)), body);

    scroll
}

fn follow_label(discovery: &Discovery, index: usize) -> Option<String> {
    let tree = &discovery.tree;
    let code = tree.follow_category(index)?;
    let action = if tree.follows(code) {
        "Unfollow"
    } else {
        "Follow"
    };

    let node = tree.node(index);
    if !node.arxiv.is_empty() && !node.arxiv.contains(&code) {
        return Some(format!("{action} OpenAlex"));
    }

    if node.arxiv.len() > 1 {
        return Some(format!("{action} {code}"));
    }

    Some(action.to_owned())
}

pub(in crate::workspace) fn footer_controls(workspace: &Workspace, footer: &mut PaneFooter) {
    let discovery = &workspace.discovery;
    let escape = StatusCommand::Key(KeyCode::Esc);
    if discovery.abstract_scroll.get().is_some() {
        footer.shortcut(escape, "Esc", "Papers");
        if workspace.queue_shortcut_target().is_some() {
            footer.queue_shortcut();
        }
        return;
    }

    if discovery.input.is_some() {
        footer.open_shortcut("Apply");
        footer.shortcut(escape, "Esc", "Back");
        return;
    }

    if discovery.pane == Pane::Papers && discovery.can_retry() {
        let label = if discovery.has_more() {
            "Continue"
        } else {
            "Retry"
        };
        footer.shortcut(StatusCommand::Key(KeyCode::Char('r')), "r", label);
    }

    let escape_available = !workspace.prefix.armed && !workspace.overlay_open();
    let dismiss = if discovery.findings_pending() {
        Some("Stop")
    } else if discovery.findings.is_some() {
        Some("Back")
    } else {
        None
    };

    let paper_selected = discovery.pane == Pane::Papers && discovery.selected_paper().is_some();
    let preview_column = discovery.hits.borrow().preview_column;
    if paper_selected {
        footer.browse_paper_controls(
            dismiss,
            escape_available,
            workspace.action_target().is_some(),
            workspace.queue_shortcut_target().is_some(),
            preview_column.is_some(),
        );
    } else {
        if let Some(label) = dismiss {
            if escape_available {
                footer.shortcut(escape, "Esc", label);
            } else {
                footer.link(escape, label);
            }
        }

        if discovery.pane == Pane::Categories {
            if let Some(index) = discovery.subject_for_star() {
                let star = if discovery.tree.is_favorite(index) {
                    "Unstar"
                } else {
                    "Star"
                };
                let follow = follow_label(discovery, index);
                footer.subject_controls(star, follow.as_deref());
            } else {
                footer.shortcut(StatusCommand::Key(KeyCode::Char('f')), "f", "Filter");
                footer.shortcut(StatusCommand::Key(KeyCode::Char('v')), "v", "Lists");
            }
        }
    }

    if dismiss.is_none() && workspace.browse_can_go_back() {
        footer.shortcut(escape, "Esc", "Back");
    }

    if paper_selected && let Some(column) = preview_column {
        footer.preview_findings(column);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_icons_use_one_cell_and_preserve_the_label_when_they_do_not_fit() {
        let heading = Line::raw("Preview");
        let label_width = heading.width() as u16;
        for glyph in [SUBJECTS_ICON, RESULTS_ICON, PREVIEW_ICON] {
            assert_eq!(Span::raw(glyph).width(), 1);
            assert_eq!(
                with_heading_icon(heading.clone(), glyph, label_width, true),
                heading,
            );
            assert_eq!(
                with_heading_icon(heading.clone(), glyph, label_width + 2, false),
                heading,
            );

            let decorated = with_heading_icon(heading.clone(), glyph, label_width + 2, true);
            assert_eq!(decorated.width(), heading.width() + 2);
            assert_eq!(decorated.spans[0].style.fg, Some(theme::TEXT));
            assert_eq!(decorated.spans[1], heading.spans[0]);
        }
    }
}
