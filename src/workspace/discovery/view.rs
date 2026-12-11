use std::borrow::Cow;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect, Size},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Padding, Paragraph, Wrap},
};

use crate::{
    arxiv::{Feed, MAX_RESULTS},
    math::render_prose,
    paper::Paper,
    scrollbar::{ListRows, ListScroll},
    taxonomy::Kind,
    theme,
    workspace::{
        Workspace,
        pdf_loading::{PdfLoading, Surface},
        terminal_icons::ghostty_icons_available,
        text::{truncate, wrapped_excerpt},
        view::{below_header, draw_empty_state},
    },
};

use super::{
    Discovery, Input, Pane, Results,
    form::{FormLayout, SUBJECT_SCROLLBAR_COLUMNS, draw_rule},
    mouse::{ChoiceHit, HitAreas, Panel},
    preview::{ResultList, Status},
    tree::CategoryList,
};

const TREE_INDENT: usize = 2;
const FAVORITE_ROW_INSET: usize = 1;
const STAR_TARGET_COLUMNS: u16 = 2;
const MIN_SUBJECT_CODE_COLUMNS: usize = 5;
const SUBJECT_CODE_GAP: usize = 2;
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
const PAPER_METADATA_GAP: usize = 2;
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
const MAX_THUMBNAIL_ROWS: u16 = 10;
const MAX_DETAILS_THUMBNAIL_ROWS: u16 = 10;
const MIN_DETAILS_ABSTRACT_ROWS: u16 = 2;
const COMPACT_THUMBNAIL_WIDTH: u16 = 16;
pub(super) const COMPACT_THUMBNAIL_BOUNDS: Size =
    Size::new(COMPACT_THUMBNAIL_WIDTH, MAX_THUMBNAIL_ROWS);
pub(super) const DETAILS_THUMBNAIL_BOUNDS: Size =
    Size::new(DETAILS_WIDTH, MAX_DETAILS_THUMBNAIL_ROWS);
const MIN_COMPACT_LIST_WIDTH: u16 = 28;
const COMPACT_GUTTER: u16 = 1;
pub(super) const MIN_INLINE_PREVIEW_COLUMNS: u16 =
    MIN_COMPACT_LIST_WIDTH + COMPACT_GUTTER + COMPACT_THUMBNAIL_WIDTH;
const THUMBNAIL_CAPTION_ROWS: u16 = 1;
const COMPACT_PREVIEW_ROWS: u16 = MAX_THUMBNAIL_ROWS + THUMBNAIL_CAPTION_ROWS;
const MAX_DETAILS_TITLE_ROWS: usize = 3;
const ABSTRACT_MEASURE: u16 = 76;
const ABSTRACT_TITLE_ROWS: u16 = 3;
const MIN_DRAFT_COLUMNS: u16 = 6;
const PROMPT_GAP: &str = "  ";
const MIN_BORDERED_FIELD_PANEL_ROWS: u16 = 8;
const FIELD_PADDING_COLUMNS: u16 = 1;
// Leave a row each for the heading, query, wrapped scope, and results.
const MIN_WRAPPED_SEARCH_SCOPE_PANEL_ROWS: u16 = 4;
const MAX_BROWSE_SCOPE_ROWS: u16 = 2;
const MIN_SCOPE_NAME_COLUMNS: u16 = 12;
const SCOPE_COUNT_GAP: u16 = 2;
const FEED_CONTROL_GAP: u16 = 2;
const CONTROL_GAP_ROWS: u16 = 1;
const MIN_ROWS_WITH_FEED_CONTROLS: u16 = 4;
const ANNOUNCEMENTS_SOURCE: &str = "arXiv daily announcements";
const INLINE_FINDINGS_WIDTH: u16 = 13;
const MIN_INLINE_FINDINGS_COLUMNS: u16 = 32;
const SHORT_FINDINGS_WIDTH: u16 = 10;
const MIN_SHORT_FINDINGS_COLUMNS: u16 = 26;
pub(super) const MIN_FINDINGS_COLUMNS: u16 = 70;
const FINDINGS_LIST_WIDTH: u16 = 30;
const MIN_FINDINGS_LIST_ROWS: u16 = 3;
const MIN_COMPACT_FINDINGS_ROWS_WITH_FILTERS: u16 = 15;

pub(in crate::workspace) fn draw(
    frame: &mut Frame,
    area: Rect,
    workspace: &Workspace,
    framed: bool,
) {
    let discovery = &workspace.discovery;
    let focused = workspace.discovery_has_focus();
    let workspace_visible = !workspace.overlay_open();
    let loading = &workspace.pdf_loading;

    let pane = discovery.visible_pane();
    let layout = FormLayout::new(area, pane, framed);
    let [categories, papers] = layout.content_areas(pane);
    let split = !categories.is_empty() && !papers.is_empty();
    let (back, action) = button_labels(discovery);
    let has_findings_action = can_show_findings(discovery);
    let mut findings =
        (has_findings_action && discovery.findings.is_none()).then_some("Findings [i]");
    let show_abstract = has_findings_action && discovery.findings.is_none();
    let mut buttons = layout.button_areas(back, action, has_findings_action, show_abstract);
    let (inline_findings, inline_label) = inline_findings_button(papers);
    if findings.is_some() && buttons[2].is_empty() && area.height > 3 && !inline_findings.is_empty()
    {
        buttons[2] = inline_findings;
        findings = Some(inline_label);
    }

    if findings.is_none() {
        buttons[2] = Rect::default();
    }
    let help = help_line(discovery, layout.help_width(), split);
    let toggle = layout.toggle_area(!split && discovery.input.is_none() && back.is_none(), pane);
    layout.draw(frame, toggle, pane, help, workspace.destination);

    let mut hits = discovery.hits.borrow_mut();
    hits.reset(frame.area(), buttons);
    hits.pane_toggle = toggle;
    if let Some(scroll) = discovery.abstract_scroll.get()
        && let Some(paper) = discovery.selected_paper()
    {
        let (scroll, body) = draw_abstract(frame, layout.body, paper, scroll);
        hits.abstract_body = body;
        discovery.abstract_scroll.set(Some(scroll));
        FormLayout::draw_buttons(frame, buttons, back, action, findings);
        if workspace_visible {
            hits.hover_actions(frame, &workspace.hover.borrow());
        }
        return;
    }

    // Reserve the eventual inline button during loading so controls stay on the same row.
    let loaded_buttons = layout.button_areas(None, Some("Open"), true, true);
    let toolbar_width = if area.height > 3 && loaded_buttons[2].is_empty() {
        papers.width - inline_findings.width
    } else {
        papers.width
    };
    let results_column = ResultsColumn {
        area: papers,
        toolbar_width,
        split,
    };
    let results = draw_results(
        frame,
        results_column,
        discovery,
        loading,
        focused,
        &mut hits,
    );
    draw_tree(
        frame,
        categories,
        discovery,
        focused,
        &mut hits,
        results.column_rows,
    );
    FormLayout::draw_buttons(frame, buttons, back, action, findings);
    if workspace_visible {
        hits.hover_actions(frame, &workspace.hover.borrow());
    }

    if workspace_visible
        && let Some([image, caption]) = results.thumbnail
        && let Results::Loaded { papers, .. } = &discovery.results
        && let Some(paper) = papers.get(discovery.result_cursor)
    {
        let mut preview = discovery.preview.borrow_mut();
        draw_preview_thumbnail(
            frame,
            [image, caption],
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
    [image, caption]: [Rect; 2],
    paper: &Paper,
    preview: &mut super::preview::Preview,
    loading: &PdfLoading,
    surface: Surface,
) {
    if image.is_empty() {
        return;
    }

    let label = match preview.draw(frame, image, paper) {
        Status::Ready => "PDF page 1",
        Status::Loading => {
            if !loading.draw(frame, image, surface, &paper.id, None) {
                return;
            }
            "Loading preview…"
        }
        Status::Unavailable if caption.width == COMPACT_THUMBNAIL_WIDTH => "No preview",
        Status::Unavailable => "PDF preview unavailable",
    };
    frame.render_widget(Line::styled(label, theme::muted()), caption);
}

fn inline_findings_button(papers: Rect) -> (Rect, &'static str) {
    let (width, label) = if papers.width >= MIN_INLINE_FINDINGS_COLUMNS {
        (INLINE_FINDINGS_WIDTH, "Findings [i]")
    } else if papers.width >= MIN_SHORT_FINDINGS_COLUMNS {
        (SHORT_FINDINGS_WIDTH, "Findings")
    } else {
        return (Rect::default(), "");
    };

    (Rect::new(papers.right() - width, papers.y, width, 1), label)
}

fn can_show_findings(discovery: &Discovery) -> bool {
    discovery.pane == Pane::Papers
        && discovery.input.is_none()
        && discovery.abstract_scroll.get().is_none()
        && discovery.selected_paper().is_some()
}

fn button_labels(discovery: &Discovery) -> (Option<&'static str>, Option<&'static str>) {
    if discovery.abstract_scroll.get().is_some() {
        return (Some("Back"), None);
    }
    if discovery.input.is_some() {
        return (Some("Back"), Some("Apply"));
    }
    let dismiss = if discovery.findings_pending() {
        Some("Stop [Esc]")
    } else if discovery.findings.is_some() {
        Some("Back")
    } else {
        None
    };
    if discovery.pane == Pane::Categories && discovery.tree.cursor.is_some() {
        return (dismiss, Some("Choose"));
    }
    if discovery.pane == Pane::Papers {
        if discovery.selected_paper().is_some() {
            return (dismiss, Some("Open"));
        }
        if discovery.can_retry() {
            return (dismiss, Some("Retry"));
        }
    }

    (dismiss, None)
}

#[derive(Clone, Copy)]
struct BrowseColumnRows {
    heading: u16,
    list_top: u16,
}

#[derive(Default)]
struct DrawnResults {
    thumbnail: Option<[Rect; 2]>,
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
    let editing = matches!(&discovery.input, Some(Input::Filter(_)));
    let filter = match &discovery.input {
        Some(Input::Filter(draft)) => draft,
        _ => &tree.filter,
    };
    let active = focused && discovery.pane == Pane::Categories && discovery.input.is_none();
    let error = tree.favorites_error();
    let mut body = if let Some(rows) = column_rows.filter(|_| error.is_none()) {
        draw_aligned_tree_header(frame, area, rows, tree.list, filter, hits)
    } else {
        let heading = Some(subjects_heading(area.width));
        let [mut body, field] = draw_heading(
            frame,
            area,
            heading,
            "Filter",
            filter,
            editing,
            MIN_CATEGORY_BODY_ROWS,
        );
        hits.categories.field = field;

        let before_tabs = body;
        draw_category_tabs(frame, &mut body, tree.list, hits);
        let has_controls = !field.is_empty() || body != before_tabs;
        let reserved_rows = MIN_CATEGORY_ROWS_AFTER_GAP + u16::from(error.is_some());
        if has_controls && body.height > reserved_rows {
            body = below_header(body, 1);
        }

        body
    };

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

    let anchor = tree.cursor.or(discovery.subject);
    let cursor = anchor.and_then(|index| visible.iter().position(|&node| node == index));
    let items = |area: Rect| {
        visible
            .iter()
            .enumerate()
            .map(|(position, &index)| {
                let next_starts_group = tree.list == CategoryList::All
                    && visible
                        .get(position + 1)
                        .is_some_and(|&next| tree.node(next).kind == Kind::Group);
                let gap = u16::from(next_starts_group && area.height > 1);
                let selected = active && tree.cursor == Some(index);
                let lines = tree_item(discovery, index, filter, area, gap, selected);
                Choice::new(index, lines, gap)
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
        let column = category_indent(discovery, index) as u16;
        if first_line_visible
            && tree.node(index).kind == Kind::Subject
            && column + STAR_TARGET_COLUMNS <= row.width
        {
            let star = Rect::new(row.x + column, row.y, STAR_TARGET_COLUMNS, 1);
            hits.stars.push((star, index));
        }
    }
}

fn draw_aligned_tree_header(
    frame: &mut Frame,
    area: Rect,
    rows: BrowseColumnRows,
    list: CategoryList,
    filter: &str,
    hits: &mut HitAreas,
) -> Rect {
    let tabs_row = rows
        .heading
        .saturating_sub(MIN_CATEGORY_TAB_ROWS)
        .max(area.y);
    if !filter.is_empty() && tabs_row > area.y {
        let field = Rect::new(area.x, tabs_row - 1, area.width, 1);
        draw_input(frame, field, "Filter", filter, false);
        hits.categories.field = field;
    }

    let mut tabs = Rect::new(area.x, tabs_row, area.width, rows.heading - tabs_row);
    draw_category_tabs(frame, &mut tabs, list, hits);
    let heading = Rect::new(area.x, rows.heading, area.width, 1);
    frame.render_widget(subjects_heading(heading.width), heading);

    below_header(area, rows.list_top - area.y)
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

fn category_indent(discovery: &Discovery, index: usize) -> usize {
    match discovery.tree.list {
        CategoryList::All => discovery.tree.depth(index) * TREE_INDENT,
        CategoryList::Favorites => FAVORITE_ROW_INSET,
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

fn tree_item(
    discovery: &Discovery,
    index: usize,
    filter: &str,
    area: Rect,
    gap: u16,
    active: bool,
) -> Vec<Line<'static>> {
    let tree = &discovery.tree;
    let node = tree.node(index);
    let current = discovery.subject == Some(index);
    let favorite = tree.is_favorite(index);
    let child = tree.list == CategoryList::All && node.kind != Kind::Group;
    let style = if active {
        theme::title(true)
    } else if current {
        Style::new().fg(theme::REFERENCE_TEXT)
    } else if child && node.kind != Kind::Subject {
        theme::muted()
    } else {
        theme::title(false)
    };

    let marker = match node.kind {
        Kind::Subject => subject_star(favorite),
        _ if !filter.trim().is_empty() || tree.is_expanded(index) => Span::raw("−"),
        _ => Span::raw("+"),
    };
    let indent = " ".repeat(category_indent(discovery, index));
    let marker_columns = if node.kind == Kind::Subject {
        usize::from(STAR_TARGET_COLUMNS)
    } else {
        marker.width()
    };
    let marker_padding = marker_columns - marker.width() + 1;
    let mut prefix = Line::from(vec![
        Span::raw(indent),
        marker,
        Span::raw(" ".repeat(marker_padding)),
    ])
    .style(style);

    let name = if tree.list == CategoryList::Favorites {
        tree.subject_label(index)
    } else {
        node.name.into()
    };
    let mut max_rows = usize::from(area.height.saturating_sub(gap));
    let mut lines = Vec::new();
    if node.kind == Kind::Subject {
        let code = Span::styled(node.code, Style::new().fg(theme::ACCENT).bold());
        let code_width = code.width();
        let code_columns = MIN_SUBJECT_CODE_COLUMNS.max(code_width) + SUBJECT_CODE_GAP;
        let available = usize::from(area.width).saturating_sub(prefix.width());

        if available >= code_columns + MIN_SUBJECT_NAME_COLUMNS {
            prefix.spans.push(code);
            prefix
                .spans
                .push(Span::raw(" ".repeat(code_columns - code_width)));
        } else if available >= code_width && max_rows > 1 {
            // Keep long codes intact and give the name the full remaining width.
            let name_indent = " ".repeat(prefix.width());
            prefix.spans.push(code);
            lines.push(prefix);
            prefix = Line::styled(name_indent, style);
            max_rows -= 1;
        }
    }

    let name_column = prefix.width();
    let width = usize::from(area.width).saturating_sub(name_column);
    let mut wrapped_name = wrapped_excerpt(&name, width, max_rows).into_iter();
    if let Some(first) = wrapped_name.next() {
        prefix.spans.push(Span::raw(first));
    }
    lines.push(prefix);
    lines
        .extend(wrapped_name.map(|name| Line::styled(format!("{:name_column$}{name}", ""), style)));

    if gap > 0 {
        lines.push(Line::default());
    }

    lines
}

#[derive(Clone, Copy)]
struct ResultsColumn {
    area: Rect,
    toolbar_width: u16,
    split: bool,
}

fn draw_results(
    frame: &mut Frame,
    column: ResultsColumn,
    discovery: &Discovery,
    loading: &PdfLoading,
    focused: bool,
    hits: &mut HitAreas,
) -> DrawnResults {
    if column.area.is_empty() {
        return DrawnResults::default();
    }

    let announcements = matches!(
        &discovery.results,
        Results::Loaded {
            announcements: true,
            ..
        }
    );
    let ResultsHeader {
        body,
        editing,
        wrapped_scope,
        has_findings_room,
        top_toolbar,
        fallback_position,
    } = draw_results_header(frame, column, discovery, announcements, focused, hits);

    let show_scope =
        discovery.active_query.is_some() && !editing && body.height > 3 && has_findings_room;
    let show_announcement_scope = announcements && body.height > 1;
    let (scope, max_scope_rows) = if let Some(scope) = wrapped_scope {
        let text = if announcements {
            Cow::Owned(format!("{scope} / {ANNOUNCEMENTS_SOURCE}"))
        } else {
            scope
        };

        (Some(Line::raw(text)), body.height)
    } else {
        let scope =
            (show_scope || show_announcement_scope).then(|| scope_line(discovery, announcements));
        (scope, MAX_BROWSE_SCOPE_ROWS)
    };
    // Use the same heading width as papers load and their position appears.
    let count_width = paper_position(MAX_RESULTS, MAX_RESULTS).width() as u16;
    let position_columns = count_width + SCOPE_COUNT_GAP;
    let heading_width_at = |width: u16| {
        if !editing && width >= MIN_SCOPE_NAME_COLUMNS + position_columns {
            width - position_columns
        } else {
            width
        }
    };
    let scope_rows_at = |width: u16| {
        scope.as_ref().map_or(0, |scope| {
            scope_text_paragraph(scope.clone())
                .line_count(heading_width_at(width))
                .min(usize::from(max_scope_rows))
                .min(usize::from(body.height.saturating_sub(1))) as u16
        })
    };
    let detail_scope_width = body.width.saturating_sub(DETAILS_WIDTH + DETAILS_GUTTER);
    let can_show_details = discovery.findings.is_none() && body.width >= MIN_DETAILS_COLUMNS;
    let min_aligned_body_rows = MIN_DETAILS_ROWS + ALIGNED_HEADING_ROWS;
    let aligned_columns = column.split
        && discovery.input.is_none()
        && can_show_details
        && body.height >= min_aligned_body_rows;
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
    let aligned_heading_rows = if aligned_columns {
        ALIGNED_HEADING_ROWS
    } else {
        0
    };

    // Reserve scope and results space before adding a gap below the controls.
    let content = below_header(body, scope_rows.max(aligned_heading_rows));
    let has_scope_heading = !editing && scope_rows > 0;
    let preview = if details_fit {
        PaperPreviewLayout::Details { heading_row: None }
    } else {
        // Leave space on both sides of the scope before growing the compact excerpt.
        let mut scope_spacing = if top_toolbar && has_scope_heading {
            CONTROL_GAP_ROWS + ALIGNED_HEADING_GAP
        } else {
            0
        };
        if content.width >= MIN_INLINE_PREVIEW_COLUMNS && content.height >= COMPACT_PREVIEW_ROWS {
            scope_spacing = scope_spacing.min(content.height - COMPACT_PREVIEW_ROWS);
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
    let has_controls = !hits.papers.field.is_empty() || !hits.papers.feed.is_empty();
    // In aligned columns, the Subjects tabs need the toolbar row and its spacer.
    let room_below_controls = aligned_columns || content.height > reserved_rows;
    let controls_gap = if has_controls && room_below_controls {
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
        let scope_area = Rect {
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
        frame.render_widget(scope_text_paragraph(scope), scope_area);
        if has_scope_heading && heading_width < scope_width {
            position_area = Rect::new(
                scope_area.right(),
                scope_top,
                scope_width - heading_width,
                1,
            );
        }
    }

    if !editing
        && !position_area.is_empty()
        && let Results::Loaded { papers, .. } = &discovery.results
        && !papers.is_empty()
    {
        let count = paper_position(discovery.result_cursor + 1, papers.len());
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
    if let Results::Loaded { papers, .. } = &discovery.results
        && !papers.is_empty()
    {
        let focused = focused && discovery.pane == Pane::Papers && discovery.input.is_none();
        let thumbnail = draw_papers(frame, body, discovery, papers, hits, preview, focused);
        return DrawnResults {
            thumbnail,
            column_rows,
        };
    }

    match &discovery.results {
        Results::Idle => {
            if !editing {
                draw_empty_state(frame, body, "Choose a subject or search papers");
            }
        }
        Results::Loading => draw_loading_papers(frame, body, loading),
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
    editing: bool,
    wrapped_scope: Option<Cow<'static, str>>,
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
    let query = match &discovery.input {
        Some(Input::Search(draft)) => draft,
        _ => &discovery.text,
    };
    let (prompt, wrapped_scope) = if editing {
        search_prompt(discovery, area)
    } else {
        (Cow::Borrowed("Query"), None)
    };

    let heading = if announcements && area.height == 2 {
        Line::styled(ANNOUNCEMENTS_SOURCE, theme::muted())
    } else {
        section_title(Pane::Papers)
    };

    let sort_key_available = focused && discovery.subject_for_follow_shortcut().is_none();
    let [feed, date] = feed_controls(discovery, sort_key_available);
    let controls_width = feed.width() + usize::from(FEED_CONTROL_GAP) + date.width();
    let hidden_sort_key = if sort_key_available {
        0
    } else {
        theme::keycap("s").width()
    };
    let top_toolbar = discovery.input.is_none()
        && discovery.findings.is_none()
        && area.height > MIN_ROWS_WITH_FEED_CONTROLS
        && controls_width + hidden_sort_key <= usize::from(column.toolbar_width);

    // Leave room above the Subjects tabs for a persistent filter in the aligned layout.
    let reserve_filter_row = top_toolbar
        && column.split
        && area.width >= MIN_DETAILS_COLUMNS
        && query.is_empty()
        && !discovery.tree.filter.is_empty();
    let area = below_header(area, u16::from(reserve_filter_row));
    let fallback_position = if !top_toolbar {
        let offset = heading.width() as u16 + SCOPE_COUNT_GAP;
        Rect::new(
            area.x + offset.min(column.toolbar_width),
            area.y,
            column.toolbar_width.saturating_sub(offset),
            1,
        )
    } else {
        Rect::default()
    };
    let [body, field] = draw_heading(
        frame,
        area,
        (!top_toolbar).then_some(heading),
        &prompt,
        query,
        editing,
        MIN_ROWS_WITH_FEED_CONTROLS,
    );
    hits.papers.field = field;
    if discovery.input.is_none() {
        draw_clear_query(frame, field, discovery, hits);
    }

    let has_findings_room = discovery.findings.is_none()
        || body.width >= MIN_FINDINGS_COLUMNS
        || body.height >= MIN_COMPACT_FINDINGS_ROWS_WITH_FILTERS;
    let controls_fit = discovery.input.is_none()
        && body.height >= MIN_ROWS_WITH_FEED_CONTROLS
        && has_findings_room
        && controls_width <= usize::from(body.width);
    let body = if controls_fit {
        draw_feed_controls(frame, body, feed, date, &mut hits.papers)
    } else {
        body
    };

    ResultsHeader {
        body,
        editing,
        wrapped_scope,
        has_findings_room,
        top_toolbar,
        fallback_position,
    }
}

fn draw_loading_papers(frame: &mut Frame, area: Rect, loading: &PdfLoading) {
    if area.is_empty() {
        return;
    }

    let glyph = loading.text_glyph(Surface::Discover, area);
    let line = Line::from(vec![
        Span::styled(glyph, Style::new().fg(theme::ACCENT)),
        Span::styled(" Loading papers…", theme::muted()),
    ]);
    frame.render_widget(Paragraph::new(line).wrap(Wrap { trim: true }), area);
}

fn draw_clear_query(frame: &mut Frame, field: Rect, discovery: &Discovery, hits: &mut HitAreas) {
    if discovery.text.is_empty() || field.is_empty() {
        return;
    }

    let clear = feed_control(Some("x"), "Clear");
    let width = clear.width() as u16;
    if field.width >= width + MIN_DRAFT_COLUMNS {
        hits.clear_query = Rect::new(field.right() - width, field.y, width, 1);
        hits.papers.field.width -= width;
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

fn draw_heading(
    frame: &mut Frame,
    area: Rect,
    title: Option<Line<'_>>,
    prompt: &str,
    value: &str,
    editing: bool,
    min_body_rows: u16,
) -> [Rect; 2] {
    let heading_rows = u16::from(title.is_some());
    let input_rows = if editing && area.height >= MIN_BORDERED_FIELD_PANEL_ROWS {
        3
    } else {
        u16::from(editing || (!value.is_empty() && area.height >= 6))
    };
    let gap = u16::from(title.is_some() && area.height > heading_rows + input_rows + min_body_rows);
    let [heading, _, input, body] = Layout::vertical([
        Constraint::Length(heading_rows),
        Constraint::Length(gap),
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

    [body, input]
}

fn search_prompt(
    discovery: &Discovery,
    area: Rect,
) -> (Cow<'static, str>, Option<Cow<'static, str>>) {
    let scope = scope_label(discovery);
    let prompt = format!("Query [{scope}]");
    let field_width = if area.height >= MIN_BORDERED_FIELD_PANEL_ROWS {
        area.width.saturating_sub(2 * (1 + FIELD_PADDING_COLUMNS))
    } else {
        area.width
    };
    let available = usize::from(field_width.saturating_sub(MIN_DRAFT_COLUMNS));
    let fits = |label: &str| Span::raw(label).width() + PROMPT_GAP.len() <= available;

    if fits(&prompt) {
        (Cow::Owned(prompt), None)
    } else if fits(&scope) || area.height < MIN_WRAPPED_SEARCH_SCOPE_PANEL_ROWS {
        (scope, None)
    } else {
        (Cow::Borrowed("Query"), Some(scope))
    }
}

fn draw_input(frame: &mut Frame, area: Rect, prompt: &str, value: &str, editing: bool) {
    if area.height >= 3 {
        // Match the bordered Texo form field while retaining Discover's inline scope.
        let field = Block::bordered()
            .style(theme::dialog().bg(theme::SELECTION))
            .border_style(theme::dialog_title())
            .padding(Padding::horizontal(FIELD_PADDING_COLUMNS));
        let content = field.inner(area);
        frame.render_widget(field, area);
        draw_input_line(frame, content, prompt, value, editing);
    } else {
        draw_input_line(frame, area, prompt, value, editing);
    }
}

// Discover has an append-only draft. Match the Texo field styles without a second input model.
fn draw_input_line(frame: &mut Frame, area: Rect, prompt: &str, value: &str, editing: bool) {
    if area.is_empty() {
        return;
    }

    let prompt_width = usize::from(area.width.saturating_sub(MIN_DRAFT_COLUMNS));
    let label = truncate(&format!("{prompt}{PROMPT_GAP}"), prompt_width);
    let label = Span::styled(label, theme::muted());
    let [label_area, draft] = Layout::horizontal([
        Constraint::Length(label.width() as u16),
        Constraint::Fill(1),
    ])
    .areas(area);
    let style = if editing {
        theme::dialog().bg(theme::SELECTION)
    } else {
        theme::muted()
    };
    frame.render_widget(Block::default().style(style), area);
    frame.render_widget(label, label_area);

    let line = Line::styled(value, style);
    let length = u16::try_from(line.width()).unwrap_or(u16::MAX);
    let last_column = draft.width.saturating_sub(1);
    let offset = if editing {
        length.saturating_sub(last_column)
    } else {
        0
    };

    frame.render_widget(Paragraph::new(line).scroll((0, offset)), draft);
    if editing && !draft.is_empty() {
        let caret = Rect::new(draft.x + length.min(last_column), draft.y, 1, 1);
        frame.render_widget(
            Block::default().style(Style::new().bg(theme::ACCENT)),
            caret,
        );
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
    let feed = feed_control(feed_key, feed_label);
    let date = feed_control(Some("d"), &discovery.publication_window.label());

    [feed, date]
}

fn draw_feed_controls(
    frame: &mut Frame,
    area: Rect,
    feed: Line<'_>,
    date: Line<'_>,
    panel: &mut Panel,
) -> Rect {
    let [toolbar, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    panel.feed = Rect::new(toolbar.x, toolbar.y, feed.width() as u16, 1);
    panel.date = Rect::new(
        panel.feed.right() + FEED_CONTROL_GAP,
        toolbar.y,
        date.width() as u16,
        1,
    );
    frame.render_widget(feed, panel.feed);
    frame.render_widget(date, panel.date);

    body
}

fn feed_control(key: Option<&str>, label: &str) -> Line<'static> {
    let mut control = Line::default();
    if let Some(key) = key {
        control.push_span(theme::keycap(key));
    }

    control.push_span(Span::styled(format!(" {label} "), theme::title(false)));
    control
}

fn scope_label(discovery: &Discovery) -> Cow<'static, str> {
    discovery.subject.map_or_else(
        || Cow::Borrowed("All arXiv"),
        |index| discovery.tree.subject_label(index),
    )
}

fn scope_line(discovery: &Discovery, announcements: bool) -> Line<'static> {
    let scope = scope_label(discovery);
    let heading_style = theme::title(true);
    let heading = Span::styled(scope, heading_style);
    let ranking = match discovery.feed {
        Feed::Recent => None,
        Feed::Popular => Some("Hugging Face monthly picks by votes (max 100)"),
        Feed::Hot => Some("Hugging Face weekly picks by votes/day (max 100)"),
    };
    let source = if announcements {
        Some(ANNOUNCEMENTS_SOURCE)
    } else {
        ranking
    };
    if let Some(source) = source {
        Line::from(vec![heading, Span::raw(format!(" / {source}"))])
    } else {
        Line::from(heading)
    }
}

fn scope_text_paragraph(line: Line<'static>) -> Paragraph<'static> {
    Paragraph::new(line)
        .style(theme::muted())
        .wrap(Wrap { trim: true })
}

fn draw_papers(
    frame: &mut Frame,
    area: Rect,
    discovery: &Discovery,
    papers: &[Paper],
    hits: &mut HitAreas,
    preview: PaperPreviewLayout,
    focused: bool,
) -> Option<[Rect; 2]> {
    if area.is_empty() {
        return None;
    }

    let paper = discovery.selected_paper()?;
    let (list, thumbnail) = if let Some(findings) = &discovery.findings {
        let [list, reply] = findings_layout(frame, area);
        hits.findings.draw(frame, reply, findings);
        (list, None)
    } else {
        let abstract_scroll = hits.preview_abstract(&paper.id);
        draw_paper_layout(frame, area, paper, preview, abstract_scroll)
    };

    let gap = u16::from(list.height >= MIN_SPACED_LIST_ROWS);
    let title_limit = if thumbnail.is_some() {
        LIST_TITLE_ROWS_WITH_DETAILS
    } else {
        LIST_TITLE_ROWS
    };

    let items = |area| {
        papers
            .iter()
            .enumerate()
            .map(|(index, paper)| {
                let selected = index == discovery.result_cursor;
                Choice::new(
                    index,
                    paper_item(paper, area, gap, title_limit, selected, focused),
                    gap,
                )
            })
            .collect()
    };

    draw_choices(
        frame,
        list,
        items,
        Some(discovery.result_cursor),
        Pane::Papers,
        &mut hits.papers,
        focused,
    );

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
            area.width >= MIN_INLINE_PREVIEW_COLUMNS && area.height >= COMPACT_PREVIEW_ROWS;

        // Give the abstract up to a quarter of the body when the page still fits beside the list.
        let excerpt_rows = (area.height / 4).clamp(MIN_EXCERPT_ROWS, MAX_EXCERPT_ROWS);
        let fits_excerpt = area.height >= MIN_PREVIEW_BODY_ROWS
            && (!thumbnail || area.height >= COMPACT_PREVIEW_ROWS + excerpt_rows);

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
                    COMPACT_PREVIEW_ROWS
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
) -> (Rect, Option<[Rect; 2]>) {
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
    let [image, caption, _] = Layout::vertical([
        Constraint::Length(MAX_THUMBNAIL_ROWS),
        Constraint::Length(THUMBNAIL_CAPTION_ROWS),
        Constraint::Fill(1),
    ])
    .areas(preview);

    (list, Some([image, caption]))
}

pub(in crate::workspace) fn draw_paper_details(
    frame: &mut Frame,
    area: Rect,
    paper: &Paper,
    abstract_scroll: &mut ListScroll,
) -> [Rect; 2] {
    let title = wrapped_excerpt(
        &render_prose(&paper.title),
        usize::from(area.width),
        MAX_DETAILS_TITLE_ROWS,
    );
    let heading_rows = 1;
    let heading_gap = 1;
    let title_rows = title.len() as u16;
    let text_rows = heading_rows + heading_gap + THUMBNAIL_CAPTION_ROWS + title_rows;
    let base_image_rows = (area.height / 2).min(MAX_THUMBNAIL_ROWS);
    let image_rows = area
        .height
        .saturating_sub(text_rows + MIN_DETAILS_ABSTRACT_ROWS)
        .min(MAX_DETAILS_THUMBNAIL_ROWS)
        .max(base_image_rows);
    // Spend the row on the abstract when the larger page uses the remaining space.
    let caption_gap = u16::from(area.height > text_rows + image_rows + MIN_DETAILS_ABSTRACT_ROWS);
    let [heading, _, image, caption, _, title_area, abstract_area] = Layout::vertical([
        Constraint::Length(heading_rows),
        Constraint::Length(heading_gap),
        Constraint::Length(image_rows),
        Constraint::Length(THUMBNAIL_CAPTION_ROWS),
        Constraint::Length(caption_gap),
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

    [image, caption]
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

    let visible = panel.scroll.visible(&rows, cursor);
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
            let gap_start = choice.lines.len().saturating_sub(usize::from(choice.gap));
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
    ListRows::new(choices.iter().map(|choice| choice.lines.len()), height).with_clipped_records()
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
        let mut metadata = paper_metadata(paper, width);
        metadata.spans.insert(0, prefix);
        lines.push(metadata);
    }

    if gap > 0 {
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

fn paper_metadata(paper: &Paper, width: usize) -> Line<'static> {
    let date = paper
        .published_at
        .map(|published| published.date().to_string());
    paper_metadata_line(paper, None, date, "Unknown author", width)
}

pub(in crate::workspace) fn paper_metadata_line(
    paper: &Paper,
    subject: Option<&str>,
    date: Option<String>,
    unavailable: &str,
    width: usize,
) -> Line<'static> {
    let mut spans = Vec::new();
    let date = date.filter(|date| date.len() <= width);
    let date_width = date.as_ref().map_or(0, String::len);
    let leading_columns = width - date_width;
    let mut columns = leading_columns;
    if date.is_some() {
        columns = columns.saturating_sub(PAPER_METADATA_GAP);
    }

    if let Some(subject) = subject {
        let code = truncate(subject, columns);
        let code_width = Span::raw(&code).width();
        spans.push(Span::styled(code, Style::new().fg(theme::ACCENT)));
        columns -= code_width;
        if columns > PAPER_METADATA_GAP {
            spans.push(Span::raw(" ".repeat(PAPER_METADATA_GAP)));
            columns -= PAPER_METADATA_GAP;
        } else {
            columns = 0;
        }
    }

    let authors = author_label(paper, unavailable);
    let color = if paper.authors.is_empty() {
        theme::REFERENCE_TEXT
    } else {
        theme::ACCENT
    };
    spans.push(Span::styled(
        truncate(&authors, columns),
        Style::new().fg(color),
    ));

    if let Some(date) = date {
        let used: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::raw(" ".repeat(leading_columns - used)));
        spans.push(Span::styled(date, Style::new().fg(theme::METADATA)));
    }

    Line::from(spans)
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
        ("Abstract", &paper.summary)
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

fn draw_abstract(frame: &mut Frame, mut area: Rect, paper: &Paper, scroll: u16) -> (u16, Rect) {
    if area.is_empty() {
        return (scroll, area);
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
    let scroll = scroll.min(u16::try_from(last_line).unwrap_or(u16::MAX));
    frame.render_widget(abstract_text.scroll((scroll, 0)), body);

    (scroll, body)
}

type Binding = (&'static str, &'static str);

const ABSTRACT_HINT: Binding = ("a", "Abstract");
const OPEN_HINT: Binding = ("Enter", "Open");
const BROWSE_HINT: Binding = ("j/k", "Browse");
const CATEGORY_LIST_HINT: Binding = ("v", "Lists");
const COMPACT_HELP_WIDTH: usize = 56;

pub(in crate::workspace) fn help_area(
    area: Rect,
    discovery: &Discovery,
    framed: bool,
    show_feedback: bool,
) -> Rect {
    let pane = discovery.visible_pane();
    let layout = FormLayout::new(area, pane, framed);
    let [subjects, papers] = layout.content_areas(pane);
    let split = !subjects.is_empty() && !papers.is_empty();
    let help = layout.help_area();
    if show_feedback {
        return help;
    }

    let used = help_line(discovery, layout.help_width(), split).width() as u16;
    let gap = 2;
    let offset = (used + gap).min(help.width);

    Rect::new(help.x + offset, help.y, help.width - offset, help.height)
}

fn help_line(discovery: &Discovery, width: usize, split: bool) -> Line<'static> {
    if discovery.abstract_scroll.get().is_some() {
        return fit_shortcuts(&[("Esc", "Papers"), ("j/k", "Scroll")], &[], width);
    }
    if discovery.input.is_some() {
        return fit_shortcuts(
            &[("Enter", "Apply"), ("Esc", "Back")],
            &[("Ctrl+U", "Clear")],
            width,
        );
    }

    let pane = discovery.pane;
    let has_selected_paper = discovery.selected_paper().is_some();
    let dismiss = if discovery.findings_pending() {
        Some(("Esc", "Stop"))
    } else if discovery.findings.is_some() {
        Some(("Esc", "Back"))
    } else {
        None
    };

    // Both panes are labeled in the split view. Keep room for actions on a selected paper.
    let tab = if split && pane == Pane::Papers && has_selected_paper {
        ("Tab", "Focus")
    } else {
        ("Tab", pane.other().label())
    };
    let mut primary = Vec::new();
    if discovery.can_retry() {
        primary.push(("r", "Retry"));
    }

    let mut secondary = Vec::new();
    match pane {
        Pane::Categories => {
            primary.push(tab);
            if discovery.tree.cursor.is_some() {
                primary.push(("Enter", "Choose"));
            }

            if let Some(index) = discovery.subject_for_follow_shortcut() {
                let action = if discovery.tree.is_favorite(index) {
                    "Unfollow"
                } else {
                    "Follow"
                };
                secondary.push(("s", action));
            }

            primary.extend(dismiss);
            secondary.push(CATEGORY_LIST_HINT);
            let full_actions: Vec<_> = primary.iter().chain(&secondary).copied().collect();
            if compact_shortcuts(&full_actions, true).width() > width {
                return fit_shortcuts(&secondary, &[("Tab", ""), ("Enter", "")], width);
            }

            secondary.extend([("f", "Filter"), BROWSE_HINT, ("/", "Search")]);
        }
        Pane::Papers => {
            secondary.push(("/", "Search"));
            if has_selected_paper {
                primary.extend([OPEN_HINT, ABSTRACT_HINT]);
                secondary.push(BROWSE_HINT);
            }

            primary.push(tab);
            primary.extend(dismiss);
            if !discovery.text.is_empty() {
                secondary.push(("x", "Clear query"));
            }
        }
    }

    if width <= COMPACT_HELP_WIDTH {
        if pane == Pane::Papers && has_selected_paper {
            primary.retain(|binding| *binding != tab);
        }
        secondary.truncate(2usize.saturating_sub(primary.len()));
    }
    let line = fit_shortcuts(&primary, &secondary, width);
    if line.width() > width && primary.contains(&ABSTRACT_HINT) {
        return fit_shortcuts(&[OPEN_HINT, ABSTRACT_HINT, ("Tab", "")], &[], width);
    }

    line
}

fn fit_shortcuts(primary: &[Binding], secondary: &[Binding], width: usize) -> Line<'static> {
    let mut bindings = primary.to_vec();
    for binding in secondary {
        bindings.push(*binding);
        let padded_fits = theme::shortcuts(&bindings).width() <= width;
        let compact_fits = compact_shortcuts(&bindings, true).width() <= width;
        if !padded_fits && !compact_fits {
            bindings.pop();
        }
    }

    let line = theme::shortcuts(&bindings);
    if line.width() <= width {
        return line;
    }

    let compact = compact_shortcuts(&bindings, true);
    if compact.width() <= width {
        compact
    } else {
        compact_shortcuts(primary, false)
    }
}

fn compact_shortcuts(bindings: &[Binding], keycaps: bool) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, &(key, action)) in bindings.iter().enumerate() {
        if index > 0 {
            let gap = if keycaps { " " } else { "  " };
            spans.push(Span::raw(gap));
        }

        if keycaps {
            spans.push(theme::keycap(key));
            spans.push(Span::styled(action, theme::muted()));
        } else {
            spans.push(Span::styled(key, Style::new().fg(theme::TEXT).bold()));
            if !action.is_empty() {
                spans.push(Span::styled(format!(" {action}"), theme::muted()));
            }
        }
    }

    Line::from(spans)
}

fn author_label(paper: &Paper, unavailable: &str) -> String {
    match paper.authors.as_slice() {
        [] => unavailable.into(),
        [author] => author.clone(),
        [first, second] => format!("{first}, {second}"),
        [first, ..] => format!("{first} et al."),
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
