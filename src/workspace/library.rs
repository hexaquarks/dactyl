pub(super) mod browser;
mod filter;
pub(super) mod row;
pub(super) mod search;
pub(super) mod thumbnails;
mod view;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::layout::{Position, Rect};

use crate::conversation_storage::{CompletedTurn, ConversationStorage};
use crate::library::{
    Library, ReadingPosition, ReadingProgress, SaveOutcome, SavedPaper, SavedPapers,
};
use crate::paper::{Paper, PaperId};
use crate::paper_notes::NoteSummary;
use crate::pdf::PdfCache;

pub(super) use browser::Origin;
use browser::{Bookmark, Browser, Filters};
use search::Search;
use thumbnails::Thumbnails;
pub(super) use view::{paper_list_body, paper_list_heading};

use super::keybindings::CLEAR_SAVED_FILTERS_KEY;
use super::library_worker::{LibraryWorker, ProjectReply, Reply, Request};
use super::projects::ProjectWrite;
use super::questions::QuestionMutation;
use super::research::SavedMemberships;
use super::workspace_state::PaneSizes;
use super::{
    queue::QueueView,
    queue_worker::{QueueJob, QueueReply},
};
use crate::projects::ProjectId;

pub(super) const TITLE: &str = "Saved papers";
const METADATA_SEPARATOR: &str = "  |  ";
pub(super) const SAVED_STATUS: &str = "Saved";
pub(super) const NOTE_MEMBERSHIP_ERROR: &str = "Note saved locally. Retry adding paper to library";
const WORKER_UNAVAILABLE: &str = "Library worker is unavailable";
const PDF_AVAILABILITY_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Dashboard {
    worker: Option<LibraryWorker>,
    pub(super) note_summaries: HashMap<PaperId, NoteSummary>,
    saved: SavedPapers,
    pub(super) queue: QueueView,
    project_replies: Vec<ProjectReply>,
    browser: Browser,
    restore_bookmark: Option<Bookmark>,
    field: Option<Field>,
    controls: RefCell<Vec<(Rect, KeyEvent)>>,
    pub(super) thumbnails: RefCell<Thumbnails>,
    loading: bool,
    refresh_after_load: bool,
    initialized: bool,
    initial_empty: bool,
    pub(super) pane_save_failed: bool,
    load_error: Option<String>,
    positions: HashMap<PaperId, LocalPosition>,
    pending: HashMap<PaperId, PendingSave>,
    removing: HashSet<PaperId>,
    pub(super) removal_error: Option<String>,
    write_errors: HashMap<PaperId, WriteError>,
    cached_pdf: Option<CachedPdfCheck>,
    chat_checkpoints: HashMap<PaperId, ChatCheckpoint>,
}

struct CachedPdfCheck {
    id: PaperId,
    checked_at: Instant,
    exists: Option<bool>,
}

pub(super) enum Action {
    OpenPaper(Paper),
    OpenNotes,
    Browse,
}

enum Field {
    Search(Box<Search>),
    Subject(filter::Picker),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Position,
    Metadata,
    Note,
}

struct PendingSave {
    kind: SaveKind,
    for_queue: bool,
    initial_position: Option<ReadingPosition>,
    position_after_save: Option<ReadingPosition>,
}

enum WriteError {
    Save(String),
    Position(String),
    Progress(String),
    NoteMembership(Option<ReadingPosition>),
}

#[derive(Default)]
struct LocalPosition {
    latest: ReadingPosition,
    updates_in_flight: usize,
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

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.remember_saved_list(Instant::now());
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
        let worker = LibraryWorker::start(
            Library::new(directory),
            chats,
            sizes_path,
            sizes,
            pdfs.clone(),
        )?;
        let mut dashboard = Self::default();
        dashboard.restore_bookmark = worker.saved_list.current().clone();
        dashboard.worker = Some(worker);
        dashboard.thumbnails = RefCell::new(Thumbnails::with_cache(pdfs));
        dashboard.queue_job(QueueJob::Refresh);

        Ok(dashboard)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        match &mut self.field {
            Some(Field::Search(_)) => self.handle_search_key(key),
            Some(Field::Subject(picker)) => match key.code {
                KeyCode::Esc => self.field = None,
                KeyCode::Enter => {
                    self.apply_subjects();
                }
                KeyCode::Char(' ') => picker.toggle(self.browser.subjects()),
                key => picker.handle_key(key, self.browser.subjects()),
            },
            None => return self.handle_list_key(key.code),
        }

        None
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        let Some(Field::Search(search)) = &mut self.field else {
            return;
        };

        match key.code {
            KeyCode::Enter => self.field = None,
            KeyCode::Esc => {
                let Some(Field::Search(search)) = self.field.take() else {
                    return;
                };
                self.browser.restore(search.previous, &self.saved);
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
                if key.modifiers == KeyModifiers::NONE =>
            {
                self.browser.handle_key(key.code);
            }
            _ => {
                if search.edit(key) {
                    self.preview_search();
                }
            }
        }
    }

    fn preview_search(&mut self) {
        let Some(Field::Search(search)) = &self.field else {
            return;
        };

        let mut filters = self.browser.filters().clone();
        filters.query = search.query();
        self.browser.filter(filters, &self.saved);
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if let Some(Field::Search(search)) = &mut self.field {
            search.paste(text);
            self.preview_search();
            return true;
        }

        false
    }

    fn handle_list_key(&mut self, key: KeyCode) -> Option<Action> {
        match key {
            KeyCode::Char('/') if self.can_filter() => {
                let query = self.browser.filters().query.clone();
                self.field = Some(Field::Search(Box::new(Search::new(query, self.origin()))));
            }
            KeyCode::Char('f') if self.can_filter() => {
                self.field = Some(Field::Subject(filter::Picker::new(
                    self.browser.filters().subjects().map(str::to_owned),
                    self.browser.subjects(),
                )));
            }
            KeyCode::Char(CLEAR_SAVED_FILTERS_KEY) => {
                self.browser.filter(Filters::default(), &self.saved)
            }
            KeyCode::Char('r') => self.retry_load(),
            KeyCode::Enter if self.empty() => return Some(Action::Browse),
            KeyCode::Enter => return self.openable_paper().cloned().map(Action::OpenPaper),
            _ => self.browser.handle_key(key),
        }

        None
    }

    fn apply_subjects(&mut self) {
        let Some(Field::Subject(picker)) = self.field.take() else {
            return;
        };

        let mut filters = self.browser.filters().clone();
        filters.set_subjects(picker.into_checked());
        self.browser.filter(filters, &self.saved);
    }

    pub(super) fn origin(&self) -> Origin {
        self.browser.origin()
    }

    pub(super) fn restore(&mut self, origin: Origin) {
        self.field = None;
        if !self.empty() {
            self.browser.restore(origin, &self.saved);
        }
    }

    pub(super) fn refresh(&mut self) {
        if self.loading {
            // An earlier read may already have captured membership from before this visit.
            self.refresh_after_load = true;
        } else if self.worker.is_some() {
            self.load();
        }
    }

    pub(super) fn openable_paper(&self) -> Option<&Paper> {
        self.selected_paper()
            .filter(|paper| self.membership_is_current() && !self.removing.contains(&paper.id))
    }

    pub(super) fn selected_paper(&self) -> Option<&Paper> {
        self.browser.selected(&self.saved)
    }

    pub(super) fn click(&mut self, point: Position) -> Option<Action> {
        let control = self
            .controls
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))
            .map(|&(_, key)| key);
        if let Some(key) = control {
            return self.handle_key(key);
        }

        match &mut self.field {
            Some(Field::Subject(picker)) => {
                if picker.select_at(point) {
                    picker.toggle(self.browser.subjects());
                }
            }
            Some(Field::Search(_)) | None => {
                self.browser.select_at(point);
                if self.browser.notes_at(point) {
                    self.field = None;
                    return Some(Action::OpenNotes);
                }
            }
        }

        None
    }

    pub(super) fn cancel_scroll_drag(&mut self) {
        self.browser.cancel_scroll_drag();
        if let Some(Field::Subject(picker)) = &mut self.field {
            picker.cancel_drag();
        }
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        match &mut self.field {
            Some(Field::Subject(picker)) => picker.scroll_mouse(mouse),
            Some(Field::Search(_)) | None => self.browser.scroll_mouse(mouse),
        }
    }

    pub(super) fn saved_count(&self) -> usize {
        self.browser.counts().1
    }

    pub(super) fn can_filter(&self) -> bool {
        self.saved_count() > 0
    }

    pub(super) fn editing_filter(&self) -> bool {
        self.field.is_some()
    }

    pub(super) fn searching(&self) -> bool {
        matches!(self.field, Some(Field::Search(_)))
    }

    fn empty(&self) -> bool {
        self.saved_count() == 0
            && (!self.loading || self.initialized)
            && self.load_error.is_none()
            && self.saved.unreadable_records() == 0
    }

    pub(super) fn hover_actions(&self, frame: &mut ratatui::Frame, hover: &crate::theme::Hover) {
        let controls = self.controls.borrow();
        hover.paint_all(frame, controls.iter().map(|&(area, _)| area));
        if let Some(Field::Subject(picker)) = &self.field {
            picker.hover_rows(frame, hover);
        }
    }

    pub(super) fn begin_frame(&self, behind_settings: bool) {
        self.thumbnails.borrow_mut().begin_frame(behind_settings);
    }

    pub(super) fn hide(&self) {
        self.browser.clear_hits();
        self.controls.borrow_mut().clear();
        if let Some(Field::Subject(picker)) = &self.field {
            picker.clear_hits();
        }
    }

    pub(super) fn remember_pane_sizes(&mut self, sizes: PaneSizes) {
        if let Some(worker) = &mut self.worker {
            worker.pane_save.remember(sizes, Instant::now());
        }
    }

    fn remember_saved_list(&mut self, now: Instant) {
        if !self.initialized {
            return;
        }

        let bookmark = match &self.field {
            Some(Field::Search(search)) => search.previous.bookmark(),
            _ => self.origin().bookmark(),
        };
        if let Some(worker) = &mut self.worker {
            worker.saved_list.remember(bookmark, now);
        }
    }

    pub(super) fn poll(
        &mut self,
        dragging_divider: bool,
        mut on_chat_loaded: impl FnMut(PaperId, Vec<CompletedTurn>),
    ) -> bool {
        let now = Instant::now();
        self.remember_saved_list(now);
        if let Some(worker) = &mut self.worker
            && worker.saved_list.is_due(now)
        {
            worker.submit_saved_list();
        }

        if !dragging_divider
            && let Some(worker) = &mut self.worker
            && worker.pane_save.is_due(now)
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
                Reply::Project(reply) => self.project_replies.push(reply),
                Reply::SavedListWritten => continue,
                Reply::PaneSizesSaved(result) => self.pane_save_failed = result.is_err(),
                Reply::NoteSummaries(result) => {
                    if let Ok(summaries) = result {
                        self.note_summaries = summaries;
                    }
                }
                Reply::Loaded(result) => self.finish_load(result),
                Reply::Queue(reply) => self.finish_queue_job(*reply),
                Reply::Saved(id, result) => self.finish_save(id, result),
                Reply::CachedPdfChecked(id, exists) => {
                    if let Some(check) = &mut self.cached_pdf
                        && check.id == id
                    {
                        check.exists = Some(exists);
                    }
                }
                Reply::Removed(id) => {
                    self.removing.remove(&id);
                    self.write_errors.remove(&id);
                    self.forget_membership(&id);
                }
                Reply::Missing(id) => {
                    self.acknowledge_position_update(&id);
                    if matches!(self.write_errors.get(&id), Some(WriteError::Position(_))) {
                        self.write_errors.remove(&id);
                    }
                    self.forget_membership(&id);
                }
                Reply::RemovalFailed(id, error, saved) => {
                    self.removing.remove(&id);
                    self.removal_error = Some(format!("Could not remove {id}: {error}"));
                    self.reconcile_load(saved);
                }
                Reply::ProgressUpdated(id, result) => self.finish_progress_update(id, result),
                Reply::PositionUpdated(id, result) => self.finish_position_update(id, result),
                Reply::PositionAdvanced(id, record) => self.finish_position_advance(id, record),
                Reply::ChatLoaded(id, result) => {
                    if let Some(turns) = self.finish_chat_load(&id, result) {
                        on_chat_loaded(id, turns);
                    }
                }
                Reply::ChatCheckpointed(id, result) => self.finish_chat_checkpoint(id, result),
            }

            changed = true;
        }

        if changed {
            self.queue.reconcile(&self.saved);
        }
        changed
    }

    pub(super) fn saved(&self) -> &SavedPapers {
        &self.saved
    }

    pub(super) fn queue_job(&mut self, mut job: QueueJob) {
        if !self.queue.begin(&job) {
            return;
        }

        match &mut job {
            QueueJob::Refresh => self.load(),
            QueueJob::SaveAndAdd {
                paper,
                initial_position,
                ..
            } => {
                let id = &paper.id;
                let pending_position = self
                    .pending
                    .get(id)
                    .and_then(|save| save.position_after_save.or(save.initial_position));
                *initial_position = self
                    .note_retry_position(id)
                    .or(*initial_position)
                    .or(pending_position);

                if self.saved.position(id).is_none() && !self.pending.contains_key(id) {
                    let kind = if self.note_membership_failed(id) {
                        SaveKind::Note
                    } else {
                        SaveKind::Metadata
                    };
                    self.pending.insert(
                        id.clone(),
                        PendingSave {
                            kind,
                            for_queue: true,
                            initial_position: *initial_position,
                            position_after_save: None,
                        },
                    );
                }
            }
            _ => {}
        }

        if !self.send(Request::Queue(job.clone())) {
            self.finish_queue_job(QueueReply {
                job,
                saved: None,
                result: Err(io::Error::other(WORKER_UNAVAILABLE)),
            });
        }
    }

    fn finish_queue_job(&mut self, reply: QueueReply) {
        let target = reply.job.add_target().cloned();
        let conflict = reply.result.as_ref().is_ok_and(|snapshot| {
            matches!(snapshot.outcome, super::research::QueueOutcome::Conflict)
        });
        let lost_membership = target.is_some()
            && reply
                .result
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        let saved = self.queue.finish(reply);

        if let Some(id) = target {
            self.finish_queue_membership(id, saved);
        }
        if conflict || lost_membership {
            self.refresh();
        }
    }

    fn finish_queue_membership(&mut self, id: PaperId, saved: Option<SaveOutcome>) {
        let pending_here = self.pending.get(&id).is_some_and(|save| save.for_queue);
        match (pending_here, saved) {
            (true, Some(outcome)) => self.finish_save(id, Ok(outcome)),
            (false, Some(outcome)) => {
                let resume = self.note_retry_position(&id);
                if self.membership_error(&id).is_some() {
                    self.write_errors.remove(&id);
                }
                self.install_save(outcome, resume);
            }
            (true, None) => {
                let pending = self
                    .pending
                    .remove(&id)
                    .expect("This queue job owns the pending save");
                if pending.kind == SaveKind::Note {
                    let resume = pending.position_after_save.or(pending.initial_position);
                    self.write_errors
                        .insert(id, WriteError::NoteMembership(resume));
                }
            }
            (false, None) => {}
        }
    }

    pub(super) fn refresh_note_summaries(&self) {
        self.send(Request::NoteSummaries);
    }

    pub(super) fn request_notes(
        &self,
        results: std::sync::mpsc::Sender<super::all_notes::Catalog>,
    ) {
        self.send(Request::Notes(results));
    }

    pub(super) fn request_projects(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send(Request::LoadProjects).is_ok())
    }

    pub(super) fn write_project(&self, write: ProjectWrite) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send(Request::WriteProject(write)).is_ok())
    }

    pub(super) fn write_question(&self, mutation: QuestionMutation<ProjectId>) -> bool {
        self.worker.as_ref().is_some_and(|worker| {
            worker
                .requests
                .send(Request::WriteQuestion(mutation))
                .is_ok()
        })
    }

    pub(super) fn take_project_replies(&mut self) -> Vec<ProjectReply> {
        std::mem::take(&mut self.project_replies)
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading
    }

    pub(super) fn take_initial_empty(&mut self) -> bool {
        std::mem::take(&mut self.initial_empty)
    }

    pub(super) fn is_refreshing(&self) -> bool {
        self.loading && self.initialized
    }

    pub(super) fn can_retry(&self) -> bool {
        !self.loading && (self.load_error.is_some() || self.saved.unreadable_records() > 0)
    }

    pub(super) fn retry_load(&mut self) {
        if self.can_retry() {
            self.load();
        }
    }

    pub(super) fn position(&self, id: &PaperId) -> ReadingPosition {
        self.positions
            .get(id)
            .map(|position| position.latest)
            .or_else(|| self.saved.position(id))
            .unwrap_or_default()
    }

    pub(super) fn resume_page(&self, id: &PaperId) -> Option<usize> {
        let position = self.position(id);
        (position != ReadingPosition::default()).then_some(position.page)
    }

    pub(super) fn open_label(&self, id: &PaperId) -> Cow<'static, str> {
        match self.resume_page(id) {
            Some(page) => Cow::Owned(format!("Resume p. {page}")),
            None => Cow::Borrowed("Open"),
        }
    }

    pub(super) fn save(&mut self, paper: Paper, position: ReadingPosition) {
        self.submit_save(paper, Some(position), SaveKind::Position);
    }

    pub(super) fn ensure_saved(&mut self, paper: Paper, initial_position: Option<ReadingPosition>) {
        self.submit_save(paper, initial_position, SaveKind::Metadata);
    }

    pub(super) fn ensure_saved_from_note(
        &mut self,
        paper: Paper,
        initial_position: Option<ReadingPosition>,
    ) {
        let position = self.note_retry_position(&paper.id).or(initial_position);
        self.submit_save(paper, position, SaveKind::Note);
    }

    pub(super) fn note_retry_position(&self, id: &PaperId) -> Option<ReadingPosition> {
        match self.write_errors.get(id) {
            Some(WriteError::NoteMembership(position)) => *position,
            _ => None,
        }
    }

    fn submit_save(&mut self, paper: Paper, position: Option<ReadingPosition>, kind: SaveKind) {
        let id = paper.id.clone();
        if let Some(pending) = self.pending.get_mut(&id) {
            if kind == SaveKind::Note {
                pending.kind = kind;
                pending.initial_position = pending.initial_position.or(position);
            }
            return;
        }
        if kind == SaveKind::Position
            && let Some(position) = position
        {
            self.positions.entry(id.clone()).or_default().latest = position;
        }

        let request = match (kind, position) {
            (SaveKind::Metadata | SaveKind::Note, Some(initial)) => {
                Request::EnsureSavedAt(paper, initial)
            }
            _ => Request::Save { paper, position },
        };
        if self.send(request) {
            self.write_errors.remove(&id);
            self.pending.insert(
                id,
                PendingSave {
                    kind,
                    for_queue: false,
                    initial_position: position,
                    position_after_save: None,
                },
            );
        } else {
            self.record_save_failure(id, Some(kind), position, WORKER_UNAVAILABLE);
        }
    }

    fn finish_save(&mut self, id: PaperId, result: io::Result<SaveOutcome>) {
        let pending = self.pending.remove(&id);
        let kind = pending.as_ref().map(|save| save.kind);
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let position =
                    pending.and_then(|save| save.position_after_save.or(save.initial_position));
                self.record_save_failure(id, kind, position, &error.to_string());
                return;
            }
        };

        if matches!(kind, Some(SaveKind::Metadata | SaveKind::Note))
            && !self.position_update_pending(&id)
        {
            self.positions.remove(&id);
        }
        self.write_errors.remove(&id);

        let resume = pending.and_then(|save| save.position_after_save);
        self.install_save(outcome, resume);
    }

    fn install_save(&mut self, outcome: SaveOutcome, resume: Option<ReadingPosition>) {
        let record = outcome.record;
        if outcome.created
            && let Some(position) = resume
            && position != record.position
        {
            let request = Request::AdvancePosition(record.clone(), position);
            self.submit_position_update(&record.paper.id, position, request);
        }

        self.saved.insert(record);
        self.refresh_browser();
    }

    fn record_save_failure(
        &mut self,
        id: PaperId,
        kind: Option<SaveKind>,
        position: Option<ReadingPosition>,
        error: &str,
    ) {
        let failure = if kind == Some(SaveKind::Note) {
            WriteError::NoteMembership(position)
        } else {
            WriteError::Save(format!("Bookmark failed: {error}"))
        };
        self.write_errors.insert(id, failure);
    }

    pub(super) fn note_membership_failed(&self, id: &PaperId) -> bool {
        matches!(
            self.write_errors.get(id),
            Some(WriteError::NoteMembership(_))
        )
    }

    pub(super) fn needs_note_membership(&self, id: &PaperId) -> bool {
        self.saved.position(id).is_none()
            && !self.removing.contains(id)
            && !self.note_membership_failed(id)
    }

    pub(super) fn note_membership_pending(&self, id: &PaperId) -> bool {
        self.pending
            .get(id)
            .is_some_and(|save| save.kind == SaveKind::Note)
    }

    pub(super) fn notes_waiting_for_membership(&self) -> Vec<PaperId> {
        self.pending
            .iter()
            .filter(|(_, save)| save.kind == SaveKind::Note)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn has_positions_waiting_for_membership(&self) -> bool {
        self.pending
            .values()
            .any(|save| save.position_after_save.is_some())
    }

    pub(super) fn can_remove(&self, id: &PaperId) -> bool {
        self.membership_is_current()
            && !self.removing.contains(id)
            && !self.pending.contains_key(id)
    }

    fn membership_is_current(&self) -> bool {
        !self.loading && self.load_error.is_none()
    }

    pub(super) fn remove(&mut self, id: PaperId, expected: SavedMemberships) {
        if self.send(Request::Remove(id.clone(), expected)) {
            self.removing.insert(id);
            self.removal_error = None;
        } else {
            self.removal_error = Some(format!("Could not remove {id}: {WORKER_UNAVAILABLE}"));
        }
    }

    fn finish_load(&mut self, result: io::Result<SavedPapers>) {
        self.loading = false;

        if std::mem::take(&mut self.refresh_after_load) {
            self.load();
        } else {
            self.reconcile_load(result);
        }
    }

    fn reconcile_load(&mut self, result: io::Result<SavedPapers>) {
        match result {
            Ok(saved) => {
                if !self.initialized {
                    self.initial_empty =
                        saved.entries().is_empty() && saved.unreadable_records() == 0;
                }

                self.positions.retain(|id, position| {
                    // A read can finish ahead of a newly queued write. Keep its local
                    // value until the worker acknowledges it and a later read sees disk.
                    let writing = self.pending.contains_key(id) || position.updates_in_flight > 0;
                    let failed = self.write_errors.contains_key(id);
                    writing || (failed && saved.position(id).is_some())
                });
                self.saved = saved;
                self.refresh_browser();
                if let Some(bookmark) = self.restore_bookmark.take() {
                    self.browser.restore_bookmark(bookmark, &self.saved);
                }
                self.initialized = true;
                self.load_error = None;
            }
            Err(error) => self.load_error = Some(format!("Could not load saved papers: {error}")),
        }
    }

    fn forget_membership(&mut self, id: &PaperId) {
        self.saved.remove(id);
        self.refresh_browser();

        // A queued write can target an edition that another session has just re-saved.
        if !self.pending.contains_key(id) && !self.position_update_pending(id) {
            self.positions.remove(id);
        }
    }

    fn refresh_browser(&mut self) {
        let subject_selection = match &self.field {
            Some(Field::Subject(picker)) => picker
                .focused_subject(self.browser.subjects())
                .map(str::to_owned),
            _ => None,
        };
        self.browser.refresh(&self.saved);

        if self.saved_count() == 0 && self.saved.unreadable_records() == 0 {
            self.field = None;
            self.browser.filter(Filters::default(), &self.saved);
            return;
        }

        if let Some(Field::Subject(picker)) = &mut self.field {
            picker.refresh(subject_selection.as_deref(), self.browser.subjects());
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
        let saved_or_saving = self.saved.position(id).is_some() || self.pending.contains_key(id);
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
        if let Some(save) = self.pending.get_mut(id)
            && save.kind != SaveKind::Position
        {
            // A preview can advance while its membership write is blocked.
            save.position_after_save = Some(position);
            return;
        }

        if self.saved.position(id).is_none()
            && let Some(WriteError::NoteMembership(latest)) = self.write_errors.get_mut(id)
        {
            *latest = Some(position);
            return;
        }

        let saved_or_saving = self.saved.position(id).is_some() || self.pending.contains_key(id);
        if !saved_or_saving || self.position(id) == position {
            return;
        }

        let request = Request::UpdatePosition(id.clone(), position);
        self.submit_position_update(id, position, request);
    }

    pub(super) fn record_page(&mut self, id: &PaperId, page: usize, page_count: usize) {
        let Some(progress) = self.saved.progress_mut(id) else {
            return;
        };
        if progress.viewed.contains(&page) || self.queue.is_finished(id) {
            return;
        }

        let request = Request::RecordPage {
            id: id.clone(),
            page,
            page_count,
        };
        if !self.send(request) {
            let error = io::Error::other(WORKER_UNAVAILABLE);
            self.finish_progress_update(id.clone(), Err(error));
        }
    }

    fn finish_progress_update(&mut self, id: PaperId, result: io::Result<Option<ReadingProgress>>) {
        match result {
            Ok(Some(progress)) => {
                if let Some(current) = self.saved.progress_mut(&id) {
                    *current = progress;
                }
                if matches!(self.write_errors.get(&id), Some(WriteError::Progress(_))) {
                    self.write_errors.remove(&id);
                }
            }
            Ok(None) => self.forget_membership(&id),
            Err(error) => {
                let message = format!("Could not save reading progress: {error}");
                self.write_errors.insert(id, WriteError::Progress(message));
            }
        }
    }

    fn submit_position_update(
        &mut self,
        id: &PaperId,
        position: ReadingPosition,
        request: Request,
    ) {
        let sent = self.send(request);
        let local = self.positions.entry(id.clone()).or_default();
        local.latest = position;

        if sent {
            local.updates_in_flight += 1;
        } else {
            let message = format!("Could not save reading position: {WORKER_UNAVAILABLE}");
            self.write_errors
                .insert(id.clone(), WriteError::Position(message));
        }
    }

    fn position_update_pending(&self, id: &PaperId) -> bool {
        self.positions
            .get(id)
            .is_some_and(|position| position.updates_in_flight > 0)
    }

    fn finish_position_advance(&mut self, id: PaperId, record: SavedPaper) {
        self.finish_position_update(id.clone(), Ok(()));
        if !self.pending.contains_key(&id) && !self.position_update_pending(&id) {
            self.positions.remove(&id);
        }

        self.saved.insert(record);
        self.refresh_browser();
    }

    fn finish_position_update(&mut self, id: PaperId, result: io::Result<()>) {
        self.acknowledge_position_update(&id);
        if let Err(error) = result {
            let message = format!("Could not save reading position: {error}");
            self.write_errors.insert(id, WriteError::Position(message));
        } else if matches!(self.write_errors.get(&id), Some(WriteError::Position(_))) {
            self.write_errors.remove(&id);
        }
    }

    fn acknowledge_position_update(&mut self, id: &PaperId) {
        if let Some(position) = self.positions.get_mut(id) {
            position.updates_in_flight -= 1;
        }
    }

    pub(super) fn save_status(&self, id: &PaperId) -> Option<&'static str> {
        if self.pending.contains_key(id) {
            Some("Saving…")
        } else if self.removing.contains(id) {
            Some("Removing…")
        } else if self.saved.position(id).is_some() {
            Some(SAVED_STATUS)
        } else {
            None
        }
    }

    pub(super) fn observe_cached_pdf(&mut self, id: &PaperId, path: PathBuf, now: Instant) {
        let previous = self.cached_pdf.as_ref().filter(|check| &check.id == id);
        if previous
            .is_some_and(|check| now.duration_since(check.checked_at) < PDF_AVAILABILITY_INTERVAL)
        {
            return;
        }

        let exists = previous.and_then(|check| check.exists);
        if self.send(Request::CheckCachedPdf(id.clone(), path)) {
            self.cached_pdf = Some(CachedPdfCheck {
                id: id.clone(),
                checked_at: now,
                exists,
            });
        }
    }

    pub(super) fn browse_save_status(&self, id: &PaperId) -> Option<&'static str> {
        let status = self.save_status(id)?;
        let needs_pdf = self
            .cached_pdf
            .as_ref()
            .is_some_and(|check| &check.id == id && check.exists == Some(false));
        if status == SAVED_STATUS && needs_pdf {
            Some("Saved. PDF downloads on open")
        } else {
            Some(status)
        }
    }

    pub(super) fn membership_error(&self, id: &PaperId) -> Option<&str> {
        match self.write_errors.get(id) {
            Some(WriteError::Save(message)) => Some(message),
            Some(WriteError::NoteMembership(_)) => Some(NOTE_MEMBERSHIP_ERROR),
            _ => None,
        }
    }

    pub(super) fn write_error(&self, id: &PaperId) -> Option<&str> {
        if self.note_membership_failed(id) {
            return Some(NOTE_MEMBERSHIP_ERROR);
        }
        if let Some(
            WriteError::Save(message)
            | WriteError::Position(message)
            | WriteError::Progress(message),
        ) = self.write_errors.get(id)
        {
            return Some(message);
        }

        match self.chat_checkpoints.get(id)?.error.as_ref()? {
            ChatError::Load(message) | ChatError::Conflict(message) | ChatError::Write(message) => {
                Some(message)
            }
        }
    }

    fn load(&mut self) {
        if self.loading {
            return;
        }

        self.loading = self.send(Request::Load);
        if !self.loading {
            self.load_error = Some(format!("Could not load saved papers: {WORKER_UNAVAILABLE}"));
        }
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
    use std::time::Duration;

    #[test]
    fn unique_pages_survive_resume_writes_and_never_recreate_removed_editions() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::new(directory.path().to_owned());
        let other_session = Library::new(directory.path().to_owned());
        let feed = include_str!("../../tests/fixtures/arxiv/papers.xml");
        let paper = parse_feed(feed).unwrap().remove(0);
        let id = paper.id.clone();
        let first = library.ensure_saved(paper.clone()).unwrap();
        let resume = ReadingPosition {
            page: 9,
            ..ReadingPosition::default()
        };

        library.record_page(&id, 2, 10).unwrap();
        other_session.advance_position_from(&first, resume).unwrap();
        other_session.record_page(&id, 7, 10).unwrap();
        library.record_page(&id, 2, 10).unwrap();

        let saved = library.load().unwrap();
        assert_eq!(saved.position(&id), Some(resume));
        let updated = library.save(paper, ReadingPosition::default()).unwrap();
        assert_eq!(updated.progress.page_count, 10);
        assert_eq!(updated.progress.viewed, [2, 7].into());

        library.remove(&id).unwrap();
        assert_eq!(other_session.record_page(&id, 1, 10).unwrap(), None);
        assert!(library.load().unwrap().entries().is_empty());
    }

    #[test]
    fn a_library_read_preserves_position_updates_queued_behind_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_owned();
        let library = Library::new(path.clone());
        let feed = include_str!("../../tests/fixtures/arxiv/papers.xml");
        let paper = parse_feed(feed).unwrap().remove(0);
        let id = paper.id.clone();
        let old = ReadingPosition::default();
        let next = ReadingPosition { page: 2, ..old };
        let latest = ReadingPosition { page: 3, ..old };
        let worker_deadline = Duration::from_secs(5);
        library.save(paper, old).unwrap();

        let mut dashboard = Dashboard::new(
            path.clone(),
            PaneSizes::path(&path),
            PaneSizes::default(),
            PdfCache::new(path.join("pdf")),
        )
        .unwrap();
        let replies = &dashboard.worker.as_ref().unwrap().replies;
        let Reply::Loaded(initial) = replies.recv_timeout(worker_deadline).unwrap() else {
            panic!("Expected the initial library read");
        };
        let Reply::Queue(queue) = replies.recv_timeout(worker_deadline).unwrap() else {
            panic!("Expected the initial reading queue read");
        };
        dashboard.finish_load(initial);
        dashboard.queue.finish(*queue);

        dashboard.refresh();
        dashboard.update_position(&id, next);
        dashboard.update_position(&id, latest);

        let replies = &dashboard.worker.as_ref().unwrap().replies;
        let Reply::Loaded(before_updates) = replies.recv_timeout(worker_deadline).unwrap() else {
            panic!("Expected the refresh read before the position writes");
        };
        assert_eq!(before_updates.as_ref().unwrap().position(&id), Some(old));
        dashboard.finish_load(before_updates);
        assert_eq!(dashboard.position(&id), latest);
    }

    #[test]
    fn movement_during_first_save_applies_only_to_membership_created_here() {
        let feed = include_str!("../../tests/fixtures/arxiv/papers.xml");
        let paper = parse_feed(feed).unwrap().remove(0);
        let id = &paper.id;
        let mut next_edition = paper.clone();
        let next_version = std::num::NonZeroU32::new(id.version().unwrap().get() + 1).unwrap();
        next_edition.id = PaperId::new(id.work_id(), next_version);

        let start = ReadingPosition::default();
        let intermediate = ReadingPosition { page: 2, ..start };
        let latest = ReadingPosition { page: 3, ..start };
        let competing_position = ReadingPosition {
            page: 9,
            pdf_scroll_row: 6,
            pdf_scroll_page_rows: 42,
        };
        let worker_deadline = Duration::from_secs(5);
        let poll_interval = Duration::from_millis(5);

        for competing_save in [false, true] {
            let profile = tempfile::tempdir().unwrap();
            let path = profile.path().to_owned();
            let library = Library::new(path.clone());
            let neighboring_record = library
                .save(next_edition.clone(), competing_position)
                .unwrap();

            let mut dashboard = Dashboard::new(
                path.clone(),
                PaneSizes::path(&path),
                PaneSizes::default(),
                PdfCache::new(path.join("pdf")),
            )
            .unwrap();
            let replies = &dashboard.worker.as_ref().unwrap().replies;
            let Reply::Loaded(initial) = replies.recv_timeout(worker_deadline).unwrap() else {
                panic!("Expected the initial library read");
            };
            dashboard.finish_load(initial);

            let other_record = if competing_save {
                let mut other_paper = paper.clone();
                other_paper.title = "Metadata from the other client".into();
                Some(library.save(other_paper, competing_position).unwrap())
            } else {
                None
            };

            dashboard.ensure_saved(paper.clone(), Some(start));
            dashboard.update_position(id, intermediate);
            dashboard.update_position(id, latest);

            let deadline = Instant::now() + worker_deadline;
            while dashboard.pending.contains_key(id) {
                assert!(Instant::now() < deadline, "Membership remained pending");
                dashboard.poll(false, |_, _| {});
                std::thread::sleep(poll_interval);
            }
            drop(dashboard);

            let saved = library.load().unwrap();
            assert_eq!(saved.entries().len(), 2);
            assert!(saved.entries().contains(&neighboring_record));
            if let Some(other_record) = other_record {
                assert!(saved.entries().contains(&other_record));
            } else {
                assert_eq!(saved.position(id), Some(latest));
            }
        }
    }

    #[test]
    fn first_save_movement_keeps_a_record_changed_before_the_position_write() {
        let feed = include_str!("../../tests/fixtures/arxiv/papers.xml");
        let paper = parse_feed(feed).unwrap().remove(0);
        let profile = tempfile::tempdir().unwrap();
        let library = Library::new(profile.path().to_owned());
        let other_client = Library::new(profile.path().to_owned());
        let initial = ReadingPosition::default();
        let latest = ReadingPosition { page: 3, ..initial };
        let competing_position = ReadingPosition {
            page: 9,
            pdf_scroll_row: 6,
            pdf_scroll_page_rows: 42,
        };

        let written = library.ensure_saved_at(paper.clone(), initial).unwrap();
        let competing = other_client.save(paper, competing_position).unwrap();
        let current = library
            .advance_position_from(&written.record, latest)
            .unwrap();

        assert_eq!(current.as_ref(), Some(&competing));
        assert_eq!(library.load().unwrap().entries(), &[competing]);
    }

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
        let worker = LibraryWorker::start(
            library,
            chats,
            sizes_path,
            PaneSizes::default(),
            PdfCache::new(directory.path().join("pdf")),
        )
        .unwrap();
        let mut dashboard = Dashboard::default();
        dashboard.saved = saved;
        dashboard.worker = Some(worker);

        // Only the membership write fails. The separate conversation store is writable.
        let lock = directory.path().join(".lock");
        fs::remove_file(&lock).unwrap();
        fs::create_dir(lock).unwrap();
        let turn = CompletedTurn {
            question: "Which page has the figure?".into(),
            answer: "The first page.".into(),
            cited_pages: vec![1],
        };

        dashboard.remove(id.clone(), SavedMemberships::default());
        dashboard.checkpoint_chat(&id, std::slice::from_ref(&turn));
        drop(dashboard);

        let chats = ConversationStorage::new(directory.path());
        assert_eq!(chats.load(&id).unwrap(), [turn]);
    }
}
