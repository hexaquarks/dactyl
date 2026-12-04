use std::{cell::RefCell, collections::HashSet};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::Line,
    widgets::Paragraph,
};

use crate::{
    projects::{ProjectId, Projects},
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
    theme,
};

use super::{
    input::move_list_selection,
    library::TITLE as SAVED_LABEL,
    text::{truncate, wrapped_excerpt},
    view::below_header,
};

const BROWSE_LABEL: &str = "Browse arXiv";
const FOLLOWING_LABEL: &str = "Following";
const GROUP_HEADING_ROWS: u16 = 2;
const GROUP_GAP: u16 = 1;
const BRAND_ROWS: u16 = 2;
const SUBJECT_INDENT_COLUMNS: usize = 5;
const FIRST_SUBJECT_ROWS: u16 = 2;
// Reserve space for Following, its first wrapped subject, and Manage projects.
const MIN_GROUPED_HEIGHT: u16 =
    GROUP_HEADING_ROWS * 3 + GROUP_GAP * 2 + ROOTS.len() as u16 + 2 + FIRST_SUBJECT_ROWS;
const ROOTS: [Entry; 4] = [
    Entry::Leaf(Destination::Saved),
    Entry::Leaf(Destination::ReadingQueue),
    Entry::Leaf(Destination::Browse),
    Entry::Leaf(Destination::Inbox),
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Destination {
    #[default]
    Saved,
    ReadingQueue,
    Browse,
    Inbox,
    Followed(&'static str),
    ManageProjects,
    ProjectPapers(ProjectId),
    ProjectQuestions(ProjectId),
    ProjectNotebook(ProjectId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Leaf(Destination),
    Following,
    Project(ProjectId),
}

impl Default for Entry {
    fn default() -> Self {
        Self::Leaf(Destination::Saved)
    }
}

#[derive(Default)]
pub(super) struct Sidebar {
    selected: Entry,
    following_open: bool,
    expanded_projects: HashSet<ProjectId>,
    active_projects: Vec<(ProjectId, String)>,
    open_questions: Vec<(ProjectId, usize)>,
    hits: RefCell<Vec<(Entry, Rect)>>,
    scroll: RefCell<ListScroll>,
}

pub(super) struct Counts {
    pub saved: usize,
    pub inbox_unread: usize,
}

pub(super) enum Action {
    Navigate(Destination),
}

#[derive(Clone, Copy)]
pub(super) struct Origin {
    selected: Entry,
    following_open: bool,
    top: usize,
}

impl Sidebar {
    pub(super) fn update_projects(&mut self, projects: &Projects) {
        self.open_questions = projects
            .records()
            .iter()
            .map(|project| {
                let open = project
                    .questions()
                    .iter()
                    .filter(|question| {
                        question.state() == crate::project_questions::QuestionState::Open
                    })
                    .count();
                (project.id(), open)
            })
            .collect();
        self.active_projects = projects
            .records()
            .iter()
            .filter(|project| !project.is_archived())
            .map(|project| (project.id(), project.name().to_owned()))
            .collect();
        self.active_projects
            .sort_by(|left, right| left.1.cmp(&right.1));
        self.expanded_projects
            .retain(|id| self.active_projects.iter().any(|(active, _)| active == id));
    }

    pub(super) fn origin(&self) -> Origin {
        Origin {
            selected: self.selected,
            following_open: self.following_open,
            top: self.scroll.borrow().start(),
        }
    }

    pub(super) fn restore(&mut self, origin: Origin, favorites: &[&'static str]) {
        self.following_open = origin.following_open;
        self.selected = origin.selected;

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
        let &(entry, bounds) = self
            .hits
            .get_mut()
            .iter()
            .find(|(_, area)| area.contains(point))?;
        if let Entry::Project(id) = entry
            && point.y == bounds.y
            && point.x <= bounds.x.saturating_add(1)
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

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent, favorites: &[&'static str]) -> bool {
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
        counts: Counts,
        active_destination: Destination,
        focused: bool,
    ) {
        let mut scroll = self.scroll.borrow_mut();
        let mut hits = self.hits.borrow_mut();
        hits.clear();

        if area.is_empty() {
            scroll.clear_geometry();
            scroll.cancel_drag();
            return;
        }

        let content = draw_brand(frame, area);
        let entries = self.entries(favorites);
        let selected = self.selection_index(&entries);

        let show_sections = content.height >= MIN_GROUPED_HEIGHT;
        let heading = |entry| section_heading(entry, show_sections);
        let render_entries = |width| {
            entries
                .iter()
                .map(|&entry| entry.lines(width, usize::from(content.height), &counts, self))
                .collect::<Vec<_>>()
        };
        let row_heights = |lines: &[Vec<Line<'_>>]| {
            ListRows::new(
                entries.iter().zip(lines).map(|(&entry, lines)| {
                    lines.len() + usize::from(heading(entry).map_or(0, |(_, rows)| rows))
                }),
                content.height,
            )
        };

        let mut lines = render_entries(content.width);
        let mut rows = row_heights(&lines);
        let body = rows.body(content);
        if body != content {
            lines = render_entries(body.width);
            rows = row_heights(&lines);
        }

        let window = scroll.visible(&rows, Some(selected));
        let mut y = body.y;
        for index in window.clone() {
            if let Some((label, rows)) = heading(entries[index]) {
                let top_gap = rows - GROUP_HEADING_ROWS;
                let title = Rect::new(body.x, y + top_gap, body.width, 1);
                frame.render_widget(Line::styled(label, theme::muted().bold()), title);
                y += rows;
            }

            let mut entry_lines = std::mem::take(&mut lines[index]);
            let active = match entries[index] {
                Entry::Project(id) => {
                    matches!(active_destination, Destination::ProjectPapers(active) | Destination::ProjectQuestions(active) | Destination::ProjectNotebook(active) if id == active)
                        && !self.expanded_projects.contains(&id)
                }
                entry => entry == Entry::Leaf(active_destination),
            };
            if active {
                mark_active(&mut entry_lines);
            }

            let bounds = Rect::new(body.x, y, body.width, entry_lines.len() as u16);
            frame.render_widget(
                Paragraph::new(entry_lines).style(entry_style(index == selected, focused, active)),
                bounds,
            );
            hits.push((entries[index], bounds));
            y = bounds.bottom();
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
        for &(id, _) in &self.active_projects {
            entries.push(Entry::Project(id));
            if self.expanded_projects.contains(&id) {
                entries.push(Entry::Leaf(Destination::ProjectPapers(id)));
                entries.push(Entry::Leaf(Destination::ProjectQuestions(id)));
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
}

impl Entry {
    fn lines(
        self,
        width: u16,
        height: usize,
        counts: &Counts,
        sidebar: &Sidebar,
    ) -> Vec<Line<'static>> {
        let width = usize::from(width);
        let disclosure = |open| if open { "▾" } else { "▸" };
        match self {
            Self::Leaf(Destination::Saved) => vec![saved_line(width, counts.saved)],
            Self::Leaf(Destination::ReadingQueue) => {
                vec![destination_line(width, "≡", super::queue::TITLE)]
            }
            Self::Leaf(Destination::Browse) => {
                let label = if width >= BROWSE_LABEL.len() {
                    BROWSE_LABEL
                } else {
                    "Browse"
                };
                vec![destination_line(width, "⌕", label)]
            }
            Self::Leaf(Destination::Inbox) => {
                let title = super::inbox::view::TITLE;
                let label = if counts.inbox_unread > 0 {
                    format!("{title} {}", counts.inbox_unread)
                } else {
                    title.to_owned()
                };
                vec![destination_line(width, "◇", &label)]
            }
            Self::Following => vec![destination_line(
                width,
                disclosure(sidebar.following_open),
                FOLLOWING_LABEL,
            )],
            Self::Leaf(Destination::ManageProjects) => {
                vec![destination_line(width, "≡", "Manage projects")]
            }
            Self::Project(id) => {
                let name = sidebar
                    .active_projects
                    .iter()
                    .find(|(project, _)| *project == id)
                    .map(|(_, name)| name.as_str())
                    .unwrap_or("Project");
                let icon = disclosure(sidebar.expanded_projects.contains(&id));
                vec![project_branch_line(width, icon, name)]
            }
            Self::Leaf(Destination::ProjectPapers(_)) => child_lines("Papers", width, height),
            Self::Leaf(Destination::ProjectNotebook(_)) => child_lines("Notebook", width, height),
            Self::Leaf(Destination::ProjectQuestions(id)) => {
                let count = sidebar
                    .open_questions
                    .iter()
                    .find(|(project, _)| *project == id)
                    .map_or(0, |(_, count)| *count);
                child_lines(&format!("Open questions {count}"), width, height)
            }
            Self::Leaf(Destination::Followed(code)) => {
                child_lines(&Taxonomy::bundled().subject_label(code), width, height)
            }
        }
    }
}

fn project_branch_line(width: usize, icon: &str, name: &str) -> Line<'static> {
    let prefix = if width >= 5 {
        format!(" {icon}  ")
    } else {
        format!("{icon} ")
    };
    let name = truncate(name, width.saturating_sub(prefix.len() - icon.len() + 1));

    Line::raw(format!("{prefix}{name}"))
}

fn saved_line(width: usize, count: usize) -> Line<'static> {
    let count = count.to_string();
    let label_width = width.saturating_sub(count.len() + 1);
    let label = if label_width >= SAVED_LABEL.len() {
        SAVED_LABEL
    } else {
        "Saved"
    };

    if label_width < label.len() {
        return destination_line(width, "⌂", label);
    }

    let title = destination_line(label_width, "⌂", label);
    let padding = width - title.width() - count.len();
    Line::raw(format!("{title}{:padding$}{count}", ""))
}

fn destination_line(width: usize, icon: &str, label: &str) -> Line<'static> {
    let wide = format!(" {icon}  {label}");
    let compact = format!("{icon} {label}");
    let title = if Line::raw(&wide).width() <= width {
        wide
    } else if Line::raw(&compact).width() <= width {
        compact
    } else if width == 1 {
        // At one column the initial still distinguishes the destinations.
        label.chars().take(1).collect()
    } else {
        truncate(label, width)
    };

    Line::raw(title)
}

fn child_lines(label: &str, width: usize, height: usize) -> Vec<Line<'static>> {
    let indent = width
        .saturating_sub(BROWSE_LABEL.len())
        .min(SUBJECT_INDENT_COLUMNS);
    let rows = wrapped_excerpt(label, width - indent, height);
    rows.into_iter()
        .map(|line| Line::raw(format!("{:indent$}{line}", "")))
        .collect()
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

fn draw_brand(frame: &mut Frame, mut area: Rect) -> Rect {
    let extra = area.width.saturating_sub(SAVED_LABEL.len() as u16 + 2);
    if extra > 0 {
        area.x += 1;
        area.width -= 1;
    }
    if extra > 1 {
        area.width -= 1;
    }
    if area.height >= BRAND_ROWS + MIN_GROUPED_HEIGHT {
        frame.render_widget(
            Line::styled(" dactyl", theme::pane_title(true).bold()),
            area,
        );
        return below_header(area, BRAND_ROWS);
    }

    area
}

fn mark_active(lines: &mut [Line<'static>]) {
    let Some(first) = lines.first_mut() else {
        return;
    };
    if let Some(span) = first.spans.first_mut()
        && span.content.starts_with(' ')
    {
        span.content.to_mut().replace_range(..1, "▏");
    }
}

fn entry_style(selected: bool, focused: bool, active: bool) -> Style {
    if selected && focused {
        Style::new().fg(theme::SELECTION).bg(theme::ACCENT).bold()
    } else if active {
        Style::new().fg(theme::TEXT).bg(theme::SELECTION).bold()
    } else {
        Style::new().fg(theme::TEXT)
    }
}
