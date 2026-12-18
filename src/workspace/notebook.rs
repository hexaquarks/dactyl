use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use uuid::Uuid;

use crate::paper::PaperId;
use crate::projects::ProjectId;
use crate::scrollbar::{ListRows, ListScroll, Scroll};
use crate::theme;
use crate::workspace::view::{draw_footer_rule, shortcut_rows};

use super::{
    EditorInputMode,
    input::{is_list_navigation, move_list_selection},
    keybindings::{
        EDITOR_ACTIONS_KEY, EDITOR_PREVIEW_HINT, EDITOR_PREVIEW_KEY, EDITOR_RECOVERY_HINT,
        EDITOR_RECOVERY_KEY, EDITOR_SAVE_HINT, NOTEBOOK_SOURCES_HINT, NOTEBOOK_SOURCES_KEY,
    },
    notebook_capture::{Capture, Target},
    notebook_sources::{self, SourceLink},
    notebook_store as store,
    notes::{AUTOSAVE_DELAY, MarkdownEditor, Paste, Preview, feedback_rows},
    research::ResearchStore,
    sidebar::project_heading,
    text::truncate,
    view::below_header,
};

const MIN_WRITING_COLUMNS: u16 = 32;
const MIN_SOURCE_COLUMNS: u16 = 36;
const SOURCE_GUTTER: u16 = 2;
const COMPACT_REFERENCE_COLUMNS: u16 = 29;
const MIN_PAGE_COLUMNS: u16 = 20;
const MAX_SOURCE_ROWS: u16 = 3;
const MIN_PAGE_ROWS: u16 = 4;
const MIN_STACKED_ROWS: u16 = 14;
const CONTROL_GAP: u16 = 2;
const COMPACT_CONTROL_GAP: u16 = 1;

#[derive(Default)]
pub(super) struct Notebook {
    library: Option<PathBuf>,
    document: Option<Document>,
    job: Option<Job>,
    visible: bool,
    pub(super) capture: Option<Capture>,
    pub(super) appended: Option<Target>,
    controls: RefCell<Vec<(Rect, Control)>>,
}

pub(super) struct Document {
    target: Target,
    path: PathBuf,
    baseline: Option<String>,
    edit: Option<MarkdownEditor>,
    input_mode: EditorInputMode,
    edit_preview: bool,
    typing: bool,
    selected_control: usize,
    edit_from_list: bool,
    loaded: bool,
    feedback: Option<String>,
    failed: bool,
    recovered: bool,
    autosave_at: Option<Instant>,
    preview: RefCell<Preview>,
    sources: Option<Sources>,
    open_after_save: Option<SourceLink>,
}

struct Sources {
    entries: Vec<SourceLink>,
    state: RefCell<SourceRows>,
    context: WritingContext,
}

// Rendering at split width changes the widget's viewport. Keep the original
// editor and reading scroll untouched until the user leaves Sources.
enum WritingContext {
    Draft(Box<MarkdownEditor>),
    Reading(Box<RefCell<Preview>>),
}

#[derive(Default)]
struct SourceRows {
    selection: usize,
    hits: Vec<(Rect, usize)>,
    scroll: ListScroll,
    open: Rect,
    back: Rect,
}

#[derive(Clone, Copy)]
enum Control {
    Key(KeyCode),
    Preview,
    Save,
    Recover,
    Sources,
}

struct Job {
    receiver: Receiver<Outcome>,
    kind: JobKind,
}

enum JobKind {
    Load,
    Blocking,
    BackgroundSave { next: Option<SaveIntent> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveIntent {
    Autosave,
    Save,
    Exit,
}

enum Outcome {
    Loaded(io::Result<Option<String>>),
    Saved {
        text: String,
        exit: bool,
        result: io::Result<()>,
    },
    Appended {
        target: Target,
        suffix: Option<String>,
        result: io::Result<String>,
    },
    Recovered(io::Result<PathBuf>),
}

#[derive(Clone, Copy)]
pub(super) enum ReaderAction {
    Page,
    Note,
    Chat,
}

impl ReaderAction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Page => "Send this page to notebook…",
            Self::Note => "Send note excerpt to notebook…",
            Self::Chat => "Send answer to notebook…",
        }
    }
}

pub(super) enum Navigation {
    Stay,
    Close,
    OpenSource(SourceLink),
    PaperNotes(ProjectId),
    CloseSources,
}

impl Notebook {
    pub(super) fn in_profile(library: PathBuf) -> Self {
        Self {
            library: Some(library),
            ..Self::default()
        }
    }

    pub(super) fn open(&mut self, target: Target) -> bool {
        let Some(library) = &self.library else {
            return false;
        };

        if self
            .document
            .as_ref()
            .is_some_and(|doc| doc.target.id == target.id)
        {
            let doc = self.document.as_mut().expect("the notebook target matched");
            doc.target = target;
            doc.sources = None;
            if !self.visible && doc.edit.is_none() && self.job.is_none() {
                self.load();
            }
            self.visible = true;
            return true;
        }

        if self.job.is_some() || self.document.as_ref().is_some_and(Document::dirty) {
            return false;
        }

        let path = store::path(library, target.id);
        self.document = Some(Document {
            path,
            target,
            baseline: None,
            edit: None,
            input_mode: EditorInputMode::Standard,
            edit_preview: false,
            typing: false,
            selected_control: 0,
            edit_from_list: false,
            loaded: false,
            feedback: None,
            failed: false,
            recovered: false,
            autosave_at: None,
            preview: RefCell::new(Preview::with_links(|link| {
                SourceLink::parse_destination(link).is_some()
            })),
            sources: None,
            open_after_save: None,
        });
        self.visible = true;
        self.load();

        true
    }

    pub(super) fn edit_from_list(&mut self) {
        let Some(doc) = &mut self.document else {
            return;
        };

        doc.edit_from_list = true;
        if doc.loaded {
            doc.begin_edit();
            return;
        }

        // Finish the local read before another key or paste can reach the preview.
        if let Some(job) = self.job.take_if(|job| matches!(job.kind, JobKind::Load)) {
            match job.receiver.recv() {
                Ok(outcome) => self.apply(outcome),
                Err(error) => self.report_worker_error(error.to_string()),
            }
        }
    }

    fn load(&mut self) {
        let doc = self
            .document
            .as_mut()
            .expect("only an open notebook can load");
        debug_assert!(!doc.dirty());
        doc.loaded = false;
        doc.feedback = None;
        let path = doc.path.clone();
        self.start(JobKind::Load, move || Outcome::Loaded(store::load(&path)));
    }

    fn editor_blocked(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            !matches!(job.kind, JobKind::BackgroundSave { .. })
                || self
                    .document
                    .as_ref()
                    .is_some_and(|doc| doc.open_after_save.is_some())
        })
    }

    pub(super) fn suspend(&mut self) -> Document {
        // Keep cursor and undo history until the reload can compare saved bytes.
        self.visible = false;
        self.document
            .take()
            .expect("the notebook opened the source")
    }

    pub(super) fn resume(&mut self, document: Document) {
        // The source reader may have appended a finding while this notebook was suspended.
        self.document = Some(document);
        self.visible = true;
        self.load();
    }

    pub(super) fn keyboard(&mut self, key: KeyEvent) -> Navigation {
        if self.editor_blocked() && self.document.as_ref().is_some_and(|doc| doc.edit.is_some()) {
            return Navigation::Stay;
        }

        if let Some(doc) = self
            .document
            .as_mut()
            .filter(|doc| doc.loaded && doc.sources.is_some())
        {
            return doc.source_key(key);
        }

        if key.modifiers == KeyModifiers::CONTROL && self.is_editing() {
            match key.code {
                KeyCode::Char(NOTEBOOK_SOURCES_KEY) => return self.run_control(Control::Sources),
                KeyCode::Char(EDITOR_PREVIEW_KEY) => {
                    self.toggle_preview();
                    return Navigation::Stay;
                }
                KeyCode::Char(EDITOR_RECOVERY_KEY) => {
                    self.recover();
                    return Navigation::Stay;
                }
                _ => {}
            }
        }

        let Some(doc) = &mut self.document else {
            return Navigation::Close;
        };

        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('s') {
            if doc.loaded {
                return self.run_control(Control::Save);
            } else if self.job.is_none() {
                self.load();
            }

            return Navigation::Stay;
        }

        if key.code == KeyCode::Esc && key.modifiers == KeyModifiers::NONE {
            if let Some(editor) = &mut doc.edit {
                if doc.edit_preview {
                    self.toggle_preview();
                } else if let Some(changed) = editor.escape() {
                    doc.typing = true;
                    if changed {
                        doc.record_edit();
                    }
                } else {
                    self.save(SaveIntent::Exit);
                }

                return Navigation::Stay;
            }
            if !doc.loaded && self.capture.is_none() {
                self.job = None;
            }

            return Navigation::Close;
        }

        if let Some(editor) = &mut doc.edit {
            let focus_controls = (key.code, key.modifiers)
                == (KeyCode::Char(EDITOR_ACTIONS_KEY), KeyModifiers::CONTROL);
            let writing = doc.input_mode == EditorInputMode::Standard || editor.inserting();
            let navigate_with_tab = (!doc.typing || doc.edit_preview || !writing)
                && matches!(key.code, KeyCode::Tab | KeyCode::BackTab);

            if focus_controls || navigate_with_tab {
                doc.typing = !doc.typing;
                doc.selected_control = 0;
            } else if !doc.typing && key.modifiers == KeyModifiers::NONE {
                let controls = doc.buttons(false);
                match key.code {
                    KeyCode::Left => {
                        doc.selected_control = doc.selected_control.saturating_sub(1);
                    }
                    KeyCode::Right => {
                        let last = controls.len().saturating_sub(1);
                        doc.selected_control = (doc.selected_control + 1).min(last);
                    }
                    KeyCode::Enter => {
                        if let Some((_, _, control)) = controls.get(doc.selected_control) {
                            return self.run_control(*control);
                        }
                    }
                    _ => {}
                }
            } else if doc.edit_preview {
                doc.preview.get_mut().handle_key(key);
            } else if doc.typing && editor.handle_key(key, doc.input_mode) {
                doc.record_edit();
            }

            return Navigation::Stay;
        }
        if key.modifiers != KeyModifiers::NONE {
            return Navigation::Stay;
        }

        match key.code {
            KeyCode::Char('e') if doc.loaded => doc.begin_edit(),
            KeyCode::Enter if doc.loaded && doc.is_empty() => doc.begin_edit(),
            KeyCode::Char('p') if doc.loaded => return Navigation::PaperNotes(doc.target.id),
            KeyCode::Char('g') if doc.loaded => doc.open_sources(),
            KeyCode::Char('r') if !doc.loaded && self.job.is_none() => {
                self.load();
            }
            _ => doc.preview.get_mut().handle_key(key),
        }

        Navigation::Stay
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if let Some(capture) = &mut self.capture {
            return capture.paste(text);
        }
        if self.editor_blocked() || !self.visible {
            return false;
        }

        let Some(doc) = self
            .document
            .as_mut()
            .filter(|doc| doc.typing && !doc.edit_preview && doc.sources.is_none())
        else {
            return false;
        };
        let Some(editor) = &mut doc.edit else {
            return false;
        };
        match editor.paste(text, doc.input_mode) {
            Paste::Ignored => false,
            Paste::Search => true,
            Paste::Edited => {
                doc.record_edit();
                true
            }
        }
    }

    pub(super) fn is_editing(&self) -> bool {
        self.visible && self.document.as_ref().is_some_and(|doc| doc.edit.is_some())
    }

    pub(super) fn set_input_mode(&mut self, mode: EditorInputMode) {
        let Some(doc) = self.document.as_mut().filter(|doc| doc.input_mode != mode) else {
            return;
        };

        doc.input_mode = mode;
        if let Some(editor) = &mut doc.edit
            && editor.reset_input_mode()
        {
            doc.record_edit();
        }
    }

    pub(super) fn vim_inserting(&self) -> bool {
        !self.editor_blocked()
            && self.document.as_ref().is_some_and(|doc| {
                doc.typing
                    && !doc.edit_preview
                    && doc.sources.is_none()
                    && doc.edit.as_ref().is_some_and(MarkdownEditor::inserting)
            })
    }

    pub(super) fn selected_source(&self) -> Option<&SourceLink> {
        let doc = self
            .document
            .as_ref()
            .filter(|doc| doc.loaded && self.visible)?;
        let sources = doc.sources.as_ref()?;
        sources.entries.get(sources.state.borrow().selection)
    }

    pub(super) fn sources_open(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(|doc| doc.sources.is_some())
    }

    pub(super) fn toggle_preview(&mut self) {
        if self.editor_blocked() {
            return;
        }
        if let Some(doc) = self.document.as_mut().filter(|doc| doc.edit.is_some()) {
            doc.edit_preview = !doc.edit_preview;
            doc.typing = true;
            doc.sync_preview();
        }
    }

    pub(super) fn recover(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(doc) = self
            .document
            .as_ref()
            .filter(|doc| doc.failed && doc.edit.is_some())
        else {
            return;
        };
        let path = doc.path.clone();
        let text = doc.text();

        self.start(JobKind::Blocking, move || {
            Outcome::Recovered(store::recover(&path, &text))
        });
    }

    pub(super) fn save_before_opening_source(&mut self, source: &SourceLink) -> bool {
        let Some(doc) = self.document.as_mut().filter(|doc| doc.edit.is_some()) else {
            return false;
        };
        if self.job.is_none() && !doc.dirty() {
            return false;
        }

        // Both the preview and the Sources list can open a citation before autosave.
        doc.open_after_save = Some(source.clone());
        self.save(SaveIntent::Save);
        true
    }

    pub(super) fn take_saved_source(&mut self) -> Option<SourceLink> {
        if self.job.is_some() {
            return None;
        }
        self.document.as_mut()?.open_after_save.take()
    }

    pub(super) fn ready_to_leave(&mut self) -> bool {
        if self.job.is_some() {
            return false;
        }
        if self.document.as_ref().is_some_and(Document::dirty) {
            self.visible = true;
            self.save(SaveIntent::Exit);
            return false;
        }

        true
    }

    pub(super) fn close(&mut self) {
        self.visible = false;
        if let Some(doc) = &mut self.document {
            doc.edit_from_list = false;
            if doc.edit.is_some() {
                doc.finish_edit();
            }
        }
    }

    pub(super) fn finish(&mut self) -> io::Result<()> {
        if let Some(job) = self.job.take() {
            if matches!(job.kind, JobKind::Load) {
                return Ok(());
            }
            self.apply(job.receiver.recv().map_err(io::Error::other)?);
        }
        let Some(doc) = self.document.as_ref().filter(|doc| doc.dirty()) else {
            return Ok(());
        };

        let text = doc.text();
        if let Err(error) = store::save(&doc.path, doc.baseline.as_deref(), &text) {
            let recovery = store::recover(&doc.path, &text)?;
            return Err(io::Error::new(
                error.kind(),
                format!("{error}. Notebook draft kept at {}", recovery.display()),
            ));
        }

        Ok(())
    }

    fn save(&mut self, intent: SaveIntent) {
        if let Some(job) = &mut self.job {
            // Apply explicit saves or Back to the latest draft after the current write finishes.
            if let JobKind::BackgroundSave { next } = &mut job.kind
                && *next != Some(SaveIntent::Exit)
                && intent != SaveIntent::Autosave
            {
                *next = Some(intent);
            }
            return;
        }
        let Some(doc) = self.document.as_mut().filter(|doc| doc.edit.is_some()) else {
            return;
        };
        let exit = intent == SaveIntent::Exit;
        doc.autosave_at = None;
        if exit && doc.recovered {
            doc.finish_edit();
            self.load();
            return;
        }
        if intent != SaveIntent::Save && !doc.dirty() {
            if exit {
                doc.finish_edit();
            }
            return;
        }

        let baseline = doc.baseline.clone();
        let text = doc.text();
        let path = doc.path.clone();
        let kind = if !exit && doc.open_after_save.is_none() {
            JobKind::BackgroundSave { next: None }
        } else {
            JobKind::Blocking
        };

        self.start(kind, move || {
            let result = store::save(&path, baseline.as_deref(), &text);
            Outcome::Saved { text, exit, result }
        });
    }

    pub(super) fn append(&mut self, target: Target, transfer: Uuid, markdown: String) {
        let Some(library) = &self.library else {
            self.fail_capture("Notebook storage is unavailable".into());
            return;
        };
        if self.job.is_some() {
            self.fail_capture("Wait for the current notebook write, then retry".into());
            return;
        }
        let path = store::path(library, target.id);
        let research = ResearchStore::new(library.clone());
        let draft = self
            .document
            .as_ref()
            .filter(|doc| doc.target.id == target.id && doc.dirty())
            .map(|doc| (doc.text(), doc.baseline.clone()));

        self.start(JobKind::Blocking, move || {
            // Hold the shared project lock through the notebook write so Archive cannot race it.
            let result = research.write_for_active_project(target.id, || {
                let Some((text, baseline)) = &draft else {
                    return store::append(&path, transfer, &markdown);
                };

                let appended = store::append_to_text(text, transfer, &markdown)?;
                store::save(&path, baseline.as_deref(), &appended)?;
                Ok(appended)
            });
            let suffix = draft.and_then(|(text, _)| {
                let appended = result.as_ref().ok()?;
                appended.strip_prefix(&text).map(str::to_owned)
            });

            Outcome::Appended {
                target,
                suffix,
                result,
            }
        });
    }

    fn start(&mut self, kind: JobKind, run: impl FnOnce() -> Outcome + Send + 'static) {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("project-notebook".into())
            .spawn(move || {
                let _ = sender.send(run());
            });

        match worker {
            Ok(_) => self.job = Some(Job { receiver, kind }),
            Err(error) => self.report_worker_error(error.to_string()),
        }
    }

    pub(super) fn poll(&mut self, now: Instant) -> bool {
        let Some(job) = &self.job else {
            if self
                .document
                .as_ref()
                .and_then(|doc| doc.autosave_at)
                .is_some_and(|deadline| now >= deadline)
            {
                self.save(SaveIntent::Autosave);
                return true;
            }
            return false;
        };
        let outcome = match job.receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.report_worker_error("Notebook worker stopped. Retry the operation".into());
                return true;
            }
        };

        let job = self.job.take().expect("the worker reported an outcome");
        let saved = matches!(outcome, Outcome::Saved { result: Ok(()), .. });
        self.apply(outcome);
        if saved && let JobKind::BackgroundSave { next: Some(intent) } = job.kind {
            self.save(intent);
        }
        true
    }

    fn report_worker_error(&mut self, message: String) {
        if self.capture.is_some() {
            self.fail_capture(message);
        } else if let Some(doc) = &mut self.document {
            doc.fail(message);
        }
    }

    fn fail_capture(&mut self, message: String) {
        if let Some(capture) = &mut self.capture {
            capture.failed(message);
        }
    }

    fn apply(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Appended {
                target,
                suffix,
                result,
            } => self.did_append(target, suffix, result),
            outcome => {
                if let Some(doc) = &mut self.document {
                    doc.apply(outcome);
                }
            }
        }
    }

    fn did_append(&mut self, target: Target, suffix: Option<String>, result: io::Result<String>) {
        let text = match result {
            Ok(text) => text,
            Err(error) => {
                self.fail_capture(format!("Could not append. {error}"));
                return;
            }
        };

        if let Some(doc) = self
            .document
            .as_mut()
            .filter(|doc| doc.target.id == target.id)
        {
            if let Some(editor) = &mut doc.edit {
                let current = editor.source();
                if let Some(suffix) = suffix.as_deref().or_else(|| text.strip_prefix(&current)) {
                    editor.append(suffix);
                } else {
                    *editor = MarkdownEditor::new(&text);
                }
            }

            doc.baseline = Some(text);
            doc.failed = false;
            doc.recovered = false;
            doc.feedback = None;
            doc.autosave_at = None;
            doc.sync_preview();
        }

        self.capture = None;
        self.appended = Some(target);
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        title: impl Fn(&PaperId) -> Option<String>,
        draw_page: impl FnOnce(&mut Frame, Rect),
    ) {
        let mut controls = self.controls.borrow_mut();
        controls.clear();

        let Some(doc) = &self.document else {
            return;
        };
        if area.is_empty() {
            return;
        }

        let mut writing = area;
        if doc.loaded
            && let Some(sources) = &doc.sources
        {
            if area.width < MIN_WRITING_COLUMNS + SOURCE_GUTTER + MIN_SOURCE_COLUMNS {
                sources.draw(frame, area, focused, title, draw_page);
                return;
            }

            let [left, _, right] = Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(SOURCE_GUTTER),
                Constraint::Length((area.width / 2).max(MIN_SOURCE_COLUMNS)),
            ])
            .areas(area);
            writing = left;
            sources.draw(frame, right, focused, title, draw_page);
        }

        let area = writing;
        let heading = project_heading(
            &doc.target.name,
            " / ",
            "Notebook",
            area.width,
            theme::page_title(focused),
        );
        frame.render_widget(heading, Rect { height: 1, ..area });
        let gap = u16::from(area.height > 3 + u16::from(doc.feedback.is_some()));
        let body = below_header(area, 1 + gap);
        if doc.loaded
            && let Some(sources) = &doc.sources
        {
            match &sources.context {
                WritingContext::Draft(editor) => {
                    editor.draw(frame, body, false, EditorInputMode::Standard, false)
                }
                WritingContext::Reading(preview) => preview.borrow_mut().draw(frame, body, false),
            }
            return;
        }
        if body.is_empty() {
            return;
        }

        let pending = self.editor_blocked();
        let buttons = doc.buttons(pending);
        let min_body = 1 + u16::from(doc.loaded && doc.feedback.is_some());
        let gap = if doc.loaded && !doc.failed && !pending {
            reading_control_gap(&buttons, body.width)
        } else {
            Some(CONTROL_GAP)
        };

        let wrapped_rows = 2;
        let wrap = gap.is_none() && body.height >= min_body + wrapped_rows;

        let footer_rows = if wrap { wrapped_rows } else { 1 };
        let [mut body, rule, footer] = shortcut_rows(body, footer_rows, min_body);
        draw_footer_rule(frame, rule);

        let selected = (focused && doc.edit.is_some() && !doc.typing && !pending)
            .then_some(doc.selected_control);

        if wrap {
            // Pair Back with the preceding action on the last row.
            let pairs = buttons.rchunks(2).rev();
            let mut start = 0;
            for (row, actions) in footer.rows().zip(pairs) {
                let selected_in_row = selected.and_then(|index| index.checked_sub(start));
                draw_controls(
                    frame,
                    row,
                    actions,
                    &mut controls,
                    selected_in_row,
                    CONTROL_GAP,
                );
                start += actions.len();
            }
        } else {
            draw_controls(
                frame,
                footer,
                &buttons,
                &mut controls,
                selected,
                gap.unwrap_or(COMPACT_CONTROL_GAP),
            );
        }

        if let Some(message) = &doc.feedback
            && !body.is_empty()
        {
            let style = if doc.failed {
                theme::text().fg(theme::ERROR)
            } else {
                theme::muted()
            };
            let reserved = u16::from(doc.loaded);
            let rows = feedback_rows(message, body.width).min(body.height.saturating_sub(reserved));
            let text = Paragraph::new(message.as_str())
                .style(style)
                .wrap(Wrap { trim: true });
            frame.render_widget(
                text,
                Rect {
                    height: rows,
                    ..body
                },
            );
            body = below_header(body, rows);
        }
        if !doc.loaded || body.is_empty() {
            return;
        }
        doc.draw_writing(frame, body, focused && !pending);
    }

    pub(super) fn mouse(&mut self, mouse: MouseEvent) -> Navigation {
        if let Some(sources) = self
            .document
            .as_mut()
            .filter(|doc| doc.loaded)
            .and_then(|doc| doc.sources.as_mut())
        {
            let navigation = sources.mouse(mouse);
            if matches!(navigation, Navigation::CloseSources) {
                if let Some(doc) = &mut self.document {
                    doc.sources = None;
                }
                return Navigation::Stay;
            }

            return navigation;
        }

        let point = Position::new(mouse.column, mouse.row);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let clicked = self
                .controls
                .get_mut()
                .iter()
                .find(|(area, _)| area.contains(point));
            if let Some(&(_, control)) = clicked {
                return self.run_control(control);
            }
        }
        let Some(doc) = self.document.as_mut().filter(|doc| doc.loaded) else {
            return Navigation::Stay;
        };
        if let Some(editor) = &mut doc.edit
            && !doc.edit_preview
        {
            if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) {
                editor.scroll(mouse, doc.input_mode);
            }
        } else {
            let preview = doc.preview.get_mut();
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(source) = preview
                    .link_at(point)
                    .and_then(SourceLink::parse_destination)
            {
                return Navigation::OpenSource(source);
            }
            preview.mouse(mouse);
        }

        Navigation::Stay
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        if let Some(sources) = self.document.as_ref().and_then(|doc| doc.sources.as_ref()) {
            let state = sources.state.borrow();
            hover.paint_all(frame, [state.back, state.open]);
            hover.paint_rows(frame, state.hits.iter().map(|&(area, _)| area));
            return;
        }

        let controls = self.controls.borrow();
        hover.paint_all(frame, controls.iter().map(|&(area, _)| area));
    }

    pub(super) fn cancel_drag(&mut self) {
        if let Some(doc) = &mut self.document {
            doc.preview.get_mut().cancel_drag();
            if let Some(sources) = &mut doc.sources {
                sources.state.get_mut().scroll.cancel_drag();
            }
        }
    }

    pub(super) fn scrollbar_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(doc) = self.document.as_mut().filter(|_| self.visible) else {
            return false;
        };
        if let Some(sources) = &mut doc.sources {
            return sources.scrollbar_mouse(mouse);
        }

        (doc.edit.is_none() || doc.edit_preview) && doc.preview.get_mut().scrollbar_mouse(mouse)
    }

    fn run_control(&mut self, control: Control) -> Navigation {
        match control {
            Control::Key(key) => return self.keyboard(key.into()),
            Control::Preview => self.toggle_preview(),
            Control::Save => {
                if let Some(doc) = self.document.as_mut().filter(|doc| doc.edit.is_some()) {
                    doc.typing = true;
                }
                self.save(SaveIntent::Save);
            }
            Control::Recover => self.recover(),
            Control::Sources => {
                if let Some(doc) = &mut self.document {
                    doc.open_sources();
                }
            }
        }

        Navigation::Stay
    }
}

impl Document {
    fn draw_writing(&self, frame: &mut Frame, body: Rect, focused: bool) {
        if let Some(editor) = &self.edit
            && !self.edit_preview
        {
            editor.draw(
                frame,
                body,
                focused && self.typing,
                self.input_mode,
                self.edit_from_list,
            );
        } else {
            self.preview.borrow_mut().draw(frame, body, focused);
        }
    }

    fn text(&self) -> String {
        self.edit.as_ref().map_or_else(
            || self.baseline.clone().unwrap_or_default(),
            MarkdownEditor::source,
        )
    }

    fn dirty(&self) -> bool {
        self.edit.is_some()
            && !self.recovered
            && self.text() != self.baseline.as_deref().unwrap_or_default()
    }

    fn is_empty(&self) -> bool {
        self.baseline
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
    }

    fn begin_edit(&mut self) {
        self.edit = Some(MarkdownEditor::new(&self.text()));
        self.typing = true;
        self.recovered = false;
    }

    fn record_edit(&mut self) {
        if let Some(editor) = &mut self.edit {
            editor.invalidate();
        }

        if self.recovered {
            self.feedback = None;
            self.recovered = false;
        }
        self.autosave_at = Some(Instant::now() + AUTOSAVE_DELAY);
    }

    fn finish_edit(&mut self) {
        self.edit = None;
        self.open_after_save = None;
        self.edit_from_list = false;
        self.edit_preview = false;
        self.typing = false;
        self.autosave_at = None;
        self.sync_preview();
    }

    fn sync_preview(&mut self) {
        let text = self.text();
        let visible = text
            .split_inclusive('\n')
            .filter(|line| !store::is_transfer_marker(line.trim_end_matches(['\r', '\n'])))
            .collect();
        self.preview.get_mut().replace_source(visible);
    }

    fn writing_context(&self) -> WritingContext {
        if let Some(editor) = &self.edit
            && !self.edit_preview
        {
            return WritingContext::Draft(Box::new(editor.snapshot()));
        }

        let preview = self.preview.borrow().reading_context();
        WritingContext::Reading(Box::new(RefCell::new(preview)))
    }

    fn open_sources(&mut self) {
        self.typing = self.edit.is_some();
        self.sources = Some(Sources {
            entries: notebook_sources::extract(&self.text()),
            state: RefCell::default(),
            context: self.writing_context(),
        });
    }

    fn refresh_sources(&mut self) {
        let Some(mut sources) = self.sources.take() else {
            return;
        };

        let entries = notebook_sources::extract(self.baseline.as_deref().unwrap_or_default());
        sources.context = self.writing_context();
        let state = sources.state.get_mut();
        let selected = sources.entries.get(state.selection);
        let retained =
            selected.and_then(|selected| entries.iter().position(|entry| entry == selected));
        if retained.is_none() {
            state.scroll.reveal_selection();
        }
        state.selection =
            retained.unwrap_or_else(|| state.selection.min(entries.len().saturating_sub(1)));
        sources.entries = entries;
        self.sources = Some(sources);
    }

    fn source_key(&mut self, key: KeyEvent) -> Navigation {
        if key.modifiers != KeyModifiers::NONE {
            return Navigation::Stay;
        }
        if key.code == KeyCode::Esc {
            self.sources = None;
            return Navigation::Stay;
        }

        let sources = self.sources.as_mut().expect("the source picker owns input");
        let state = sources.state.get_mut();
        if key.code == KeyCode::Enter {
            return sources
                .entries
                .get(state.selection)
                .cloned()
                .map_or(Navigation::Stay, Navigation::OpenSource);
        }

        if is_list_navigation(key.code) {
            state.scroll.reveal_selection();
        }
        state.selection = move_list_selection(
            key.code,
            state.selection,
            sources.entries.len(),
            state.hits.len(),
        );
        Navigation::Stay
    }

    fn buttons(&self, pending: bool) -> Vec<(&'static str, &'static str, Control)> {
        if pending {
            if self.loaded {
                return vec![("", "Saving…", Control::Key(KeyCode::Null))];
            }

            return vec![
                ("", "Loading notebook…", Control::Key(KeyCode::Null)),
                ("Esc", "Back", Control::Key(KeyCode::Esc)),
            ];
        }
        if !self.loaded {
            return vec![
                ("r", "Retry", Control::Key(KeyCode::Char('r'))),
                ("Esc", "Back", Control::Key(KeyCode::Esc)),
            ];
        }
        if let Some(editor) = &self.edit {
            if self.failed {
                return vec![
                    ("", "Retry", Control::Save),
                    (EDITOR_RECOVERY_HINT, "Keep recovery copy", Control::Recover),
                ];
            }

            let mut buttons = Vec::new();
            if self.edit_preview {
                buttons.push((EDITOR_PREVIEW_HINT, "Edit", Control::Preview));
            } else {
                let escape = editor.escape_label().unwrap_or("Back");
                buttons.push(("Esc", escape, Control::Key(KeyCode::Esc)));
                buttons.push((EDITOR_PREVIEW_HINT, "Preview", Control::Preview));
            }

            buttons.push((EDITOR_SAVE_HINT, "Save", Control::Save));
            buttons.push((NOTEBOOK_SOURCES_HINT, "Sources", Control::Sources));
            return buttons;
        }

        let empty = self.is_empty();
        let edit_label = if empty { "Write first note" } else { "Edit" };
        let mut buttons = vec![
            ("e", edit_label, Control::Key(KeyCode::Char('e'))),
            ("p", "Paper notes", Control::Key(KeyCode::Char('p'))),
        ];

        if !empty {
            buttons.push(("g", "Sources", Control::Key(KeyCode::Char('g'))));
        }

        buttons.push(("Esc", "Back", Control::Key(KeyCode::Esc)));
        buttons
    }

    fn fail(&mut self, message: String) {
        self.sources = None;
        self.open_after_save = None;
        self.feedback = Some(message);
        self.failed = true;
        self.autosave_at = None;
        if self.edit.is_some() {
            self.edit_preview = false;
            self.typing = true;
        }
    }

    fn apply(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Loaded(Ok(text)) => {
                if self.edit.is_some() && self.baseline != text {
                    self.finish_edit();
                }
                self.baseline = text;
                self.loaded = true;
                self.failed = false;
                self.feedback = None;
                self.sync_preview();
                if self.edit_from_list && self.edit.is_none() {
                    self.begin_edit();
                }
                self.refresh_sources();
            }
            Outcome::Loaded(Err(error)) => {
                if self.edit.is_some() {
                    self.finish_edit();
                }
                self.fail(format!("Could not load notebook. {error}"));
            }
            Outcome::Saved {
                text,
                result: Ok(()),
                exit,
            } => {
                self.baseline = Some(text);
                self.failed = false;
                self.feedback = None;
                if exit {
                    self.finish_edit();
                }
            }
            Outcome::Saved {
                result: Err(error), ..
            } => self.fail(format!("Could not save. {error}")),
            Outcome::Recovered(Ok(path)) => {
                let file = path.file_name().expect("recovery copy has a filename");
                let location = if path.parent() == self.path.parent() {
                    "Beside notebook.md".into()
                } else {
                    format!(
                        "In {}",
                        path.parent()
                            .expect("recovery copy has a directory")
                            .display()
                    )
                };

                self.feedback = Some(format!("Draft kept as {}\n{location}", file.display()));
                self.failed = false;
                self.recovered = true;
                self.autosave_at = None;
            }
            Outcome::Recovered(Err(error)) => {
                self.fail(format!("Could not keep a recovery copy. {error}"))
            }
            Outcome::Appended { .. } => unreachable!("append changes the source dialog, too"),
        }
    }
}

impl Sources {
    fn draw_preview(
        &self,
        frame: &mut Frame,
        body: Rect,
        draw_page: impl FnOnce(&mut Frame, Rect),
    ) -> Rect {
        // In a short pane, put the list beside the page to keep the PDF legible.
        let beside = COMPACT_REFERENCE_COLUMNS + SOURCE_GUTTER + MIN_PAGE_COLUMNS;
        if !self.entries.is_empty() && body.width >= beside && body.height < MIN_STACKED_ROWS {
            let [references, _, page] = Layout::horizontal([
                Constraint::Length(COMPACT_REFERENCE_COLUMNS),
                Constraint::Length(SOURCE_GUTTER),
                Constraint::Fill(1),
            ])
            .areas(body);
            draw_page(frame, page);
            return references;
        }

        let available = body.height.saturating_sub(MIN_PAGE_ROWS + 1);
        let list_height = usize::from(available.min(MAX_SOURCE_ROWS)).min(self.entries.len());
        if list_height == 0 {
            return body;
        }

        let height = list_height as u16;
        draw_page(frame, below_header(body, height + 1));
        Rect { height, ..body }
    }

    fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        title: impl Fn(&PaperId) -> Option<String>,
        draw_page: impl FnOnce(&mut Frame, Rect),
    ) {
        if area.height < 2 {
            return;
        }

        frame.render_widget(
            Line::styled("Sources", theme::title(focused)),
            Rect { height: 1, ..area },
        );
        let gap = u16::from(area.height > 4);
        let list = below_header(area, 1 + gap);
        let [body, rule, footer] = shortcut_rows(list, 1, 1);
        draw_footer_rule(frame, rule);

        let body = self.draw_preview(frame, body, draw_page);
        let mut state = self.state.borrow_mut();
        let mut controls = Vec::new();
        let buttons = [
            ("Enter", "Open", Control::Key(KeyCode::Enter)),
            ("Esc", "Back", Control::Key(KeyCode::Esc)),
        ];
        let actions = if self.entries.is_empty() {
            &buttons[1..]
        } else {
            &buttons[..]
        };
        draw_controls(frame, footer, actions, &mut controls, None, CONTROL_GAP);
        state.back = controls.pop().map_or(Rect::default(), |(area, _)| area);
        state.open = controls.pop().map_or(Rect::default(), |(area, _)| area);
        state.hits.clear();
        state.scroll.clear_geometry();
        if self.entries.is_empty() {
            frame.render_widget(Line::styled("No notebook citations", theme::muted()), body);
            return;
        }

        let rows = ListRows::single_lines(self.entries.len(), body.height);
        let list_body = rows.body(body);
        let selection = state.selection;
        let window = state.scroll.visible(&rows, Some(selection));
        state.scroll.draw(frame, body, rows, window.start, focused);

        for (row, index) in window.enumerate() {
            let source = &self.entries[index];
            let id = source.paper_id();
            let location = source
                .page()
                .map_or_else(|| "Paper only".into(), |page| format!("p. {page}"));
            let row = Rect::new(list_body.x, list_body.y + row as u16, list_body.width, 1);
            let name = if row.width > COMPACT_REFERENCE_COLUMNS {
                title(id)
            } else {
                None
            };
            let selected = index == selection;
            let line = notebook_source_line(
                &format!("{id}  {location}"),
                name.as_deref(),
                row.width,
                selected,
                focused,
            );
            frame.render_widget(line, row);
            state.hits.push((row, index));
        }
    }

    fn scrollbar_mouse(&mut self, mouse: MouseEvent) -> bool {
        let state = self.state.get_mut();
        if let Some(scroll) = state.scroll.mouse(mouse) {
            if let Scroll::To(window) = scroll {
                state.selection = state
                    .selection
                    .clamp(window.start, window.end.saturating_sub(1).max(window.start));
            }
            return true;
        }

        false
    }

    fn mouse(&mut self, mouse: MouseEvent) -> Navigation {
        let state = self.state.get_mut();
        if state.scroll.wheel(mouse) {
            return Navigation::Stay;
        }
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return Navigation::Stay;
        }

        let point = Position::new(mouse.column, mouse.row);
        if state.back.contains(point) {
            return Navigation::CloseSources;
        }
        if state.open.contains(point) {
            return self
                .entries
                .get(state.selection)
                .cloned()
                .map_or(Navigation::Stay, Navigation::OpenSource);
        }
        if let Some(&(_, index)) = state.hits.iter().find(|(area, _)| area.contains(point)) {
            state.selection = index;
            state.scroll.reveal_selection();
        }

        Navigation::Stay
    }
}

fn notebook_source_line(
    reference: &str,
    name: Option<&str>,
    width: u16,
    selected: bool,
    focused: bool,
) -> Line<'static> {
    let row_focused = selected && focused;
    let mut style = theme::title(row_focused);
    if selected {
        style = style.bg(theme::SELECTION);
    }

    let marker = if selected { theme::LIST_POINTER } else { " " };
    let available = usize::from(width.saturating_sub(2));
    let reference = truncate(reference, available);
    let remaining = available.saturating_sub(Line::raw(&reference).width() + 2);
    let mut spans = vec![
        Span::styled(marker, theme::focus_rail(row_focused)),
        Span::raw(" "),
        Span::styled(reference, Style::new().fg(theme::REFERENCE_TEXT)),
    ];
    if let Some(name) = name.filter(|_| remaining > 0) {
        spans.push(Span::raw(format!("  {}", truncate(name, remaining))));
    }

    Line::from(spans).style(style)
}

// Tighten the gaps before taking a row away from the notebook text.
fn reading_control_gap(buttons: &[(&str, &str, Control)], width: u16) -> Option<u16> {
    let controls_width: usize = buttons
        .iter()
        .map(|&(key, label, _)| theme::shortcuts(&[(key, label)]).width())
        .sum();
    let gaps = buttons.len().saturating_sub(1);

    [CONTROL_GAP, COMPACT_CONTROL_GAP]
        .into_iter()
        .find(|&gap| controls_width + gaps * usize::from(gap) <= usize::from(width))
}

fn draw_controls(
    frame: &mut Frame,
    area: Rect,
    buttons: &[(&str, &str, Control)],
    hits: &mut Vec<(Rect, Control)>,
    selected: Option<usize>,
    gap: u16,
) {
    let mut column = area.x;
    for (index, &(key, label, code)) in buttons.iter().enumerate() {
        let focused = selected == Some(index);
        let line = if key.is_empty() {
            let style = match code {
                Control::Key(KeyCode::Null) => theme::muted(),
                Control::Save if focused => theme::selected_control(theme::PRIMARY_ACTION),
                Control::Save => theme::primary_action(),
                _ if focused => theme::selected_control(theme::TEXT),
                _ => theme::title(false),
            };
            Line::styled(label.to_owned(), style)
        } else if focused {
            theme::keycap_action(key, label, theme::selected_control(theme::TEXT))
        } else {
            theme::shortcuts(&[(key, label)])
        };

        let width = area.right().saturating_sub(column).min(line.width() as u16);
        if width == 0 {
            break;
        }

        let bounds = Rect::new(column, area.y, width, area.height);
        frame.render_widget(line, bounds);
        hits.push((bounds, code));
        column += width.saturating_add(gap);
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use tempfile::TempDir;

    use crate::projects::{ProjectCommand, Projects};

    use super::*;

    #[test]
    fn wheel_reverses_from_the_last_wrapped_editor_line_before_redraw() {
        use ratatui::{Terminal, backend::TestBackend};

        let mode = EditorInputMode::Standard;
        let mut editor = MarkdownEditor::new("a\nalpha beta gamma delta\nc");
        let mut terminal = Terminal::new(TestBackend::new(7, 2)).unwrap();
        terminal
            .draw(|frame| editor.draw(frame, frame.area(), true, mode, false))
            .unwrap();

        let mut wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        for _ in 0..10 {
            editor.scroll(wheel, mode);
        }

        wheel.kind = MouseEventKind::ScrollUp;
        editor.scroll(wheel, mode);
        editor.handle_key(KeyCode::Char('x').into(), mode);
        assert_eq!(editor.source(), "a\nalpha beta gamma xdelta\nc");
    }

    #[test]
    fn typing_and_escape_during_autosave_commit_the_newest_draft() {
        let library = TempDir::new().unwrap();
        let project = Projects::default()
            .apply(ProjectCommand::Create {
                name: "Notebook fixture".into(),
                papers: Vec::new(),
            })
            .unwrap();
        let path = store::path(library.path(), project);
        let mut notebook = Notebook::in_profile(library.path().to_path_buf());
        assert!(notebook.open(Target {
            id: project,
            name: "Notebook fixture".into()
        }));
        finish_job(&mut notebook);
        notebook.keyboard(KeyCode::Char('e').into());
        assert!(notebook.paste("First draft."));

        let deadline = notebook.document.as_ref().unwrap().autosave_at.unwrap();
        assert!(!notebook.poll(deadline - Duration::from_nanos(1)));
        assert!(notebook.poll(deadline));
        assert!(notebook.paste(" New text during autosave."));
        notebook.keyboard(KeyCode::Esc.into());
        finish_job(&mut notebook);

        assert!(!notebook.is_editing());
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "First draft. New text during autosave."
        );
    }

    fn finish_job(notebook: &mut Notebook) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while notebook.job.is_some() {
            assert!(Instant::now() < deadline, "notebook worker did not finish");
            notebook.poll(Instant::now());
            thread::sleep(Duration::from_millis(5));
        }
    }
}
