mod actions;
mod all_notes;
mod confirmation;
mod discovery;
pub mod inbox;
mod input;
mod keybindings;
mod library;
mod library_worker;
mod navigation;
mod notebook;
mod notebook_capture;
mod notebook_routes;
mod notebook_sources;
mod notebook_store;
mod notes;
mod pane_navigation;
mod paper_side;
mod pdf_loading;
mod pdf_loads;
mod projects;
mod question_routes;
pub mod questions;
mod queue;
mod queue_worker;
mod reader;
mod reading_progress;
pub mod research;
mod settings;
mod shortcut_help;
mod sidebar;
mod terminal_icons;
mod text;
mod view;
mod workspace_state;

#[cfg(test)]
mod graphics_tests;

use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use directories::ProjectDirs;
use ratatui::{Frame, layout::Rect};

use crate::assistant::{Assistant, AssistantTransport, Findings, PaperEvidence, ReplyUpdate};
use crate::discovery::{Completion, Request};
use crate::library::ReadingPosition;
use crate::page_graphics::PageGraphics;
use crate::paper::{Paper, PaperId};
use crate::pdf::{PdfCache, PdfDocument};
use confirmation::Confirmation;
use keybindings::Prefix;
use navigation::{BrowseVisit, ReaderOrigin};
use notes::Notes;
use pane_navigation::PaneDrag;
use pdf_loads::{LoadMode, PdfLoads};
pub use settings::EditorInputMode;
use settings::{EditorSettings, SettingsDialog};
use shortcut_help::ShortcutHelp;
use sidebar::{Destination, Sidebar};
use workspace_state::PaneSizes;

// Only gate the workspace UI. Projects and notebook citations always retain their sources.
const PROJECT_QUESTIONS_ENABLED: bool = cfg!(feature = "project-questions");

pub struct Workspace {
    sidebar: Sidebar,
    wide_tree_visible: bool,
    screen: Cell<Rect>,
    reader_pane: Cell<Rect>,
    hover: RefCell<crate::theme::Hover>,
    pane_sizes: PaneSizes,
    pane_drag: Option<PaneDrag>,
    zoom: Option<Focus>,
    prefix: Prefix,
    settings: Option<SettingsDialog>,
    editor_settings: EditorSettings,
    editor_settings_path: Option<PathBuf>,
    shortcuts: Option<ShortcutHelp>,
    actions: Option<actions::Menu>,
    confirmation: Option<Confirmation>,
    quit_confirmed: bool,
    pending_quit: Option<PendingQuit>,
    destination: Destination,
    browse: Option<BrowseVisit>,
    reader_origin: Option<ReaderOrigin>,
    focus: Cell<Focus>,
    last_work_pane: Focus,
    dashboard: library::Dashboard,
    questions: questions::QuestionWorkspace<crate::projects::ProjectId>,
    project_ui: projects::ProjectUi,
    project_papers: projects::ProjectPapers,
    discovery: discovery::Discovery,
    inbox: inbox::session::Inbox,
    reader: Option<reader::Reader>,
    terminal_focused: bool,
    page_visit: Option<reading_progress::PageVisit>,
    pdf_loads: Option<PdfLoads>,
    pdf_loading: pdf_loading::PdfLoading,
    graphics: RefCell<PageGraphics>,
    assistant: Assistant,
    all_notes: all_notes::AllNotes,
    notes: Notes,
    notebook: notebook::Notebook,
    citation: Option<notebook_routes::CitationPdf>,
    notebook_origin: Option<navigation::NotebookOrigin>,
}

struct PendingQuit {
    notes: Vec<PaperId>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            sidebar: Sidebar::default(),
            wide_tree_visible: true,
            screen: Cell::default(),
            reader_pane: Cell::default(),
            hover: RefCell::default(),
            pane_sizes: PaneSizes::default(),
            pane_drag: None,
            zoom: None,
            prefix: Prefix::default(),
            settings: None,
            editor_settings: EditorSettings::default(),
            editor_settings_path: None,
            shortcuts: None,
            actions: None,
            confirmation: None,
            quit_confirmed: false,
            pending_quit: None,
            destination: Destination::Saved,
            browse: None,
            reader_origin: None,
            focus: Cell::default(),
            last_work_pane: Focus::Content,
            dashboard: library::Dashboard::default(),
            questions: questions::QuestionWorkspace::default(),
            project_ui: projects::ProjectUi::default(),
            project_papers: projects::ProjectPapers::default(),
            discovery: discovery::Discovery::default(),
            inbox: inbox::session::Inbox::default(),
            reader: None,
            terminal_focused: true,
            page_visit: None,
            pdf_loads: None,
            pdf_loading: pdf_loading::PdfLoading::default(),
            graphics: RefCell::default(),
            assistant: Assistant::default(),
            all_notes: all_notes::AllNotes::default(),
            notes: Notes::default(),
            notebook: notebook::Notebook::default(),
            citation: None,
            notebook_origin: None,
        }
    }
}

impl Workspace {
    pub fn local() -> io::Result<Self> {
        let directories = ProjectDirs::from("", "", "didakt")
            .ok_or_else(|| io::Error::other("Could not locate Didakt's local data directories"))?;

        Self::with_profile(
            directories.data_local_dir().join("library"),
            directories.cache_dir().join("pdf"),
        )
    }

    pub fn with_profile(library_dir: PathBuf, cache_dir: PathBuf) -> io::Result<Self> {
        let assistant = Assistant::with_profile(library_dir.join("assistant/provider.json"));
        let all_notes = all_notes::AllNotes::with_profile(&library_dir, &cache_dir);
        let notes = Notes::with_profile(&library_dir, &cache_dir);
        let cache = PdfCache::new(cache_dir);
        let mut discovery = discovery::Discovery::with_profile(&library_dir);
        *discovery.preview.get_mut() = discovery::preview::Preview::with_cache(cache.clone());

        let sizes_path = PaneSizes::path(&library_dir);
        let pane_sizes = workspace_state::load(&sizes_path);
        let settings_path = EditorSettings::path(&library_dir);
        let editor_settings = workspace_state::load(&settings_path);

        let notebook = notebook::Notebook::in_profile(library_dir.clone());
        let inbox = inbox::session::Inbox::with_profile(&library_dir, cache.clone())?;
        let dashboard =
            library::Dashboard::new(library_dir, sizes_path, pane_sizes, cache.clone())?;
        dashboard.refresh_note_summaries();
        dashboard.request_projects();
        Ok(Self {
            all_notes,
            notes,
            notebook,
            inbox,
            dashboard,
            pane_sizes,
            editor_settings,
            editor_settings_path: Some(settings_path),
            pdf_loads: Some(PdfLoads::new(cache)),
            discovery,
            assistant,
            ..Self::default()
        })
    }

    /// Substitute a transport for an isolated profile or deterministic session.
    pub fn with_assistant_transport(mut self, transport: impl AssistantTransport) -> Self {
        self.assistant.set_transport(transport);

        self
    }

    /// Detect PDF graphics before entering the terminal event loop.
    pub fn detect_pdf_graphics(&mut self) {
        let graphics = PageGraphics::detect();
        self.discovery
            .preview
            .get_mut()
            .set_renderer(graphics.thumbnail_renderer());
        self.dashboard
            .thumbnails
            .get_mut()
            .set_renderer(graphics.thumbnail_renderer());
        *self.graphics.get_mut() = graphics;
    }

    /// Let Ghostty synchronize the reader directly. Asking tmux to synchronize
    /// repaints the entire window even when only the page origin has moved.
    pub fn draw_synchronized<W: Write>(
        &mut self,
        writer: &mut W,
        draw: impl FnOnce(&mut Self, &mut W) -> io::Result<()>,
    ) -> io::Result<()> {
        let passthrough = self.reader.is_some()
            && self.browse.is_none()
            && !self.overlay_open()
            && self.graphics.borrow().uses_ghostty_tmux();

        crate::page_graphics::sync_frame(writer, passthrough, |writer| draw(self, writer))
    }

    pub fn pdf_graphics_pending(&self) -> bool {
        self.graphics.borrow().is_pending()
            || self.dashboard.thumbnails.borrow().is_pending()
            || self.discovery.preview.borrow().is_pending()
    }

    pub fn assistant_reply_pending(&self) -> bool {
        self.assistant.is_pending() || self.discovery.findings_pending()
    }

    pub fn flush_pdf_graphics(&mut self, writer: &mut impl Write) -> io::Result<()> {
        self.graphics.get_mut().flush(writer)?;
        self.discovery.preview.get_mut().flush_retired(writer)?;
        self.dashboard.thumbnails.get_mut().flush(writer)
    }

    pub fn recover_pdf_uploads(&mut self, writer: &mut impl Write) -> io::Result<bool> {
        self.graphics.get_mut().recover_uploads(writer)
    }

    /// Record the reading position after the terminal publishes the frame.
    pub fn record_pdf_presentation(&mut self) {
        if self.browse.is_some() || self.overlay_open() {
            return;
        }

        let Some(reader) = &mut self.reader else {
            return;
        };

        if !reader.tracks_reading_position()
            || self
                .reader_origin
                .as_ref()
                .and_then(ReaderOrigin::notebook_source)
                .is_some()
        {
            return;
        }

        // A resize can change a displayed row without moving the reader's requested anchor.
        let requested = reader.position;
        if requested == reader.last_presented_request {
            return;
        }

        // During a cold turn the graphics can still show the last requested page.
        let Some(displayed) = self
            .graphics
            .get_mut()
            .displayed_resume_position_for(requested)
        else {
            return;
        };
        reader.last_presented_request = requested;

        self.dashboard.update_position(&reader.paper.id, displayed);
    }

    pub fn stop_pdf_graphics(&mut self, writer: &mut impl Write) -> io::Result<()> {
        let reader = self.graphics.get_mut().shutdown(writer);
        let preview = self.discovery.preview.get_mut().shutdown(writer);
        let thumbnails = self.dashboard.thumbnails.get_mut().shutdown(writer);

        reader.and(preview).and(thumbnails)
    }

    /// Open a paper in the reading workspace.
    pub fn open(&mut self, paper: Paper) {
        if !self.prepare_paper_change() {
            return;
        }

        self.dismiss_browse();
        self.destination = Destination::Saved;
        self.start_reader(paper, ReaderOrigin::Saved(self.dashboard.origin()));
    }

    fn start_reader(&mut self, paper: Paper, origin: ReaderOrigin) {
        self.start_reader_instance(reader::Reader::new(paper), origin);
    }

    fn start_reader_instance(&mut self, mut reader: reader::Reader, origin: ReaderOrigin) {
        self.project_ui.clear_feedback();
        self.page_visit = None;
        self.reader_origin = Some(origin);
        self.zoom = None;
        self.assistant.select_paper(None);
        self.graphics.get_mut().clear();

        if let Some(loads) = &mut self.pdf_loads {
            loads.request(&reader.paper, LoadMode::Open);
        } else {
            let error = io::Error::other("PDF cache is unavailable.");
            reader.finish_open(Err(error), ReadingPosition::default());
        }

        self.reader = Some(reader);
        self.focus_pane(Focus::Content);
    }

    /// Persist edits before leaving the terminal.
    pub fn finish_notes(&mut self) -> io::Result<()> {
        let detached = self.all_notes.editor.finish();
        self.notes
            .finish()
            .and(self.notebook.finish())
            .and(detached)?;
        self.ensure_noted_paper();
        Ok(())
    }

    /// Keep the current paper and surface its draft if a write fails.
    pub fn flush_notes_before_leaving(&mut self) -> bool {
        if self.all_notes.editing() && !self.finish_note_edit() {
            self.dismiss_browse();
            self.focus_pane(Focus::Content);
            return false;
        }

        if !self.notebook.ready_to_leave() {
            if self.notebook_screen() && self.notebook.is_editing() {
                self.focus_pane(Focus::Content);
            }
            return false;
        }

        if self.notes.flush().is_ok() {
            self.ensure_noted_paper();
            if self.reader.is_some() {
                self.dashboard.refresh_note_summaries();
            }
            return true;
        }

        self.dismiss_browse();
        self.shortcuts = None;
        self.notes.visible = true;
        self.focus_pane(Focus::Assistant);
        false
    }

    /// Wait for membership before closing if it carries a note or reading progress.
    pub fn flush_notes_before_quitting(&mut self) -> bool {
        if !self.flush_notes_before_leaving() {
            return false;
        }

        let notes = self.dashboard.notes_waiting_for_membership();
        if !notes.is_empty() || self.dashboard.has_positions_waiting_for_membership() {
            self.pending_quit = Some(PendingQuit { notes });
            return false;
        }

        true
    }

    fn prepare_paper_change(&mut self) -> bool {
        if !self.flush_notes_before_leaving() {
            return false;
        }

        self.notes.detach();
        true
    }

    /// The active paper, its cached PDF, and the current physical reading position.
    pub fn active_document(&self) -> Option<(&Paper, &PdfDocument, ReadingPosition)> {
        self.reader.as_ref().and_then(ready_document)
    }

    /// Apply completed background work and report whether the terminal needs to redraw.
    pub fn poll(&mut self) -> bool {
        let now = Instant::now();
        self.poll_reading_progress(now);

        let dashboard_changed = self.poll_library();
        if dashboard_changed {
            self.poll_projects();
        }
        self.finish_pending_quit();
        let browse_started = self.dashboard.take_initial_empty()
            && self.reader.is_none()
            && self.browse.is_none()
            && self.destination == Destination::Saved;
        if browse_started {
            self.start_in_browse();
        }
        self.poll_selected_pdf_availability(now);

        let preview_visible = self.browse.is_some() || self.inbox_screen();
        let preview = self.discovery.preview.get_mut();
        if !preview_visible {
            preview.hide();
        }
        let preview_changed = preview.poll(now);
        let thumbnails_changed = self.dashboard.thumbnails.get_mut().poll();
        let graphics_changed = self.graphics.get_mut().poll();
        let citation_changed = self.poll_citation();
        let reader_changed = self.citation.is_none() && self.poll_reader();

        if dashboard_changed || reader_changed {
            self.load_reader_chat(reader_changed);
        }
        let assistant_changed = self.poll_assistant();
        let detached_changed = self.all_notes.editor.poll(now);
        // The catalog can arrive before the saved titles needed for imported notes.
        let catalog_changed =
            !self.dashboard.is_loading() && self.all_notes.poll(self.dashboard.saved());
        let notes_changed = self.notes.poll(now);
        let notebook_changed = self.notebook.poll(now);
        if notebook_changed && let Some(source) = self.notebook.take_saved_source() {
            self.open_notebook_source(source);
        }

        self.ensure_noted_paper();
        let chat_progress_changed =
            self.assistant.advance_progress(now) && self.chat_feedback_visible();
        let findings_changed = self.discovery.poll_findings(now);
        let favorites_changed = self.discovery.poll_favorites();
        self.observe_follow_changes();
        let inbox_changed = self.inbox.poll();

        browse_started
            || dashboard_changed
            || preview_changed
            || thumbnails_changed
            || citation_changed
            || reader_changed
            || graphics_changed
            || assistant_changed
            || detached_changed
            || catalog_changed
            || notes_changed
            || notebook_changed
            || chat_progress_changed
            || findings_changed
            || favorites_changed
            || inbox_changed
            || self.pdf_loading.needs_redraw(now)
    }

    fn finish_pending_quit(&mut self) {
        let Some(pending) = &self.pending_quit else {
            return;
        };

        let note_pending = pending
            .notes
            .iter()
            .any(|id| self.dashboard.note_membership_pending(id));
        if note_pending || self.dashboard.has_positions_waiting_for_membership() {
            return;
        }

        self.quit_confirmed = !pending
            .notes
            .iter()
            .any(|id| self.dashboard.note_membership_failed(id));
        self.pending_quit = None;
    }

    fn poll_selected_pdf_availability(&mut self, now: Instant) {
        if self.browse.is_none() {
            return;
        }
        let Some(paper) = self.discovery.selected_paper() else {
            return;
        };
        if self.dashboard.save_status(&paper.id) != Some(library::SAVED_STATUS) {
            return;
        }

        if let Some(loads) = &self.pdf_loads
            && let Ok(path) = loads.cache().cached_path(&paper.id)
        {
            self.dashboard.observe_cached_pdf(&paper.id, path, now);
        }
    }

    fn chat_feedback_visible(&self) -> bool {
        if self.notes.visible {
            return false;
        }

        let chat = self.workspace_layout(self.screen.get()).chat;
        // The feedback needs a row in addition to the composer.
        chat.width > 0 && chat.height > 1
    }

    fn poll_library(&mut self) -> bool {
        let mut restored_papers = Vec::new();
        let changed = self.dashboard.poll(self.pane_drag.is_some(), |id, turns| {
            self.assistant.restore_chat(&id, turns);
            restored_papers.push(id);
        });

        // A reload can make previously conflicting local turns eligible to save again.
        for id in restored_papers {
            self.checkpoint_chat(&id);
        }

        changed
    }

    fn poll_assistant(&mut self) -> bool {
        let paper = self
            .reader
            .as_ref()
            .and_then(ready_document)
            .map(|(paper, _, _)| &paper.id);

        self.assistant.select_paper(paper);
        let mut finalized_papers = Vec::new();
        let changed = self.assistant.poll_with_reply_updates(|update| {
            if let ReplyUpdate::Finalized { paper_id, .. } = update {
                finalized_papers.push(paper_id);
            }
        });

        for id in finalized_papers {
            self.checkpoint_chat(&id);
        }

        changed
    }

    fn load_reader_chat(&mut self, refresh: bool) {
        let Some((paper, document, _)) = self.reader.as_ref().and_then(ready_document) else {
            return;
        };

        self.dashboard
            .load_chat(&paper.id, document.page_count(), refresh);
    }

    fn checkpoint_chat(&mut self, id: &PaperId) {
        self.dashboard
            .checkpoint_chat(id, self.assistant.finalized_turns(id));
    }

    fn poll_reader(&mut self) -> bool {
        // Wait for the saved position before presenting the document.
        if self.dashboard.is_loading() {
            return false;
        }

        let Some(loads) = &mut self.pdf_loads else {
            return false;
        };

        let reader = self.reader.as_mut().filter(|reader| reader.is_loading());
        let selected = reader.as_ref().map(|reader| &reader.paper.id);
        let outcome = loads.poll(selected);

        let Some(reader) = reader else {
            return false;
        };

        if let Some(outcome) = outcome {
            let resume = self.dashboard.position(&reader.paper.id);
            reader.finish_open(outcome, resume);
            if let Some(ready_at) = reader.opened_at {
                self.dashboard.queue_job(queue_worker::QueueJob::Opened(
                    reader.paper.id.clone(),
                    ready_at,
                ));
            }
            let focus_notes = reader.focus_notes_on_open;
            self.attach_notes();

            // In compact mode, following a citation should leave the PDF visible.
            let hidden_note = matches!(self.reader_origin, Some(ReaderOrigin::AllNotes))
                && self.workspace_layout(self.screen.get()).chat.is_empty()
                && self
                    .reader
                    .as_ref()
                    .is_some_and(reader::Reader::tracks_reading_position);

            if (focus_notes || hidden_note)
                && self.notes.visible
                && self.browse.is_none()
                && self.focus.get() == Focus::Content
            {
                self.focus_pane(Focus::Assistant);
            }

            return true;
        }

        reader.set_downloading(loads.is_downloading(&reader.paper.id))
    }

    pub fn discovery_client(&self) -> io::Result<crate::discovery::Client> {
        let cache = self.pdf_loads.as_ref().map(|loads| loads.cache().clone());
        crate::discovery::Client::start(cache)
    }

    pub fn take_discovery_update(&mut self) -> Option<Request> {
        if self.browse.is_some() {
            self.discovery.fill_verified();
        }

        self.discovery.take_update()
    }

    pub fn finish_discovery(&mut self, completion: Completion) -> bool {
        self.discovery.finish(completion)
    }

    pub fn selected_paper(&self) -> Option<&Paper> {
        self.discovery.selected_paper()
    }

    pub fn draw(&self, frame: &mut Frame) {
        let area = frame.area();
        let resized = self.screen.replace(area) != area;
        self.hover.borrow_mut().begin_frame(resized);

        // A Library visit in compact mode can end by expanding to a hidden wide sidebar.
        if view::fits_wide_panes(area)
            && !self.wide_tree_visible
            && self.focus.get() == Focus::Navigation
        {
            self.focus.set(self.last_work_pane);
        }

        self.pdf_loading.begin_frame(Instant::now());
        self.discovery.preview.borrow_mut().begin_frame();
        view::draw(frame, self);
        view::hover_dialog_actions(frame, self);
        self.discovery.preview.borrow_mut().end_frame();
        self.pdf_loading.end_frame();
    }

    fn reset_reader(&mut self) {
        self.project_ui.clear_feedback();
        self.reader = None;
        self.last_work_pane = Focus::Content;
        self.zoom = None;
        self.graphics.get_mut().clear();
        self.assistant.select_paper(None);

        if let Some(loads) = &mut self.pdf_loads {
            loads.cancel_queued();
        }
    }

    fn attach_notes(&mut self) {
        if let Some(reader) = &self.reader
            && let Some(document) = reader.document()
        {
            self.notes
                .attach(&reader.paper, Some(document.page_count()));
        }
    }

    fn ensure_noted_paper(&mut self) {
        if let Some(paper) = self.notes.take_nonempty_write()
            && self.dashboard.needs_note_membership(&paper.id)
        {
            self.ensure_paper_membership(paper, true);
        }
    }

    fn ensure_paper_membership(&mut self, paper: Paper, from_note: bool) {
        let initial_position = self
            .reader
            .as_ref()
            .filter(|reader| self.browse.is_none() && reader.paper.id == paper.id)
            .and_then(|_| self.graphics.get_mut().displayed_resume_position());

        if from_note {
            self.dashboard
                .ensure_saved_from_note(paper, initial_position);
        } else {
            self.dashboard.ensure_saved(paper, initial_position);
        }
    }

    fn handle_assistant_key(&mut self, key: KeyEvent) -> bool {
        let document = self.reader.as_ref().and_then(ready_document);
        let displayed = self.graphics.get_mut().displayed_position();
        let requests_evidence = matches!(
            (key.code, key.modifiers),
            (KeyCode::Enter, KeyModifiers::NONE) | (KeyCode::Char('e'), KeyModifiers::CONTROL)
        );
        let evidence = document.map(|(paper, document, position)| PaperEvidence {
            id: &paper.id,
            title: &paper.title,
            current_page: displayed.unwrap_or(position).page,
            pages: if requests_evidence {
                document.pages()
            } else {
                &[]
            },
        });

        self.assistant.handle_key(key, evidence)
    }

    fn handle_discovery_key(&mut self, key: KeyEvent) {
        let action = self.discovery.handle_key(key);
        self.apply_discovery_action(action);
    }

    fn apply_discovery_action(&mut self, action: Option<discovery::Action>) {
        self.discovery.discard_mismatched_findings();
        match action {
            Some(discovery::Action::Dismiss) => self.back_from_browse(),
            Some(discovery::Action::OpenPaper(paper)) => self.open_discovery_result(paper),
            Some(discovery::Action::RequestFindings(paper)) => self.request_findings(paper),
            None => {}
        }
    }

    fn request_findings(&mut self, paper: Paper) {
        let document = self
            .active_document()
            .filter(|(open, _, _)| open.id == paper.id)
            .map(|(_, document, _)| document.clone());
        let cache = self.pdf_loads.as_ref().map(|loads| loads.cache().clone());
        let findings = Findings::request(&mut self.assistant, paper, document, cache);

        self.discovery.set_findings(findings);
    }

    fn handle_content_key(&mut self, key: KeyCode) {
        if let Some(reader) = &mut self.reader {
            match reader.handle_key(key, self.graphics.get_mut()) {
                Some(reader::Action::Save) => {
                    let id = reader.paper.id.clone();
                    let position = self
                        .graphics
                        .get_mut()
                        .displayed_resume_position()
                        .unwrap_or_else(|| self.dashboard.position(&id));
                    self.dashboard.save(reader.paper.clone(), position);

                    if self.dashboard.chat_needs_reload(&id) {
                        self.load_reader_chat(true);
                    }
                    self.checkpoint_chat(&id);
                }
                Some(reader::Action::Retry) => {
                    if let Some(loads) = &mut self.pdf_loads {
                        loads.request(&reader.paper, LoadMode::Retry);
                        reader.begin_retry();
                    }
                }
                None => {}
            }

            return;
        }

        if self.on_reading_queue() {
            let action = self.dashboard.queue.key(key);
            self.apply_queue_action(action);
            return;
        }
        if self.handle_question_key(KeyEvent::from(key))
            || self.handle_project_key(KeyEvent::from(key))
        {
            return;
        }

        let action = self.dashboard.handle_key(KeyEvent::from(key));
        self.apply_library_action(action);
    }

    fn open_selected_paper_notes(&mut self) {
        self.handle_content_key(KeyCode::Enter);
        if let Some(reader) = &mut self.reader {
            // The side pane can only take focus once its document has loaded.
            reader.focus_notes_on_open = true;
            self.notes.visible = true;
        }
    }

    fn apply_library_action(&mut self, action: Option<library::Action>) {
        match action {
            Some(library::Action::OpenPaper(paper)) => self.open(paper),
            Some(library::Action::OpenNotes) => self.open_selected_paper_notes(),
            Some(library::Action::Browse) => self.show_discovery(),
            None => {}
        }
    }
}

fn ready_document(reader: &reader::Reader) -> Option<(&Paper, &PdfDocument, ReadingPosition)> {
    Some((&reader.paper, reader.document()?, reader.position))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Focus {
    #[default]
    Navigation,
    Content,
    Assistant,
}

impl Focus {
    fn next(self) -> Self {
        match self {
            Self::Navigation => Self::Content,
            Self::Content => Self::Assistant,
            Self::Assistant => Self::Navigation,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Navigation => Self::Assistant,
            Self::Content => Self::Navigation,
            Self::Assistant => Self::Content,
        }
    }
}
