mod browser;
mod filter;
pub(super) mod thumbnails;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
};

use crate::conversation_storage::{CompletedTurn, ConversationStorage};
use crate::library::{Library, ReadingPosition, SavedPapers};
use crate::paper::{Paper, PaperId};
use crate::pdf::PdfCache;
use crate::theme;

use browser::Browser;
use thumbnails::Thumbnails;

use super::library_worker::{LibraryWorker, Reply, Request};
use super::pane_sizes::PaneSizes;
use super::pdf_loading::PdfLoading;
use super::view::draw_empty_state;

pub(super) const TITLE: &str = "Saved papers";
pub(super) const FILTER_TITLE: &str = "Filter saved papers";

pub(super) const SAVED_STATUS: &str = "Saved";
const FILTER_CONTROL_GAP: usize = 2;
const CLEAR_FILTER: (&str, &str) = ("x", "Clear");
const WORKER_UNAVAILABLE: &str = "Library worker is unavailable";

#[derive(Default)]
pub(super) struct Dashboard {
    worker: Option<LibraryWorker>,
    saved: SavedPapers,
    browser: Browser,
    filter: Option<filter::Picker>,
    filter_controls: RefCell<Vec<(Rect, KeyCode)>>,
    pub(super) thumbnails: RefCell<Thumbnails>,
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
        pdfs: PdfCache,
    ) -> io::Result<Self> {
        let chats = ConversationStorage::new(&directory);
        let worker = LibraryWorker::start(Library::new(directory), chats, sizes_path, sizes)?;
        let mut dashboard = Self {
            worker: Some(worker),
            thumbnails: RefCell::new(Thumbnails::with_cache(pdfs)),
            ..Self::default()
        };
        dashboard.load();

        Ok(dashboard)
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<Action> {
        match key {
            KeyCode::Char('f') => {
                self.filter = if self.filter.is_none() && self.can_filter() {
                    Some(filter::Picker::new(self.subject(), self.browser.subjects()))
                } else {
                    None
                };
            }
            KeyCode::Char('x') => self.show_subject(None),
            key => {
                let Some(picker) = &mut self.filter else {
                    return self.handle_paper_list_key(key);
                };

                match key {
                    KeyCode::Esc => self.filter = None,
                    KeyCode::Enter => {
                        let subject = picker.selection(self.browser.subjects());
                        self.show_subject(subject);
                    }
                    key => picker.handle_key(key, self.browser.subjects()),
                }
            }
        }

        None
    }

    fn handle_paper_list_key(&mut self, key: KeyCode) -> Option<Action> {
        if key == KeyCode::Char('r') && self.load_error.is_some() {
            self.load();
            return None;
        }

        if key == KeyCode::Enter {
            return Some(Action::OpenPaper(self.selected_paper()?.clone()));
        }

        self.browser.handle_key(key);
        None
    }

    pub(super) fn selected_paper(&self) -> Option<&Paper> {
        self.browser.selected(&self.saved)
    }

    pub(super) fn click(&mut self, point: Position) {
        let control = self
            .filter_controls
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))
            .map(|&(_, key)| key);
        if let Some(key) = control {
            self.handle_key(key);
            return;
        }

        if let Some(picker) = &mut self.filter {
            if picker.select_at(point) {
                let subject = picker.selection(self.browser.subjects());
                self.show_subject(subject);
            }
        } else {
            self.browser.select_at(point);
        }
    }

    pub(super) fn cancel_scroll_drag(&mut self) {
        self.browser.cancel_scroll_drag();
        if let Some(picker) = &mut self.filter {
            picker.cancel_drag();
        }
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        if let Some(picker) = &mut self.filter {
            return picker.scroll_mouse(mouse);
        }

        self.browser.scroll_mouse(mouse)
    }

    pub(super) fn saved_count(&self) -> usize {
        self.saved.entries().len()
    }

    pub(super) fn can_filter(&self) -> bool {
        !self.browser.subjects().is_empty()
    }

    pub(super) fn clear_control_width(&self) -> usize {
        if self.subject().is_some() && !self.selecting_subject() {
            return theme::shortcuts(&[CLEAR_FILTER]).width() + FILTER_CONTROL_GAP;
        }

        0
    }

    pub(super) fn selecting_subject(&self) -> bool {
        self.filter.is_some()
    }

    pub(super) fn draw_filter_controls(&self, frame: &mut Frame, area: Rect, title_width: usize) {
        let mut hits = self.filter_controls.borrow_mut();
        hits.clear();

        if area.is_empty() || !self.can_filter() {
            return;
        }

        let picker_open = self.selecting_subject();
        let (key, label, code) = if picker_open {
            ("Esc", "Cancel", KeyCode::Esc)
        } else {
            ("f", "Filter", KeyCode::Char('f'))
        };
        let filter = theme::shortcuts(&[(key, label)]);
        let clear = theme::shortcuts(&[CLEAR_FILTER]);
        let available = usize::from(area.width).saturating_sub(title_width + FILTER_CONTROL_GAP);
        let show_clear = !picker_open && self.subject().is_some() && clear.width() <= available;
        let remaining = available.saturating_sub(if show_clear { clear.width() + 1 } else { 0 });

        // Keep the heading and at least one list row available in short terminals.
        let mut right = area.right();
        for (show, line, key) in [
            (show_clear, clear, KeyCode::Char('x')),
            (filter.width() <= remaining, filter, code),
        ] {
            if show {
                let width = line.width() as u16;
                let bounds = Rect::new(right - width, area.y, width, 1);
                frame.render_widget(line, bounds);
                hits.push((bounds, key));
                right = bounds.x.saturating_sub(1);
            }
        }
    }

    pub(super) fn subject(&self) -> Option<&str> {
        self.browser.subject()
    }

    pub(super) fn show_subject(&mut self, subject: Option<String>) {
        self.filter = None;
        self.browser.filter(subject, &self.saved);
    }

    pub(super) fn begin_frame(&self) {
        self.thumbnails.borrow_mut().begin_frame();
    }

    pub(super) fn hide(&self) {
        self.browser.clear_hits();
        self.filter_controls.borrow_mut().clear();
        if let Some(picker) = &self.filter {
            picker.clear_hits();
        }
    }

    pub(super) fn remember_pane_sizes(&mut self, sizes: PaneSizes) {
        if let Some(worker) = &mut self.worker {
            worker.pane_save.remember(sizes, Instant::now());
        }
    }

    pub(super) fn poll(
        &mut self,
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
                Reply::Loaded(result) => self.finish_load(result),
                Reply::Saved(id, result) => {
                    self.pending.remove(&id);

                    match result {
                        Ok(record) => {
                            let previous = self.selected_paper().map(|paper| paper.id.clone());
                            self.saved.insert(record);
                            self.refresh_browser(previous.as_ref());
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
                    self.forget_membership(&id);
                }
                Reply::Missing(id) => {
                    if matches!(self.write_errors.get(&id), Some(WriteError::Position(_))) {
                        self.write_errors.remove(&id);
                    }
                    self.forget_membership(&id);
                }
                Reply::RemovalFailed(id, error, saved) => {
                    self.removing.remove(&id);
                    self.removal_error = Some(format!("Could not remove {id}: {error}"));
                    self.finish_load(saved);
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

    fn finish_load(&mut self, result: io::Result<SavedPapers>) {
        self.loading = false;

        match result {
            Ok(saved) => {
                let previous = self.selected_paper().map(|paper| paper.id.clone());
                self.saved = saved;
                self.refresh_browser(previous.as_ref());
                self.load_error = None;
            }
            Err(error) => self.load_error = Some(format!("Could not load saved papers: {error}")),
        }
    }

    fn forget_membership(&mut self, id: &PaperId) {
        let previous = self.selected_paper().map(|paper| paper.id.clone());
        self.saved.remove(id);
        self.refresh_browser(previous.as_ref());

        // A later queued Save owns its position until its reply arrives.
        if !self.pending.contains(id) {
            self.positions.remove(id);
        }
    }

    fn refresh_browser(&mut self, previous: Option<&PaperId>) {
        let picker = self.filter.take();
        let selected = picker
            .as_ref()
            .and_then(|picker| picker.selection(self.browser.subjects()));
        self.browser.refresh(&self.saved, previous);

        if picker.is_some() && self.can_filter() {
            self.filter = Some(filter::Picker::new(
                selected.as_deref(),
                self.browser.subjects(),
            ));
        }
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
            Some(SAVED_STATUS)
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

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        previews_visible: bool,
        loading: &PdfLoading,
    ) {
        if let Some(picker) = &self.filter {
            self.browser.clear_hits();
            picker.draw(frame, area, self.browser.subjects(), focused);
            return;
        }

        if self.loading {
            self.browser.clear_hits();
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
            self.browser.clear_hits();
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

        let mut thumbnails = previews_visible.then(|| self.thumbnails.borrow_mut());
        self.browser.draw(
            frame,
            list_area,
            &self.saved,
            focused,
            thumbnails.as_deref_mut(),
            loading,
        );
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
