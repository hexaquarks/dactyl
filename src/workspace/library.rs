use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{List, ListItem, ListState},
};

use crate::conversation_storage::{CompletedTurn, ConversationStorage};
use crate::library::{Library, ReadingPosition, SavedPaper, SavedPapers};
use crate::math::render_prose;
use crate::paper::{Paper, PaperId};
use crate::scrollbar::{ListRows, ListScroll, Scroll, clamp_selection};
use crate::theme::{ACCENT, SELECTION};

use super::library_worker::{LibraryWorker, Reply, Request};
use super::pane_sizes::PaneSizes;
use super::sidebar::Sidebar;
use super::view::draw_empty_state;

pub(super) const TITLE: &str = "Saved papers";
const WORKER_UNAVAILABLE: &str = "Library worker is unavailable";

#[derive(Default)]
pub(super) struct Dashboard {
    worker: Option<LibraryWorker>,
    saved: SavedPapers,
    selected: usize,
    visible_papers: RefCell<Vec<(Rect, usize)>>,
    pub(super) scroll: RefCell<ListScroll>,

    // Section headings occupy terminal rows without representing a paper.
    row_papers: RefCell<Vec<Option<usize>>>,
    showing_heading: Cell<bool>,
    loading: bool,
    pub(super) pane_save_failed: bool,
    load_error: Option<String>,
    positions: HashMap<PaperId, ReadingPosition>,
    pending: HashSet<PaperId>,
    removing: HashSet<PaperId>,
    pub(super) removal_error: Option<String>,
    write_errors: HashMap<PaperId, WriteError>,
    chat_checkpoints: HashMap<PaperId, ChatCheckpoint>,
}

pub(super) enum Action {
    OpenPaper(Paper),
}

enum WriteError {
    Save(String),
    Position(String),
}

#[derive(Default)]
struct ChatCheckpoint {
    loading: bool,
    loaded: bool,
    persisted_turns: usize,
    error: Option<ChatError>,
}

enum ChatError {
    Load(String),
    Conflict(String),
    Write(String),
}

impl ChatCheckpoint {
    fn should_load(&self, refresh: bool) -> bool {
        if self.loading {
            return false;
        }

        let load_failed = matches!(self.error, Some(ChatError::Load(_)));

        refresh || (!self.loaded && !load_failed)
    }

    fn needs_reload(&self) -> bool {
        matches!(
            self.error,
            Some(ChatError::Load(_) | ChatError::Conflict(_))
        )
    }
}

impl Dashboard {
    pub(super) fn new(
        directory: PathBuf,
        sizes_path: PathBuf,
        sizes: PaneSizes,
    ) -> io::Result<Self> {
        let chats = ConversationStorage::new(&directory);
        let worker = LibraryWorker::start(Library::new(directory), chats, sizes_path, sizes)?;
        let mut dashboard = Self {
            worker: Some(worker),
            ..Self::default()
        };
        dashboard.load();

        Ok(dashboard)
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<Action> {
        if key == KeyCode::Char('r') && self.load_error.is_some() {
            self.load();
            return None;
        }

        if matches!(key, KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k'))
            && self.showing_heading.replace(false)
        {
            if matches!(key, KeyCode::Up | KeyCode::Char('k')) {
                self.selected = self.selected.saturating_sub(1);
            }
            return None;
        }

        match key {
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                let last = self.paper_row_count().saturating_sub(1);
                self.selected = self.selected.saturating_add(1).min(last);
            }
            KeyCode::Enter => {
                return Some(Action::OpenPaper(self.selected_paper()?.clone()));
            }
            _ => {}
        }

        None
    }

    fn paper_row_count(&self) -> usize {
        self.saved_by_subject().values().map(Vec::len).sum()
    }

    pub(super) fn selected_paper(&self) -> Option<&Paper> {
        if self.showing_heading.get() {
            return None;
        }

        self.saved_by_subject()
            .into_values()
            .flatten()
            .nth(self.selected)
            .map(|entry| &entry.paper)
    }

    pub(super) fn select_at(&mut self, point: Position) {
        for &(area, paper_index) in self.visible_papers.get_mut().iter() {
            if area.contains(point) {
                self.selected = paper_index;
                self.showing_heading.set(false);
                return;
            }
        }
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(update) = self.scroll.get_mut().mouse(mouse) else {
            return false;
        };

        if let Scroll::To(window) = update {
            let row_papers = self.row_papers.get_mut();
            let mut papers = row_papers[window.clone()].iter().flatten().copied();
            self.showing_heading.set(false);
            if let Some(first) = papers.next() {
                let last = papers.next_back().unwrap_or(first);
                self.selected = clamp_selection(self.selected, &(first..last + 1));
            } else if let Some(&paper) = row_papers[window.start..].iter().flatten().next() {
                // A one-line view can display a section heading by itself.
                self.showing_heading.set(true);
                self.selected = paper;
            }
        }
        true
    }

    pub(super) fn remember_pane_sizes(&mut self, sizes: PaneSizes) {
        if let Some(worker) = &mut self.worker {
            worker.pane_save.remember(sizes, Instant::now());
        }
    }

    pub(super) fn poll(
        &mut self,
        sidebar: &mut Sidebar,
        dragging_divider: bool,
        mut on_chat_loaded: impl FnMut(PaperId, Vec<CompletedTurn>),
    ) -> bool {
        if !dragging_divider
            && let Some(worker) = &mut self.worker
            && worker.pane_save.is_due(Instant::now())
        {
            worker.submit_pane_sizes();
        }

        let mut changed = false;
        while let Some(reply) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.replies.try_recv().ok())
        {
            match reply {
                Reply::PaneSizesSaved(result) => self.pane_save_failed = result.is_err(),
                Reply::Loaded(result) => self.finish_load(sidebar, result),
                Reply::Saved(id, result) => {
                    self.pending.remove(&id);

                    match result {
                        Ok(record) => {
                            self.saved.insert(record);
                            self.write_errors.remove(&id);
                        }
                        Err(error) => {
                            let message = format!("Save failed: {error}");
                            self.write_errors.insert(id, WriteError::Save(message));
                        }
                    }
                }
                Reply::Removed(id) => {
                    self.removing.remove(&id);
                    self.write_errors.remove(&id);
                    self.forget_membership(sidebar, &id);
                }
                Reply::Missing(id) => {
                    if matches!(self.write_errors.get(&id), Some(WriteError::Position(_))) {
                        self.write_errors.remove(&id);
                    }
                    self.forget_membership(sidebar, &id);
                }
                Reply::RemovalFailed(id, error, saved) => {
                    self.removing.remove(&id);
                    self.removal_error = Some(format!("Could not remove {id}: {error}"));
                    self.finish_load(sidebar, saved);
                }
                Reply::PositionUpdated(id, result) => {
                    if let Err(error) = result {
                        self.write_errors.insert(
                            id,
                            WriteError::Position(format!(
                                "Could not save reading position: {error}"
                            )),
                        );
                    } else if matches!(self.write_errors.get(&id), Some(WriteError::Position(_))) {
                        self.write_errors.remove(&id);
                    }
                }
                Reply::ChatLoaded(id, result) => {
                    if let Some(turns) = self.finish_chat_load(&id, result) {
                        on_chat_loaded(id, turns);
                    }
                }
                Reply::ChatCheckpointed(id, result) => self.finish_chat_checkpoint(id, result),
            }

            changed = true;
        }

        changed
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading
    }

    pub(super) fn can_retry(&self) -> bool {
        self.load_error.is_some()
    }

    pub(super) fn saved_by_subject(&self) -> BTreeMap<&str, Vec<&SavedPaper>> {
        self.saved.by_subject()
    }

    pub(super) fn position(&self, id: &PaperId) -> ReadingPosition {
        self.positions
            .get(id)
            .copied()
            .or_else(|| self.saved.position(id))
            .unwrap_or_default()
    }

    pub(super) fn save(&mut self, paper: Paper, position: ReadingPosition) {
        let id = paper.id.clone();
        if self.pending.contains(&id) {
            return;
        }

        self.positions.insert(id.clone(), position);

        if self.send(Request::Save(paper, position)) {
            self.write_errors.remove(&id);
            self.pending.insert(id);
        } else {
            let message = format!("Save failed: {WORKER_UNAVAILABLE}");
            self.write_errors.insert(id, WriteError::Save(message));
        }
    }

    pub(super) fn can_remove(&self, id: &PaperId) -> bool {
        !self.removing.contains(id) && !self.pending.contains(id)
    }

    pub(super) fn remove(&mut self, id: PaperId) {
        if self.send(Request::Remove(id.clone())) {
            self.removing.insert(id);
            self.removal_error = None;
        } else {
            self.removal_error = Some(format!("Could not remove {id}: {WORKER_UNAVAILABLE}"));
        }
    }

    fn finish_load(&mut self, sidebar: &mut Sidebar, result: io::Result<SavedPapers>) {
        self.loading = false;

        match result {
            Ok(saved) => {
                self.saved = saved;
                self.showing_heading.set(false);
                self.selected = self.selected.min(self.paper_row_count().saturating_sub(1));
                sidebar.clamp_selection(self);
                self.load_error = None;
            }
            Err(error) => self.load_error = Some(format!("Could not load saved papers: {error}")),
        }
    }

    fn forget_membership(&mut self, sidebar: &mut Sidebar, id: &PaperId) {
        sidebar.adjust_for_removal(self, id);

        let papers = self.saved_by_subject().into_values().flatten();
        let surviving_rows = papers.map(|entry| entry.paper.id != *id);
        self.selected = selection_after_removal(self.selected, surviving_rows);
        self.showing_heading.set(false);

        self.saved.remove(id);
        // A later queued Save owns its position until its reply arrives.
        if !self.pending.contains(id) {
            self.positions.remove(id);
        }

        self.visible_papers.get_mut().clear();
        self.scroll.get_mut().clear_geometry();
        self.row_papers.get_mut().clear();
    }

    pub(super) fn load_chat(&mut self, id: &PaperId, page_count: usize, refresh: bool) {
        if self.saved.position(id).is_none() {
            return;
        }

        let should_load = self
            .chat_checkpoints
            .get(id)
            .is_none_or(|checkpoint| checkpoint.should_load(refresh));
        if !should_load {
            return;
        }

        let loading = self.send(Request::LoadChat(id.clone(), page_count));
        let checkpoint = self.chat_checkpoints.entry(id.clone()).or_default();
        checkpoint.loading = loading;

        if !loading {
            let message = format!("Could not load saved chat: {WORKER_UNAVAILABLE}");
            checkpoint.error = Some(ChatError::Load(message));
        }
    }

    pub(super) fn chat_needs_reload(&self, id: &PaperId) -> bool {
        self.chat_checkpoints
            .get(id)
            .is_some_and(ChatCheckpoint::needs_reload)
    }

    fn finish_chat_load(
        &mut self,
        id: &PaperId,
        result: io::Result<Vec<CompletedTurn>>,
    ) -> Option<Vec<CompletedTurn>> {
        let checkpoint = self.chat_checkpoints.entry(id.clone()).or_default();
        checkpoint.loading = false;

        match result {
            Ok(turns) => {
                checkpoint.loaded = true;
                checkpoint.persisted_turns = turns.len();
                checkpoint.error = None;
                Some(turns)
            }
            Err(error) => {
                let message = format!("Could not load saved chat: {error}");
                checkpoint.error = Some(ChatError::Load(message));
                None
            }
        }
    }

    fn finish_chat_checkpoint(&mut self, id: PaperId, result: io::Result<usize>) {
        // A turn can finish during removal. The worker checks membership before writing it.
        if self.saved.position(&id).is_none() {
            return;
        }

        let checkpoint = self.chat_checkpoints.entry(id).or_default();

        match result {
            Ok(count) => {
                checkpoint.persisted_turns = count.max(checkpoint.persisted_turns);
                checkpoint.error = None;
            }
            Err(error) => {
                let message = format!("Could not save chat: {error}");
                checkpoint.error = if error.kind() == io::ErrorKind::AlreadyExists {
                    Some(ChatError::Conflict(message))
                } else {
                    Some(ChatError::Write(message))
                };
            }
        }
    }

    pub(super) fn persisted_chat_turns(&self, id: &PaperId) -> usize {
        self.chat_checkpoints
            .get(id)
            .map_or(0, |checkpoint| checkpoint.persisted_turns)
    }

    pub(super) fn checkpoint_chat(&mut self, id: &PaperId, turns: &[CompletedTurn]) {
        let saved_or_saving = self.saved.position(id).is_some() || self.pending.contains(id);
        if !saved_or_saving || turns.len() <= self.persisted_chat_turns(id) {
            return;
        }

        let waiting_for_history = self
            .chat_checkpoints
            .get(id)
            .is_some_and(|checkpoint| checkpoint.loading || checkpoint.needs_reload());
        if waiting_for_history {
            return;
        }

        if !self.send(Request::CheckpointChat(id.clone(), turns.to_vec())) {
            let message = format!("Could not save chat: {WORKER_UNAVAILABLE}");
            let checkpoint = self.chat_checkpoints.entry(id.clone()).or_default();
            checkpoint.error = Some(ChatError::Write(message));
        }
    }

    pub(super) fn update_position(&mut self, id: &PaperId, position: ReadingPosition) {
        if self.saved.position(id).is_none() && !self.pending.contains(id) {
            return;
        }

        self.positions.insert(id.clone(), position);
        if !self.send(Request::UpdatePosition(id.clone(), position)) {
            let message = format!("Could not save reading position: {WORKER_UNAVAILABLE}");
            self.write_errors
                .insert(id.clone(), WriteError::Position(message));
        }
    }

    pub(super) fn save_status(&self, id: &PaperId) -> Option<&'static str> {
        if self.pending.contains(id) {
            Some("Saving…")
        } else if self.removing.contains(id) {
            Some("Removing…")
        } else if self.saved.position(id).is_some() {
            Some("Saved")
        } else {
            None
        }
    }

    pub(super) fn write_error(&self, id: &PaperId) -> Option<&str> {
        if let Some(WriteError::Save(message) | WriteError::Position(message)) =
            self.write_errors.get(id)
        {
            return Some(message);
        }

        match self.chat_checkpoints.get(id)?.error.as_ref()? {
            ChatError::Load(message) | ChatError::Conflict(message) | ChatError::Write(message) => {
                Some(message)
            }
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, focused: bool) {
        self.visible_papers.borrow_mut().clear();
        self.scroll.borrow_mut().clear_geometry();

        if self.loading {
            draw_empty_state(frame, area, "Loading saved papers…");
            return;
        }

        let unreadable = self.saved.unreadable_records();
        let warning = if let Some(error) = &self.load_error {
            Some(error.clone())
        } else if unreadable > 0 {
            Some(format!("Unreadable saved records: {unreadable}"))
        } else {
            None
        };

        if self.saved.entries().is_empty() {
            draw_empty_state(frame, area, warning.as_deref().unwrap_or("No saved papers"));
            return;
        }

        let list_area = if let Some(warning) = warning {
            let [list, notice] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
            draw_empty_state(frame, notice, &warning);
            list
        } else {
            area
        };

        self.draw_subjects(frame, list_area, focused);
    }

    fn draw_subjects(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let mut rows = Vec::new();
        let mut row_targets = Vec::new();
        let mut selection = None;
        let mut paper_index = 0;

        for (subject, papers) in self.saved_by_subject() {
            rows.push(ListItem::new(Line::from(subject).fg(ACCENT).bold()));
            row_targets.push(None);

            for entry in papers {
                if paper_index == self.selected {
                    selection = Some(rows.len());
                }

                let paper = &entry.paper;
                let label = format!("{}  {}", paper.id, render_prose(&paper.title));
                let lines = label
                    .lines()
                    .take(usize::from(area.height.max(1)))
                    .map(|line| Line::raw(line.to_owned()))
                    .collect::<Vec<_>>();
                let item = ListItem::new(lines);
                row_targets.push(Some(paper_index));
                rows.push(item);
                paper_index += 1;
            }
        }

        let heights = ListRows::new(rows.iter().map(ListItem::height), area.height);
        let body = heights.body(area);
        let mut scroll = self.scroll.borrow_mut();
        let follow_selection = selection.filter(|_| !self.showing_heading.get());
        let window = scroll.visible_from_selection(&heights, follow_selection);
        let selected = selection
            .filter(|index| window.contains(index))
            .map(|index| index - window.start);
        if selected.is_some() {
            self.showing_heading.set(false);
        }

        let mut y = body.y;
        let mut visible = self.visible_papers.borrow_mut();
        let items = rows
            .into_iter()
            .zip(&row_targets)
            .skip(window.start)
            .take(window.len())
            .map(|(item, &paper)| {
                let height = item.height() as u16;
                if let Some(index) = paper {
                    visible.push((Rect::new(body.x, y, body.width, height), index));
                }
                y += height;
                item
            });
        let list = List::new(items)
            .highlight_symbol("▸ ")
            .highlight_style(Style::new().fg(ACCENT).bg(SELECTION));
        let mut state = ListState::default().with_selected(selected);
        frame.render_stateful_widget(list, body, &mut state);

        *self.row_papers.borrow_mut() = row_targets;
        scroll.draw(frame, area, heights, window.start, focused);
    }

    fn load(&mut self) {
        self.loading = self.send(Request::Load);
        self.load_error = if self.loading {
            None
        } else {
            Some(format!("Could not load saved papers: {WORKER_UNAVAILABLE}"))
        };
    }

    fn send(&self, request: Request) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send(request).is_ok())
    }
}

// Keep the same row when it survives, otherwise select its next neighbor or the last row.
pub(super) fn selection_after_removal(
    selected: usize,
    surviving_rows: impl Iterator<Item = bool>,
) -> usize {
    let mut before_selection = 0;
    let mut remaining = 0_usize;
    for (index, survives) in surviving_rows.enumerate() {
        if survives {
            remaining += 1;
            if index < selected {
                before_selection += 1;
            }
        }
    }

    before_selection.min(remaining.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arxiv::parse_feed;
    use std::fs;

    #[test]
    fn a_turn_completed_during_a_failed_removal_is_checkpointed() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::new(directory.path().to_owned());
        let chats = ConversationStorage::new(directory.path());
        let feed = include_str!("../../tests/fixtures/arxiv/papers.xml");
        let paper = parse_feed(feed).unwrap().remove(0);
        let id = paper.id.clone();
        library.save(paper, ReadingPosition::default()).unwrap();

        let saved = library.load().unwrap();
        let sizes_path = PaneSizes::path(directory.path());
        let worker =
            LibraryWorker::start(library, chats, sizes_path, PaneSizes::default()).unwrap();
        let mut dashboard = Dashboard {
            saved,
            worker: Some(worker),
            ..Dashboard::default()
        };

        // Only the membership write fails. The separate conversation store is writable.
        let lock = directory.path().join(".lock");
        fs::remove_file(&lock).unwrap();
        fs::create_dir(lock).unwrap();
        let turn = CompletedTurn {
            question: "Which page has the figure?".into(),
            answer: "The first page.".into(),
            cited_pages: vec![1],
        };

        dashboard.remove(id.clone());
        dashboard.checkpoint_chat(&id, std::slice::from_ref(&turn));
        drop(dashboard);

        let chats = ConversationStorage::new(directory.path());
        assert_eq!(chats.load(&id).unwrap(), [turn]);
    }
}
