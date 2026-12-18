use std::{cell::RefCell, collections::HashSet};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    projects::{ProjectId, Projects},
    scrollbar::{ListPosition, ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::subscription_details,
    theme,
};

use super::{
    PROJECT_QUESTIONS_ENABLED,
    input::{is_list_navigation, move_list_selection},
    library::TITLE as SAVED_LABEL,
    question_routes::visible_open_question_count,
    terminal_icons::ghostty_icons_available,
    text::{project_label, truncate},
    view::below_header,
};

const BROWSE_LABEL: &str = "Browse";
const FOLLOWING_LABEL: &str = "Following";
const PROJECT_PAPERS_LABEL: &str = "Papers";
const ROOT_ICON_COLUMN: usize = 1;
const ROOT_TITLE_COLUMN: usize = 4;
const TREE_BRANCH_COLUMNS: usize = 3;
const DISCLOSURE_COLUMNS: usize = 2;
const GROUP_HEADING_ROWS: u16 = 2;
const GROUP_GAP: u16 = 1;
const BRAND_ROWS: u16 = 2;
const TITLE_ROWS: u16 = 1;
const STANDARD_ENTRY_ROWS: u16 = 2;
const ROOTS: [Entry; 5] = [
    Entry::Leaf(Destination::Saved),
    Entry::Leaf(Destination::ReadingQueue),
    Entry::Leaf(Destination::AllNotes),
    Entry::Leaf(Destination::Browse),
    Entry::Leaf(Destination::Inbox),
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Destination {
    #[default]
    Saved,
    AllNotes,
    ReadingQueue,
    Browse,
    Inbox,
    Followed(&'static str),
    ManageProjects,
    ProjectPapers(ProjectId),
    ProjectQuestions(ProjectId),
    ProjectNotebook(ProjectId),
}

impl Destination {
    pub(super) fn available(self) -> Self {
        match self {
            Self::ProjectQuestions(id) if !PROJECT_QUESTIONS_ENABLED => Self::ProjectPapers(id),
            _ => self,
        }
    }

    pub(super) fn heading(self, mut title: Line<'static>, width: u16) -> Line<'static> {
        let prefix = self.heading_prefix().style(Style::new().fg(theme::ACCENT));

        if title.width() + prefix.width() <= usize::from(width) {
            title.spans.insert(0, prefix);
        }

        title
    }

    pub(super) fn icon(self) -> &'static str {
        SidebarIcons::default().destination(self)
    }

    pub(super) fn heading_prefix(self) -> Span<'static> {
        let glyph = self.icon();
        Span::raw(format!("{glyph} "))
    }
}

pub(super) fn project_heading(
    name: &str,
    separator: &str,
    section: &str,
    width: u16,
    style: Style,
) -> Line<'static> {
    let suffix = format!("{separator}{section}");
    let destination = Destination::ManageProjects;
    let full_title = Line::styled(format!("{name}{suffix}"), style);
    if full_title.width() <= usize::from(width) {
        return destination.heading(full_title, width);
    }

    let available_for_name = usize::from(width).saturating_sub(Span::raw(&suffix).width());
    let prefix_width = destination.heading_prefix().width();
    let name_with_icon = available_for_name.saturating_sub(prefix_width);
    let name_width = if name_with_icon > 1 {
        name_with_icon
    } else {
        available_for_name
    };

    // Keep the section label and show the project name only if some of it fits before the ellipsis.
    let title = if name_width > 1 {
        format!("{}{suffix}", project_label(name, name_width))
    } else {
        truncate(section, usize::from(width))
    };

    destination.heading(Line::styled(title, style), width)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Leaf(Destination),
    Following,
    Project(ProjectId),
}

#[derive(Clone, Copy)]
struct Hit {
    entry: Entry,
    bounds: Rect,
    disclosure: Option<Position>,
}

struct TreeBranch {
    last: bool,
    ancestor_continues: Option<bool>,
}

struct ProjectEntry {
    id: ProjectId,
    name: String,
    papers: usize,
    open_questions: usize,
}

#[derive(Default)]
pub(super) struct Counts {
    pub saved: usize,
    pub up_next: usize,
    pub inbox_unseen_editions: usize,
}

#[derive(Default)]
pub(super) struct Presentation {
    pub counts: Counts,
    pub active: Destination,
    pub focused: bool,
    pub allow_hover: bool,
}

impl Default for Entry {
    fn default() -> Self {
        Self::Leaf(Destination::Saved)
    }
}

struct SidebarIcons {
    saved: &'static str,
    queue: &'static str,
    notes: &'static str,
    browse: &'static str,
    inbox: &'static str,
    following: &'static str,
    projects: &'static str,
}

impl SidebarIcons {
    // Ghostty bundles these monochrome symbols.
    const GHOSTTY: Self = Self {
        saved: "",
        notes: "",
        queue: "",
        browse: "",
        inbox: "",
        following: "󰈈",
        projects: "",
    };

    const PORTABLE: Self = Self {
        saved: "⚑",
        notes: "▤",
        queue: "≡",
        browse: "⚲",
        inbox: "✦",
        following: "◉",
        projects: "⚒",
    };

    fn for_ghostty(available: bool) -> Self {
        if available {
            Self::GHOSTTY
        } else {
            Self::PORTABLE
        }
    }

    fn destination(&self, destination: Destination) -> &'static str {
        match destination {
            Destination::Saved => self.saved,
            Destination::AllNotes => self.notes,
            Destination::ReadingQueue => self.queue,
            Destination::Browse => self.browse,
            Destination::Inbox => self.inbox,
            Destination::Followed(_) => self.following,
            Destination::ManageProjects
            | Destination::ProjectPapers(_)
            | Destination::ProjectQuestions(_)
            | Destination::ProjectNotebook(_) => self.projects,
        }
    }
}

impl Default for SidebarIcons {
    fn default() -> Self {
        Self::for_ghostty(ghostty_icons_available())
    }
}

#[derive(Default)]
pub(super) struct Sidebar {
    icons: SidebarIcons,
    selected: Entry,
    following_open: bool,
    expanded_projects: HashSet<ProjectId>,
    active_projects: Vec<ProjectEntry>,
    hits: RefCell<Vec<Hit>>,
    scroll: RefCell<ListScroll>,
    pointer: Option<Position>,
}

pub(super) enum Action {
    Navigate(Destination),
}

#[derive(Clone, Copy)]
pub(super) struct Origin {
    selected: Entry,
    following_open: bool,
    top: ListPosition,
}

impl Sidebar {
    pub(super) fn inbox_icon(&self) -> &'static str {
        self.icons.inbox
    }

    pub(super) fn update_projects(&mut self, projects: &Projects) {
        self.active_projects = projects
            .records()
            .iter()
            .filter(|project| !project.is_archived())
            .map(|project| ProjectEntry {
                id: project.id(),
                name: project.name().to_owned(),
                papers: project.papers().len(),
                open_questions: visible_open_question_count(project),
            })
            .collect();

        self.active_projects
            .sort_by(|left, right| left.name.cmp(&right.name));
        self.expanded_projects
            .retain(|id| self.active_projects.iter().any(|active| active.id == *id));
    }

    pub(super) fn origin(&self) -> Origin {
        Origin {
            selected: self.selected,
            following_open: self.following_open,
            top: self.scroll.borrow().position(),
        }
    }

    pub(super) fn restore(&mut self, origin: Origin, favorites: &[&'static str]) {
        self.following_open = origin.following_open;
        self.selected = match origin.selected {
            Entry::Leaf(destination) => Entry::Leaf(destination.available()),
            entry => entry,
        };

        let entries = self.entries(favorites);
        self.selected = entries[self.selection_index(&entries)];
        *self.scroll.get_mut() = ListScroll::at(origin.top);
        self.hits.get_mut().clear();
    }

    pub(super) fn saved_selected(&self) -> bool {
        self.selected == Entry::Leaf(Destination::Saved)
    }

    pub(super) fn handle_key(
        &mut self,
        key: KeyCode,
        favorites: &[&'static str],
    ) -> Option<Action> {
        let entries = self.entries(favorites);
        let index = self.selection_index(&entries);
        self.selected = entries[index];
        if is_list_navigation(key)
            || matches!(
                key,
                KeyCode::Enter | KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l')
            )
        {
            self.scroll.get_mut().reveal_selection();
        }

        match key {
            KeyCode::Enter => return self.activate(self.selected, favorites),
            KeyCode::Left | KeyCode::Char('h')
                if matches!(
                    self.selected,
                    Entry::Following | Entry::Leaf(Destination::Followed(_))
                ) =>
            {
                self.following_open = false;
                self.selected = Entry::Following;
            }
            KeyCode::Right | KeyCode::Char('l') if self.selected == Entry::Following => {
                self.following_open = true;
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if let Entry::Project(id)
                | Entry::Leaf(
                    Destination::ProjectPapers(id)
                    | Destination::ProjectQuestions(id)
                    | Destination::ProjectNotebook(id),
                ) = self.selected
                {
                    self.expanded_projects.remove(&id);
                    self.selected = Entry::Project(id);
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Entry::Project(id) = self.selected {
                    self.expanded_projects.insert(id);
                }
            }
            _ => {
                let next =
                    move_list_selection(key, index, entries.len(), self.hits.get_mut().len());
                self.selected = entries[next];
            }
        }

        None
    }

    pub(super) fn click(&mut self, point: Position, favorites: &[&'static str]) -> Option<Action> {
        let &Hit {
            entry, disclosure, ..
        } = self
            .hits
            .get_mut()
            .iter()
            .find(|hit| hit.bounds.contains(point))?;

        self.scroll.get_mut().reveal_selection();
        if let Entry::Project(id) = entry
            && disclosure == Some(point)
        {
            self.selected = entry;
            if !self.expanded_projects.remove(&id) {
                self.expanded_projects.insert(id);
            }
            return None;
        }

        self.activate(entry, favorites)
    }

    fn activate(&mut self, entry: Entry, favorites: &[&'static str]) -> Option<Action> {
        self.selected = entry;
        match entry {
            Entry::Following => {
                self.following_open = !self.following_open;
                None
            }
            Entry::Leaf(Destination::Followed(code)) if !favorites.contains(&code) => None,
            Entry::Leaf(destination) => Some(Action::Navigate(destination)),
            Entry::Project(id) => Some(Action::Navigate(Destination::ProjectPapers(id))),
        }
    }

    pub(super) fn cancel_scroll_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn hover(&mut self, point: Option<Position>) -> bool {
        let hits = self.hits.get_mut();
        let entry_at = |position: Position| {
            hits.iter()
                .find(|hit| hit.bounds.contains(position))
                .map(|hit| hit.entry)
        };
        let previous = self.pointer.and_then(entry_at);
        self.pointer = point;

        previous != point.and_then(entry_at)
    }

    pub(super) fn wheel(&mut self, mouse: MouseEvent) -> bool {
        self.scroll.get_mut().wheel(mouse)
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent, favorites: &[&'static str]) -> bool {
        if self.wheel(mouse) {
            return true;
        }
        match self.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(window)) => {
                let entries = self.entries(favorites);
                let index = clamp_selection(self.selection_index(&entries), &window);
                self.selected = entries.get(index).copied().unwrap_or(Entry::Following);
            }
            Some(Scroll::Consumed) => {}
            None => return false,
        }

        true
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        favorites: &[&'static str],
        presentation: Presentation,
    ) {
        let mut scroll = self.scroll.borrow_mut();
        let mut hits = self.hits.borrow_mut();
        hits.clear();

        if area.is_empty() {
            scroll.clear_geometry();
            scroll.cancel_drag();
            return;
        }

        let root_rows = ROOTS.iter().map(|entry| entry.height()).sum::<u16>();
        let manage_rows = Entry::Leaf(Destination::ManageProjects).height();
        let group_heading_rows = GROUP_HEADING_ROWS * 3 + GROUP_GAP * 2;

        // If Following is available, leave room for its first child to appear.
        let following_rows = favorites.first().map_or(0, |&code| {
            Entry::Following.height() + Entry::Leaf(Destination::Followed(code)).height()
        });
        let grouped_height = group_heading_rows + root_rows + manage_rows + following_rows;
        // Keep the first project reachable before spending two rows on branding.
        let project_rows = self
            .active_projects
            .first()
            .map_or(0, |_| STANDARD_ENTRY_ROWS);
        let content = draw_brand(frame, area, grouped_height + project_rows);
        let entries = self.entries(favorites);
        let selected = self.selection_index(&entries);

        let show_sections = content.height >= grouped_height;
        let heading = |entry| section_heading(entry, show_sections);
        let rows = ListRows::new(
            entries.iter().map(|&entry| {
                let entry_rows = entry.height().min(content.height);
                usize::from(entry_rows + heading(entry).map_or(0, |(_, rows)| rows))
            }),
            content.height,
        )
        .with_clipped_records();
        let body = rows.body(content);
        let window = scroll.visible(&rows, Some(selected));
        for index in window.clone() {
            let entry = entries[index];
            let (record_area, visible) = scroll.clip_record(&rows, body, window.start, index);
            let section = heading(entry);
            let heading_rows = section.map_or(0, |(_, rows)| usize::from(rows));
            if let Some((label, rows)) = section {
                let title_line = usize::from(rows - GROUP_HEADING_ROWS);
                if visible.contains(&title_line) {
                    let title = Rect::new(
                        body.x,
                        record_area.y + (title_line - visible.start) as u16,
                        body.width,
                        1,
                    );
                    frame.render_widget(Line::styled(label, theme::muted().bold()), title);
                }
            }

            if visible.end <= heading_rows {
                continue;
            }

            let first_visible_line = visible.start.max(heading_rows);
            let bounds = Rect::new(
                body.x,
                record_area.y + (first_visible_line - visible.start) as u16,
                body.width,
                (visible.end - first_visible_line) as u16,
            );
            let first_entry_line = first_visible_line - heading_rows;
            let active = match entry {
                Entry::Project(id) => {
                    matches!(
                        presentation.active,
                        Destination::ProjectPapers(active)
                            | Destination::ProjectQuestions(active)
                            | Destination::ProjectNotebook(active)
                            if id == active
                    ) && !self.expanded_projects.contains(&id)
                }
                entry => entry == Entry::Leaf(presentation.active),
            };
            let selected = index == selected && presentation.focused;
            let hovered = presentation.allow_hover
                && self.pointer.is_some_and(|point| bounds.contains(point));
            let width = usize::from(bounds.width);
            let expander = entry.disclosure(self, width);
            let lines = entry.lines(width, &presentation.counts, self, favorites);
            let disclosure = if first_entry_line == 0 {
                expander.map(|glyph| (Position::new(bounds.right() - 1, bounds.y), glyph))
            } else {
                None
            };
            hits.push(Hit {
                entry,
                bounds,
                disclosure: disclosure.map(|(point, _)| point),
            });

            let visible_lines = lines
                .into_iter()
                .skip(first_entry_line)
                .take(usize::from(bounds.height))
                .collect::<Vec<_>>();

            let style = entry_style(entry, selected, active, hovered);
            let marker_column = entry.marker_column(bounds, area.x);
            if let Some(color) = style.bg {
                let tint_start = marker_column.max(bounds.x);
                let tint = Rect::new(
                    tint_start,
                    bounds.y,
                    bounds.right() - tint_start,
                    bounds.height,
                );
                frame.buffer_mut().set_style(tint, Style::new().bg(color));
            }

            // The paragraph spans the guides to the left of the tint.
            let text_style = Style { bg: None, ..style };
            frame.render_widget(Paragraph::new(visible_lines).style(text_style), bounds);
            if selected || active {
                draw_selection_rail(frame, bounds, marker_column, selected);
            }
            if let Some((point, glyph)) = disclosure {
                let control = Rect::new(point.x, point.y, 1, 1);
                frame.render_widget(Line::styled(glyph, style), control);
            }
        }

        // Herdr keeps the navigation thumb thin, even while the sidebar has focus.
        scroll.draw(frame, content, rows, window.start, false);
    }

    fn entries(&self, favorites: &[&'static str]) -> Vec<Entry> {
        let mut entries = ROOTS.to_vec();
        if !favorites.is_empty() {
            entries.push(Entry::Following);
        }
        if self.following_open {
            entries.extend(
                favorites
                    .iter()
                    .map(|&code| Entry::Leaf(Destination::Followed(code))),
            );
        }

        entries.push(Entry::Leaf(Destination::ManageProjects));
        for project in &self.active_projects {
            let id = project.id;
            entries.push(Entry::Project(id));
            if self.expanded_projects.contains(&id) {
                entries.push(Entry::Leaf(Destination::ProjectPapers(id)));
                if PROJECT_QUESTIONS_ENABLED {
                    entries.push(Entry::Leaf(Destination::ProjectQuestions(id)));
                }
                entries.push(Entry::Leaf(Destination::ProjectNotebook(id)));
            }
        }

        entries
    }

    fn selection_index(&self, entries: &[Entry]) -> usize {
        entries
            .iter()
            .position(|&entry| entry == self.selected)
            .unwrap_or_else(|| {
                entries
                    .iter()
                    .position(|entry| *entry == Entry::Leaf(Destination::Browse))
                    .unwrap_or_default()
            })
    }

    fn is_last_project(&self, id: ProjectId) -> bool {
        self.active_projects
            .last()
            .is_some_and(|last| last.id == id)
    }
}

impl Entry {
    fn height(self) -> u16 {
        match self {
            Self::Leaf(
                Destination::ProjectPapers(_)
                | Destination::ProjectQuestions(_)
                | Destination::ProjectNotebook(_),
            ) => TITLE_ROWS,
            _ => STANDARD_ENTRY_ROWS,
        }
    }

    fn marker_column(self, bounds: Rect, sidebar_left: u16) -> u16 {
        // Leave the parent guides intact and use the space before this entry's branch.
        let indent = match self {
            Self::Leaf(
                Destination::ProjectPapers(_)
                | Destination::ProjectQuestions(_)
                | Destination::ProjectNotebook(_),
            ) => ROOT_TITLE_COLUMN + TREE_BRANCH_COLUMNS - 1,
            Self::Project(_) | Self::Leaf(Destination::Followed(_)) => ROOT_TITLE_COLUMN - 1,
            _ => 0,
        };

        if bounds.width == 1 {
            // Keep the only content cell available for text.
            return bounds.x.saturating_sub(1).max(sidebar_left);
        }

        if indent >= usize::from(bounds.width) {
            // The viewport ends in the guides before reaching the entry's indentation.
            return bounds.x;
        }

        bounds.x + indent as u16
    }

    fn disclosure(self, sidebar: &Sidebar, width: usize) -> Option<&'static str> {
        let following_min_width = ROOT_TITLE_COLUMN + FOLLOWING_LABEL.len() + DISCLOSURE_COLUMNS;
        let project_guide_end = ROOT_TITLE_COLUMN + TREE_BRANCH_COLUMNS;

        let open = match self {
            // Both rows remain toggle targets when there is only room for the label.
            Self::Following if width >= following_min_width => sidebar.following_open,
            Self::Project(id) if width > project_guide_end => {
                sidebar.expanded_projects.contains(&id)
            }
            _ => return None,
        };

        Some(if open { "▾" } else { "▸" })
    }

    fn lines(
        self,
        width: usize,
        counts: &Counts,
        sidebar: &Sidebar,
        favorites: &[&'static str],
    ) -> [Line<'static>; 2] {
        let secondary = Style::new()
            .fg(theme::METADATA)
            .remove_modifier(Modifier::BOLD);

        match self {
            Self::Leaf(Destination::Saved) => destination_lines(
                width,
                sidebar.icons.destination(Destination::Saved),
                SAVED_LABEL,
                Some(&paper_count(counts.saved)),
                secondary,
            ),
            Self::Leaf(Destination::ReadingQueue) => destination_lines(
                width,
                sidebar.icons.destination(Destination::ReadingQueue),
                super::queue::TITLE,
                Some(&format!("{} to read", counts.up_next)),
                secondary,
            ),
            Self::Leaf(Destination::AllNotes) => destination_lines(
                width,
                sidebar.icons.destination(Destination::AllNotes),
                super::all_notes::TITLE,
                None,
                secondary,
            ),
            Self::Leaf(Destination::Browse) => destination_lines(
                width,
                sidebar.icons.destination(Destination::Browse),
                BROWSE_LABEL,
                None,
                secondary,
            ),
            Self::Following => {
                let count = favorites.len();
                let unit = if count == 1 { "subject" } else { "subjects" };
                destination_lines(
                    width,
                    sidebar.icons.following,
                    FOLLOWING_LABEL,
                    Some(&format!("{count} {unit}")),
                    secondary,
                )
            }
            Self::Leaf(Destination::Inbox) => {
                let count = counts.inbox_unseen_editions;
                let badge = match count {
                    0 => None,
                    1 => Some("1 new edition".into()),
                    _ => Some(format!("{count} new editions")),
                };

                destination_lines(
                    width,
                    sidebar.icons.destination(Destination::Inbox),
                    super::inbox::view::TITLE,
                    badge.as_deref(),
                    theme::attention(count > 0).remove_modifier(Modifier::BOLD),
                )
            }
            Self::Leaf(Destination::ManageProjects) => {
                let count = sidebar.active_projects.len();
                let unit = if count == 1 { "project" } else { "projects" };
                destination_lines(
                    width,
                    sidebar.icons.destination(Destination::ManageProjects),
                    "Manage projects",
                    Some(&format!("{count} {unit}")),
                    secondary,
                )
            }
            Self::Project(id) => {
                let project = sidebar
                    .active_projects
                    .iter()
                    .find(|project| project.id == id);
                let (name, papers) = project.map_or(("Project", 0), |project| {
                    (project.name.as_str(), project.papers)
                });
                TreeBranch::sibling(sidebar.is_last_project(id)).lines(
                    width,
                    name,
                    &paper_count(papers),
                    DISCLOSURE_COLUMNS,
                    secondary,
                )
            }
            Self::Leaf(Destination::ProjectPapers(id)) => {
                let branch = TreeBranch::project_child(sidebar, id, false);
                [
                    branch.title_line(width, PROJECT_PAPERS_LABEL, None),
                    Line::default(),
                ]
            }
            Self::Leaf(Destination::ProjectQuestions(id)) => {
                let count = sidebar
                    .active_projects
                    .iter()
                    .find(|project| project.id == id)
                    .map_or(0, |project| project.open_questions);
                let count = Span::styled(format!("  {count}"), secondary);
                let branch = TreeBranch::project_child(sidebar, id, false);
                [
                    branch.title_line(width, "Open questions", Some(count)),
                    Line::default(),
                ]
            }
            Self::Leaf(Destination::ProjectNotebook(id)) => {
                let branch = TreeBranch::project_child(sidebar, id, true);
                [branch.title_line(width, "Notebook", None), Line::default()]
            }
            Self::Leaf(Destination::Followed(code)) => {
                let (subtitle, label) = subscription_details(code);
                let code_style = secondary.fg(theme::ACCENT);
                TreeBranch::sibling(favorites.last() == Some(&code))
                    .lines(width, &label, subtitle, 0, code_style)
            }
        }
    }
}

impl TreeBranch {
    fn project_child(sidebar: &Sidebar, id: ProjectId, last: bool) -> Self {
        Self {
            last,
            ancestor_continues: Some(!sidebar.is_last_project(id)),
        }
    }

    fn sibling(last: bool) -> Self {
        Self {
            last,
            ancestor_continues: None,
        }
    }

    fn lines(
        &self,
        width: usize,
        title: &str,
        subtitle: &str,
        trailing_columns: usize,
        secondary: Style,
    ) -> [Line<'static>; 2] {
        let title = self.title_line(width.saturating_sub(trailing_columns), title, None);
        let mut continuation = self.prefix(false);
        if Span::raw(&continuation).width() + Span::raw(subtitle).width() > width {
            // Reclaim the extra branch padding before shortening a subject code or count.
            let compact_column = ROOT_TITLE_COLUMN + 2;
            continuation = format!("{:<compact_column$}", continuation.trim_end());
        }

        let label_width = width.saturating_sub(Span::raw(&continuation).width());
        let subtitle = truncate(subtitle, label_width);

        [
            title,
            Line::from(vec![
                Span::styled(continuation, guide_style()),
                Span::styled(subtitle, secondary),
            ]),
        ]
    }

    fn title_line(
        &self,
        width: usize,
        title: &str,
        trailing: Option<Span<'static>>,
    ) -> Line<'static> {
        let prefix = Span::styled(self.prefix(true), guide_style());
        let label_width = width.saturating_sub(prefix.width());
        let Some(count) = trailing.filter(|count| count.width() < label_width) else {
            let title = truncate(title, label_width);
            return Line::from(vec![prefix, Span::raw(title)]);
        };

        let title = truncate(title, label_width - count.width());
        Line::from(vec![prefix, Span::raw(title), count])
    }

    fn prefix(&self, title_line: bool) -> String {
        // Each guide starts in the column occupied by its parent's title.
        let mut prefix = " ".repeat(ROOT_TITLE_COLUMN);
        if let Some(ancestor_continues) = self.ancestor_continues {
            let rail = if ancestor_continues { "│" } else { "" };
            prefix.push_str(&format!("{rail:<TREE_BRANCH_COLUMNS$}"));
        }

        let branch = tree_branch(title_line, self.last);
        format!("{prefix}{branch:<TREE_BRANCH_COLUMNS$}")
    }
}

pub(super) fn paper_count(count: usize) -> String {
    let unit = if count == 1 { "paper" } else { "papers" };
    format!("{count} {unit}")
}

fn destination_lines(
    width: usize,
    icon: &'static str,
    title: &str,
    subtitle: Option<&str>,
    secondary: Style,
) -> [Line<'static>; 2] {
    if width <= ROOT_ICON_COLUMN + 1 {
        let padding = usize::from(width > 1);
        let label_width = width.saturating_sub(padding);
        let title = title.chars().take(label_width).collect::<String>();
        let subtitle = subtitle.map_or_else(Line::default, |subtitle| {
            let subtitle = truncate(subtitle, label_width);
            Line::styled(format!("{:padding$}{subtitle}", ""), secondary)
        });

        return [Line::raw(format!("{:padding$}{title}", "")), subtitle];
    }

    let label_width = width.saturating_sub(ROOT_TITLE_COLUMN);
    let title = truncate(title, label_width);
    let subtitle = subtitle.map_or_else(Line::default, |subtitle| {
        let subtitle = truncate(subtitle, label_width);
        Line::styled(format!("{:ROOT_TITLE_COLUMN$}{subtitle}", ""), secondary)
    });
    let icon_gap = ROOT_TITLE_COLUMN - ROOT_ICON_COLUMN - 1;

    [
        Line::from(vec![
            Span::raw(" ".repeat(ROOT_ICON_COLUMN)),
            Span::styled(icon, Style::new().fg(theme::ACCENT).bold()),
            Span::raw(format!("{:icon_gap$}{title}", "")),
        ]),
        subtitle,
    ]
}

fn section_heading(entry: Entry, visible: bool) -> Option<(&'static str, u16)> {
    if !visible {
        return None;
    }

    match entry {
        Entry::Leaf(Destination::Saved) => Some((" LIBRARY", GROUP_HEADING_ROWS)),
        Entry::Leaf(Destination::Browse) => Some((" DISCOVER", GROUP_HEADING_ROWS + GROUP_GAP)),
        Entry::Leaf(Destination::ManageProjects) => {
            Some((" PROJECTS", GROUP_HEADING_ROWS + GROUP_GAP))
        }
        _ => None,
    }
}

fn draw_brand(frame: &mut Frame, mut area: Rect, grouped_height: u16) -> Rect {
    if area.width > 1 {
        area.x += 1;
        area.width -= 1;
    }
    if area.width > 1 {
        area.width -= 1;
    }
    if area.height >= BRAND_ROWS + grouped_height {
        let brand_style = theme::title(true).fg(theme::ACCENT);
        frame.render_widget(Line::styled(" didakt", brand_style), area);
        return below_header(area, BRAND_ROWS);
    }

    area
}

fn draw_selection_rail(frame: &mut Frame, bounds: Rect, column: u16, focused: bool) {
    if bounds.width == 1 && column == bounds.x {
        return;
    }

    let style = theme::focus_rail(focused);
    for row in bounds.y..bounds.bottom() {
        frame.buffer_mut()[(column, row)]
            .set_symbol("▏")
            .set_style(style);
    }
}

fn entry_style(entry: Entry, selected: bool, active: bool, hovered: bool) -> Style {
    let title = theme::title(selected);

    if entry != Entry::Following && (selected || active) {
        title.bg(theme::SELECTION)
    } else if hovered {
        title.bg(theme::DIVIDER)
    } else {
        title
    }
}

pub(super) fn tree_branch(title_line: bool, last: bool) -> &'static str {
    match (title_line, last) {
        (true, true) => "└─",
        (true, false) => "├─",
        (false, true) => "",
        (false, false) => "│",
    }
}

pub(super) fn guide_style() -> Style {
    theme::muted().remove_modifier(Modifier::BOLD)
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

    use super::*;

    const FAVORITES: &[&str] = &["astro-ph.IM", "cs.CL"];

    #[test]
    fn brand_uses_bold_accent_text() {
        let buffer = draw(&Sidebar::default(), 24, 28, &[]);

        for (offset, letter) in "didakt".chars().enumerate() {
            let cell = &buffer[(2 + offset as u16, 0)];
            assert_eq!(cell.symbol(), letter.to_string());
            assert_eq!(cell.fg, theme::ACCENT);
            assert!(cell.modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn browse_uses_two_rows_as_one_item() {
        let mut sidebar = Sidebar::default();
        draw(&sidebar, 24, 28, &[]);

        let entry = Entry::Leaf(Destination::Browse);
        let browse = bounds(&sidebar, entry);
        assert_eq!(browse.height, 2);

        let title = Position::new(browse.right() - 1, browse.y);
        let blank = Position::new(title.x, title.y + 1);
        assert!(sidebar.hover(Some(blank)));
        assert!(!sidebar.hover(Some(title)));

        let hovered = draw(&sidebar, 24, 28, &[]);
        assert_eq!(hovered[title].bg, theme::DIVIDER);
        assert_eq!(hovered[blank].bg, theme::DIVIDER);
        for x in browse.x..browse.right() {
            assert_eq!(hovered[(x, blank.y)].symbol(), " ");
        }

        assert!(matches!(
            sidebar.click(blank, &[]),
            Some(Action::Navigate(Destination::Browse))
        ));
        let selected = draw(&sidebar, 24, 28, &[]);
        assert_eq!(selected[title].bg, theme::SELECTION);
        assert_eq!(selected[blank].bg, theme::SELECTION);
        assert_eq!(bounds(&sidebar, entry), browse);

        sidebar.handle_key(KeyCode::Down, &[]);
        assert!(matches!(
            sidebar.handle_key(KeyCode::Enter, &[]),
            Some(Action::Navigate(Destination::Inbox))
        ));
    }

    #[test]
    fn compact_destinations_use_one_row_and_manage_projects_counts_visible_projects() {
        let mut projects = Projects::default();
        let project = projects.create("Observational data").unwrap();
        let archived = projects.create("Archived research").unwrap();
        projects.archive(archived).unwrap();
        let mut sidebar = Sidebar {
            expanded_projects: HashSet::from([project]),
            ..Sidebar::default()
        };
        sidebar.update_projects(&projects);
        let buffer = draw(&sidebar, 34, 28, &[]);

        let manage = bounds(&sidebar, Entry::Leaf(Destination::ManageProjects));
        let count: String = (manage.x..manage.right())
            .map(|x| buffer[(x, manage.y + 1)].symbol())
            .collect();
        assert_eq!(count.trim(), "1 project");
        assert_eq!(manage.height, 2);

        for destination in [
            Destination::ProjectPapers(project),
            #[cfg(feature = "project-questions")]
            Destination::ProjectQuestions(project),
            Destination::ProjectNotebook(project),
        ] {
            let row = bounds(&sidebar, Entry::Leaf(destination));
            assert_eq!(row.height, 1);
            let target = Position::new(row.right() - 1, row.y);
            assert!(matches!(
                sidebar.click(target, &[]),
                Some(Action::Navigate(clicked)) if clicked == destination
            ));
        }

        let entry = Entry::Leaf(Destination::ProjectQuestions(project));
        if !PROJECT_QUESTIONS_ENABLED {
            assert!(!sidebar.entries(&[]).contains(&entry));
            return;
        }

        let questions = bounds(&sidebar, entry);
        let label: String = questions
            .positions()
            .map(|point| buffer[point].symbol())
            .collect();
        assert!(label.contains("Open questions  0"), "{label}");
    }

    #[test]
    fn project_heading_keeps_a_complete_label_when_the_icon_would_clip_it() {
        let title = "ML / Open questions";
        let width = Line::raw(title).width() as u16;
        let style = theme::pane_title(true);

        let compact = project_heading("ML", " / ", "Open questions", width, style);
        assert_eq!(compact, Line::styled(title, style));

        let destination = Destination::ManageProjects;
        let wider = width + destination.heading_prefix().width() as u16;
        let decorated = project_heading("ML", " / ", "Open questions", wider, style);
        assert_eq!(
            decorated,
            destination.heading(Line::styled(title, style), wider)
        );
    }

    #[test]
    fn tree_columns_follow_parent_labels_and_only_disclosures_follow_the_right_edge() {
        let mut projects = Projects::default();
        let id = projects.create("Observational data").unwrap();
        let mut sidebar = Sidebar {
            following_open: true,
            expanded_projects: HashSet::from([id]),
            ..Sidebar::default()
        };
        sidebar.update_projects(&projects);

        let mut previous_columns = None;
        for width in [38, 24, 17] {
            let buffer = draw(&sidebar, width, 34, FAVORITES);
            let following = bounds(&sidebar, Entry::Following);
            let subject = bounds(&sidebar, Entry::Leaf(Destination::Followed(FAVORITES[0])));
            let project = bounds(&sidebar, Entry::Project(id));
            let papers = bounds(&sidebar, Entry::Leaf(Destination::ProjectPapers(id)));

            let following_icon = find_symbol(&buffer, following, sidebar.icons.following);
            let following_label = find_symbol(&buffer, following, "F");
            let subject_branch = find_symbol(&buffer, subject, "├");
            let project_label = find_symbol(&buffer, project, "O");
            let child_branch = find_symbol(&buffer, papers, "├");
            assert_eq!(following_label.x, following_icon.x + 3);
            assert_eq!(buffer[(following.right() - 1, following.y)].symbol(), "▾");
            assert_eq!(subject_branch.x, following_label.x);
            assert_eq!(child_branch.x, project_label.x);
            assert_eq!(buffer[(project.right() - 1, project.y)].symbol(), "▾");

            let columns = (
                following_icon.x,
                following_label.x,
                subject_branch.x,
                project_label.x,
                child_branch.x,
            );
            if let Some(previous) = previous_columns {
                assert_eq!(columns, previous);
            }
            previous_columns = Some(columns);
        }
    }

    #[test]
    fn both_terminal_icon_sets_use_one_cell_per_glyph() {
        for icons in [SidebarIcons::GHOSTTY, SidebarIcons::PORTABLE] {
            for glyph in [
                icons.saved,
                icons.notes,
                icons.queue,
                icons.browse,
                icons.inbox,
                icons.following,
                icons.projects,
            ] {
                assert_eq!(Span::raw(glyph).width(), 1, "{glyph:?}");
            }
        }
    }

    #[test]
    fn ghostty_symbols_are_used_directly_and_through_multiplexers() {
        for (program, term, inherited_ghostty) in [
            ("ghostty", "xterm-256color", false),
            ("", "xterm-ghostty", false),
            ("herdr", "xterm-256color", true),
            ("tmux", "tmux-256color", true),
            ("", "screen-256color", true),
        ] {
            let available = crate::workspace::terminal_icons::supports_ghostty_icons(
                program,
                term,
                inherited_ghostty,
            );
            let icons = SidebarIcons::for_ghostty(available);
            assert_eq!(
                icons.following,
                SidebarIcons::GHOSTTY.following,
                "{program}/{term}"
            );
        }
    }

    #[test]
    fn explicit_alternate_terminals_ignore_inherited_ghostty_resources() {
        for (program, term, inherited_ghostty) in [
            ("Apple_Terminal", "xterm-ghostty", true),
            ("iTerm.app", "xterm-256color", true),
            ("WezTerm", "wezterm", true),
            ("", "xterm-kitty", true),
            ("tmux", "tmux-256color", false),
        ] {
            let available = crate::workspace::terminal_icons::supports_ghostty_icons(
                program,
                term,
                inherited_ghostty,
            );
            let icons = SidebarIcons::for_ghostty(available);
            assert_eq!(
                icons.following,
                SidebarIcons::PORTABLE.following,
                "{program}/{term}"
            );
        }
    }

    #[test]
    fn following_parent_keeps_keyboard_focus_without_filling_the_row() {
        let mut sidebar = Sidebar {
            selected: Entry::Leaf(Destination::Inbox),
            ..Sidebar::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(24, 28)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, sidebar: &Sidebar| {
            terminal
                .draw(|frame| {
                    sidebar.draw(
                        frame,
                        frame.area(),
                        FAVORITES,
                        Presentation {
                            active: Destination::Inbox,
                            focused: true,
                            allow_hover: true,
                            ..Presentation::default()
                        },
                    );
                })
                .unwrap();
        };

        assert!(sidebar.handle_key(KeyCode::Down, FAVORITES).is_none());
        for (key, disclosure) in [(KeyCode::Left, "▸"), (KeyCode::Right, "▾")] {
            assert!(sidebar.handle_key(key, FAVORITES).is_none());
            render(&mut terminal, &sidebar);

            let following = bounds(&sidebar, Entry::Following);
            let inbox = bounds(&sidebar, Entry::Leaf(Destination::Inbox));
            let buffer = terminal.backend().buffer();
            let expander = Position::new(following.right() - 1, following.y);
            assert_eq!(buffer[expander].symbol(), disclosure);

            for position in following.positions() {
                assert_ne!(buffer[position].bg, theme::SELECTION);
            }

            for y in following.y..following.bottom() {
                assert_eq!(buffer[(following.x, y)].symbol(), "▏");
                assert_eq!(buffer[(following.x, y)].fg, theme::FOCUS);
            }

            for y in inbox.y..inbox.bottom() {
                assert_eq!(buffer[(inbox.x, y)].symbol(), "▏");
                assert_eq!(buffer[(inbox.x, y)].fg, theme::MUTED);
                assert_eq!(buffer[(inbox.right() - 1, y)].bg, theme::SELECTION);
            }
        }

        let following = bounds(&sidebar, Entry::Following);
        let hovered_title = Position::new(following.x + ROOT_TITLE_COLUMN as u16, following.y);
        assert!(sidebar.hover(Some(hovered_title)));
        render(&mut terminal, &sidebar);

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[hovered_title].bg, theme::DIVIDER);
        assert_eq!(buffer[(following.x, following.y)].fg, theme::FOCUS);

        assert!(sidebar.hover(None));
        assert!(sidebar.handle_key(KeyCode::Down, FAVORITES).is_none());
        render(&mut terminal, &sidebar);

        let child = bounds(&sidebar, Entry::Leaf(Destination::Followed(FAVORITES[0])));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(child.right() - 1, child.y)].bg, theme::SELECTION);
        assert!(matches!(
            sidebar.handle_key(KeyCode::Enter, FAVORITES),
            Some(Action::Navigate(Destination::Followed(code))) if code == FAVORITES[0]
        ));
    }

    #[test]
    fn following_toggles_from_both_rows_and_the_disclosure() {
        let mut sidebar = Sidebar::default();
        let buffer = draw(&sidebar, 24, 28, FAVORITES);
        let following = bounds(&sidebar, Entry::Following);
        let title = find_symbol(&buffer, following, "F");
        let expander = Position::new(following.right() - 1, following.y);
        assert_eq!(buffer[expander].symbol(), "▸");

        assert!(sidebar.click(title, FAVORITES).is_none());
        assert!(sidebar.following_open);

        let buffer = draw(&sidebar, 24, 28, FAVORITES);
        assert_eq!(buffer[expander].symbol(), "▾");

        let subtitle = Position::new(title.x, title.y + 1);
        assert!(sidebar.click(subtitle, FAVORITES).is_none());
        assert!(!sidebar.following_open);

        draw(&sidebar, 24, 28, FAVORITES);
        assert!(sidebar.click(expander, FAVORITES).is_none());
        assert!(sidebar.following_open);
        assert!(sidebar.handle_key(KeyCode::Left, FAVORITES).is_none());
        assert!(!sidebar.following_open);
        assert!(sidebar.handle_key(KeyCode::Enter, FAVORITES).is_none());
        assert!(sidebar.following_open);
    }

    #[test]
    fn wheel_clipped_project_subtitle_opens_papers_without_toggling_disclosure() {
        use crossterm::event::{KeyModifiers, MouseEventKind};

        let mut projects = Projects::default();
        let project = projects.create("Observational data").unwrap();
        // Leave enough rows to scroll past the title even when Questions is hidden.
        projects.create("Replication").unwrap();
        projects.create("Zeta").unwrap();
        let entry = Entry::Project(project);
        let mut sidebar = Sidebar {
            expanded_projects: HashSet::from([project]),
            ..Sidebar::default()
        };
        sidebar.update_projects(&projects);

        let width = 24;
        let height = 6;
        draw(&sidebar, width, height, &[]);
        let first_row = bounds(&sidebar, Entry::Leaf(Destination::Saved));
        let project_index = sidebar
            .entries(&[])
            .iter()
            .position(|&candidate| candidate == entry)
            .unwrap();
        let entries = sidebar.entries(&[]);
        let steps = entries[..project_index]
            .iter()
            .map(|entry| entry.height())
            .sum::<u16>()
            + 1;
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: first_row.x,
            row: first_row.y,
            modifiers: KeyModifiers::NONE,
        };
        for _ in 0..steps {
            assert!(sidebar.scroll_mouse(wheel, &[]));
            draw(&sidebar, width, height, &[]);
        }

        assert!(sidebar.saved_selected());
        let hit = *sidebar
            .hits
            .get_mut()
            .iter()
            .find(|hit| hit.entry == entry)
            .unwrap();
        assert_eq!(hit.bounds.y, first_row.y);
        assert_eq!(hit.bounds.height, 1);
        assert!(hit.disclosure.is_none());

        let subtitle = Position::new(hit.bounds.right() - 1, hit.bounds.y);
        assert!(matches!(
            sidebar.click(subtitle, &[]),
            Some(Action::Navigate(Destination::ProjectPapers(id))) if id == project
        ));
        assert!(sidebar.expanded_projects.contains(&project));
    }

    #[test]
    fn saved_papers_puts_edition_count_under_the_title() {
        let sidebar = Sidebar::default();
        let buffer = draw(&sidebar, 24, 28, &[]);
        let saved = bounds(&sidebar, Entry::Leaf(Destination::Saved));
        let title = find_symbol(&buffer, saved, "S");

        assert_eq!(saved.height, 2);
        assert_eq!(buffer[(title.x, title.y + 1)].symbol(), "0");
        assert!(buffer[title].modifier.contains(Modifier::BOLD));
        assert!(
            !buffer[(title.x, title.y + 1)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(
            buffer[(saved.right() - 1, title.y + 1)].bg,
            theme::SELECTION
        );
    }

    #[test]
    fn subject_codes_align_with_truncated_titles_and_only_nonfinal_rails_continue() {
        let mut sidebar = Sidebar {
            selected: Entry::Leaf(Destination::Followed(FAVORITES[0])),
            following_open: true,
            ..Sidebar::default()
        };

        let buffer = draw(&sidebar, 24, 28, FAVORITES);
        let first = bounds(&sidebar, sidebar.selected);
        let rail = first.x + ROOT_TITLE_COLUMN as u16;
        let label = rail + TREE_BRANCH_COLUMNS as u16;

        assert_eq!(buffer[(rail, first.y)].symbol(), "├");
        assert_eq!(buffer[(rail + 1, first.y)].symbol(), "─");
        assert_eq!(buffer[(label, first.y)].symbol(), "I");
        assert_eq!(buffer[(first.right() - 1, first.y)].symbol(), "…");
        assert_eq!(buffer[(label, first.y + 1)].symbol(), "a");
        assert_eq!(first.height, 2);

        for y in first.y + 1..first.bottom() {
            assert_eq!(buffer[(rail, y)].symbol(), "│");
            assert_eq!(buffer[(first.right() - 1, y)].bg, theme::SELECTION);
        }

        let last_entry = Entry::Leaf(Destination::Followed(FAVORITES[1]));
        let last = bounds(&sidebar, last_entry);
        assert_eq!(buffer[(rail, last.y)].symbol(), "└");
        assert_eq!(buffer[(rail, last.y + 1)].symbol(), " ");
        assert_eq!(buffer[(label, last.y + 1)].symbol(), "c");

        for y in [last.y, last.y + 1] {
            assert!(matches!(
                sidebar.click(Position::new(label, y), FAVORITES),
                Some(Action::Navigate(Destination::Followed("cs.CL")))
            ));
        }
    }

    #[test]
    fn nested_project_rails_stop_independently_and_disclosures_keep_their_hit_targets() {
        let mut projects = Projects::default();
        let first = projects.create("Observational data").unwrap();
        let last = projects.create("Zeta").unwrap();
        for width in [34, 24, 16] {
            let mut sidebar = Sidebar {
                selected: Entry::Project(first),
                expanded_projects: HashSet::from([first, last]),
                ..Sidebar::default()
            };
            sidebar.update_projects(&projects);

            let height = 48;
            let buffer = draw(&sidebar, width, height, &[]);
            let first_project = bounds(&sidebar, Entry::Project(first));
            let last_project = bounds(&sidebar, Entry::Project(last));
            let first_papers = bounds(&sidebar, Entry::Leaf(Destination::ProjectPapers(first)));
            let first_notebook = bounds(&sidebar, Entry::Leaf(Destination::ProjectNotebook(first)));
            let last_papers = bounds(&sidebar, Entry::Leaf(Destination::ProjectPapers(last)));
            let last_notebook = bounds(&sidebar, Entry::Leaf(Destination::ProjectNotebook(last)));

            if width == 34 {
                let label: String = first_project
                    .positions()
                    .map(|point| buffer[point].symbol())
                    .collect();
                assert!(label.contains("Observational data"), "{label}");
            }

            let top = find_symbol(&buffer, first_project, "├");
            let nested = find_symbol(&buffer, first_papers, "├");
            assert!(nested.x > top.x);
            for y in first_papers.y..first_notebook.bottom() {
                assert_eq!(buffer[(top.x, y)].symbol(), "│");
            }

            if PROJECT_QUESTIONS_ENABLED {
                let questions = bounds(&sidebar, Entry::Leaf(Destination::ProjectQuestions(first)));
                assert_eq!(buffer[(nested.x, questions.y)].symbol(), "├");
                assert_eq!(questions.y, first_papers.bottom());
                assert_eq!(first_notebook.y, questions.bottom());
            } else {
                assert_eq!(first_notebook.y, first_papers.bottom());
            }
            assert_eq!(buffer[(nested.x, first_notebook.y)].symbol(), "└");

            assert_eq!(buffer[(top.x, last_project.y)].symbol(), "└");
            assert_eq!(buffer[(top.x, last_papers.y)].symbol(), " ");
            assert_eq!(buffer[(nested.x, last_papers.y)].symbol(), "├");
            assert_eq!(buffer[(nested.x, last_notebook.y)].symbol(), "└");

            let disclosure = find_symbol(&buffer, first_project, "▾");
            assert_eq!(disclosure.x, first_project.right() - 1);
            assert!(sidebar.click(disclosure, &[]).is_none());
            assert!(!sidebar.expanded_projects.contains(&first));
            draw(&sidebar, width, height, &[]);
            assert!(
                !sidebar
                    .hits
                    .get_mut()
                    .iter()
                    .any(|hit| { hit.entry == Entry::Leaf(Destination::ProjectPapers(first)) })
            );

            sidebar.handle_key(KeyCode::Right, &[]);
            sidebar.handle_key(KeyCode::Char('j'), &[]);
            assert!(matches!(
                sidebar.handle_key(KeyCode::Enter, &[]),
                Some(Action::Navigate(Destination::ProjectPapers(id))) if id == first
            ));
            sidebar.handle_key(KeyCode::Char('k'), &[]);
            assert!(sidebar.selected == Entry::Project(first));

            draw(&sidebar, width, height, &[]);
            let last_child = bounds(&sidebar, Entry::Leaf(Destination::ProjectPapers(last)));
            let child_label = find_symbol(&buffer, last_child, "P");
            assert!(matches!(
                sidebar.click(child_label, &[]),
                Some(Action::Navigate(Destination::ProjectPapers(id))) if id == last
            ));
            assert!(sidebar.expanded_projects.contains(&last));
        }
    }

    #[test]
    fn hover_shades_both_lines_without_moving_the_keyboard_selection() {
        let mut sidebar = Sidebar {
            following_open: true,
            ..Sidebar::default()
        };
        draw(&sidebar, 24, 28, FAVORITES);
        let hovered = bounds(&sidebar, Entry::Leaf(Destination::Followed(FAVORITES[0])));
        assert!(sidebar.hover(Some(Position::new(hovered.x, hovered.y + 1))));
        assert!(!sidebar.hover(Some(Position::new(hovered.x, hovered.y))));

        let buffer = draw(&sidebar, 24, 28, FAVORITES);
        for y in hovered.y..hovered.bottom() {
            assert_ne!(buffer[(hovered.x, y)].bg, theme::DIVIDER);
            let marker = hovered.x + ROOT_TITLE_COLUMN as u16 - 1;
            assert_eq!(buffer[(marker, y)].bg, theme::DIVIDER);
            assert_eq!(buffer[(hovered.right() - 1, y)].bg, theme::DIVIDER);
        }
        assert_eq!(
            buffer[(hovered.x + ROOT_TITLE_COLUMN as u16, hovered.y + 1)].symbol(),
            "│"
        );
        assert!(sidebar.saved_selected());
        assert!(sidebar.hover(None));
    }

    #[test]
    fn compact_subjects_keep_a_branch_when_the_code_fills_the_sidebar() {
        let sidebar = Sidebar {
            following_open: true,
            ..Sidebar::default()
        };
        let buffer = draw(&sidebar, 11, 17, FAVORITES);
        let first = bounds(&sidebar, Entry::Leaf(Destination::Followed(FAVORITES[0])));
        let last = bounds(&sidebar, Entry::Leaf(Destination::Followed(FAVORITES[1])));
        let rail = first.x + ROOT_TITLE_COLUMN as u16;
        assert_eq!(buffer[(rail, first.y)].symbol(), "├");
        assert_eq!(buffer[(rail, first.y + 1)].symbol(), "│");
        assert_eq!(buffer[(rail, last.y)].symbol(), "└");
        assert_eq!(buffer[(rail, last.y + 1)].symbol(), " ");

        let buffer = draw(&sidebar, 19, 20, FAVORITES);
        let first = bounds(&sidebar, Entry::Leaf(Destination::Followed(FAVORITES[0])));
        let second_line: String = (first.x..first.right())
            .map(|x| buffer[(x, first.y + 1)].symbol())
            .collect();
        assert!(second_line.ends_with("astro-ph.IM"), "{second_line}");
    }

    #[test]
    fn one_visible_line_keeps_the_selected_destination_reachable() {
        let mut sidebar = Sidebar::default();
        for _ in 0..ROOTS.len() {
            sidebar.handle_key(KeyCode::Char('j'), &[]);
        }

        let buffer = draw(&sidebar, 24, 1, &[]);
        let destination = Entry::Leaf(Destination::ManageProjects);
        let row = bounds(&sidebar, destination);
        assert_eq!(row.height, 1);
        assert_eq!(sidebar.hits.borrow().len(), 1);
        assert_eq!(buffer[(row.right() - 1, row.y)].bg, theme::SELECTION);
        assert_eq!(buffer[(row.x, row.y)].symbol(), "▏");
        assert!(matches!(
            sidebar.click(Position::new(row.x, row.y), &[]),
            Some(Action::Navigate(Destination::ManageProjects))
        ));
    }

    #[test]
    fn compact_projects_keep_their_guide_and_active_mark_when_the_control_cannot_fit() {
        let mut projects = Projects::default();
        let id = projects.create("Replication").unwrap();
        let mut sidebar = Sidebar::default();
        sidebar.update_projects(&projects);
        sidebar.selected = Entry::Project(id);

        let mut terminal = Terminal::new(TestBackend::new(8, 15)).unwrap();
        terminal
            .draw(|frame| {
                sidebar.draw(
                    frame,
                    frame.area(),
                    &[],
                    Presentation {
                        active: Destination::ProjectPapers(id),
                        ..Presentation::default()
                    },
                );
            })
            .unwrap();
        let project = bounds(&sidebar, Entry::Project(id));
        let buffer = terminal.backend().buffer();
        let marker = project.x + ROOT_TITLE_COLUMN as u16 - 1;
        assert_eq!(buffer[(marker, project.y)].symbol(), "▏");
        assert_eq!(buffer[(project.right() - 1, project.y)].symbol(), "─");
        assert!(matches!(
            sidebar.click(Position::new(project.right() - 1, project.y), &[]),
            Some(Action::Navigate(Destination::ProjectPapers(clicked))) if clicked == id
        ));
        assert!(!sidebar.expanded_projects.contains(&id));
    }

    #[test]
    fn active_project_marker_stays_out_of_the_final_branch_column() {
        let mut projects = Projects::default();
        let id = projects.create("Observational data").unwrap();
        let mut sidebar = Sidebar::default();
        sidebar.update_projects(&projects);

        let mut terminal = Terminal::new(TestBackend::new(24, 28)).unwrap();
        terminal
            .draw(|frame| {
                sidebar.draw(
                    frame,
                    frame.area(),
                    &[],
                    Presentation {
                        active: Destination::ProjectPapers(id),
                        ..Presentation::default()
                    },
                );
            })
            .unwrap();

        let project = bounds(&sidebar, Entry::Project(id));
        let buffer = terminal.backend().buffer();
        let rail = project.x + ROOT_TITLE_COLUMN as u16;
        assert_eq!(buffer[(rail, project.y)].symbol(), "└");
        assert_eq!(buffer[(rail, project.y + 1)].symbol(), " ");
        for y in project.y..project.bottom() {
            let marker = rail - 1;
            assert_eq!(buffer[(marker, y)].symbol(), "▏");
            assert_eq!(buffer[(marker, y)].fg, theme::MUTED);
            assert_eq!(buffer[(marker, y)].bg, theme::SELECTION);
            assert_ne!(buffer[(marker - 1, y)].bg, theme::SELECTION);
            assert_eq!(buffer[(project.right() - 1, y)].bg, theme::SELECTION);
        }
    }

    #[test]
    fn restoring_a_question_selection_keeps_the_same_project() {
        let mut projects = Projects::default();
        let id = projects.create("Replication").unwrap();
        let questions = Destination::ProjectQuestions(id);
        let mut sidebar = Sidebar {
            expanded_projects: HashSet::from([id]),
            ..Sidebar::default()
        };
        sidebar.update_projects(&projects);

        let mut saved = sidebar.origin();
        saved.selected = Entry::Leaf(questions);
        sidebar.restore(saved, &[]);

        let expected = if PROJECT_QUESTIONS_ENABLED {
            questions
        } else {
            Destination::ProjectPapers(id)
        };
        assert!(matches!(
            sidebar.handle_key(KeyCode::Enter, &[]),
            Some(Action::Navigate(destination)) if destination == expected
        ));
    }

    #[test]
    fn active_leaf_preserves_the_ancestor_guide_in_an_overflowing_sidebar() {
        let mut projects = Projects::default();
        let first = projects.create("Observational data").unwrap();
        projects.create("Zeta").unwrap();
        let destination = Destination::ProjectPapers(first);
        let mut sidebar = Sidebar {
            selected: Entry::Leaf(destination),
            expanded_projects: HashSet::from([first]),
            ..Sidebar::default()
        };
        sidebar.update_projects(&projects);

        let mut terminal = Terminal::new(TestBackend::new(8, 7)).unwrap();
        terminal
            .draw(|frame| {
                sidebar.draw(
                    frame,
                    frame.area(),
                    &[],
                    Presentation {
                        active: destination,
                        focused: true,
                        ..Presentation::default()
                    },
                );
            })
            .unwrap();

        let row = bounds(&sidebar, Entry::Leaf(destination));
        let buffer = terminal.backend().buffer();
        let guide_column = row.x + ROOT_TITLE_COLUMN as u16;
        assert_eq!(buffer[(guide_column, row.y)].symbol(), "│");
        assert_eq!(buffer[(row.x, row.y)].fg, theme::ACCENT);
        assert_eq!(buffer[(row.x, row.y)].symbol(), "▏");
    }

    fn draw(sidebar: &Sidebar, width: u16, height: u16, favorites: &[&'static str]) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                sidebar.draw(
                    frame,
                    frame.area(),
                    favorites,
                    Presentation {
                        focused: true,
                        allow_hover: true,
                        ..Presentation::default()
                    },
                );
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn bounds(sidebar: &Sidebar, target: Entry) -> Rect {
        sidebar
            .hits
            .borrow()
            .iter()
            .find(|hit| hit.entry == target)
            .unwrap()
            .bounds
    }

    fn find_symbol(buffer: &Buffer, area: Rect, symbol: &str) -> Position {
        area.positions()
            .find(|&position| buffer[position].symbol() == symbol)
            .unwrap_or_else(|| panic!("Missing {symbol:?} in {area:?}: {buffer:?}"))
    }
}
