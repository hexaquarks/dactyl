mod catalog;
mod view;

use std::{
    cell::{Cell, RefCell},
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::{paper::Paper, paper_source::PaperSource, projects::ProjectId, scrollbar::ListScroll};

use super::{
    Focus, Workspace,
    input::move_list_selection,
    keybindings::{ACTIONS_KEY, EDITOR_ACTIONS_KEY},
    library::search::Search,
    navigation::ReaderOrigin,
    notebook_sources::{self, SourceLink},
    notes::{Notes, Preview},
    sidebar::Destination,
};
pub(super) use catalog::Catalog;
use catalog::{Entry, Kind, Source};

pub(super) const TITLE: &str = "All notes";
pub(super) const NOTE_KEY: char = 'n';

#[derive(Default)]
pub(super) struct AllNotes {
    pub(super) editor: Notes,
    pending: Option<Receiver<Catalog>>,
    catalog: Catalog,
    results: Vec<usize>,
    selected: usize,
    query: String,
    project: Option<ProjectId>,
    kind: Kind,
    behind: Option<NotebookVisit>,
    mode: Mode,
    scroll: RefCell<ListScroll>,
    preview: RefCell<Preview>,
    preview_area: Cell<Rect>,
    header_hits: RefCell<Vec<(Rect, KeyCode)>>,
    hits: RefCell<Vec<(Rect, usize)>>,
}

struct NotebookVisit {
    notebook: Box<super::navigation::NotebookSourceOrigin>,
    previous: Box<AllNotes>,
}

#[derive(Default)]
enum Mode {
    #[default]
    List,
    Search(Box<Search<String>>),
    Preview,
    Edit {
        title: String,
        origin: Destination,
    },
}

impl AllNotes {
    pub(super) fn with_profile(library: &Path, pdf: &Path) -> Self {
        Self {
            editor: Notes::with_profile(library, pdf),
            ..Self::default()
        }
    }

    pub(super) fn editing(&self) -> bool {
        matches!(self.mode, Mode::Edit { .. })
    }

    pub(super) fn typing(&self) -> bool {
        self.editing() || matches!(self.mode, Mode::Search(_))
    }

    fn selected(&self) -> Option<&Entry> {
        self.catalog.notes.get(*self.results.get(self.selected)?)
    }

    pub(super) fn poll(&mut self, saved: &crate::library::SavedPapers) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };

        let mut catalog = match pending.try_recv() {
            Ok(catalog) => catalog,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Catalog {
                warning: Some("Could not load notes".into()),
                ..Catalog::default()
            },
        };

        self.pending = None;
        catalog.resolve_paper_titles(saved);
        let old = std::mem::replace(&mut self.catalog, catalog);
        let previous = self
            .results
            .get(self.selected)
            .and_then(|index| old.notes.get(*index));
        self.filter(previous.map(|entry| &entry.source));
        true
    }

    fn filter(&mut self, retained: Option<&Source>) {
        self.results.clear();

        let project = self.project.and_then(|id| self.catalog.projects.get(id));
        if self.project.is_none() || project.is_some() {
            let query = self.query.to_lowercase();
            for (index, entry) in self.catalog.notes.iter().enumerate() {
                if entry.matches(&query, self.kind, project) {
                    self.results.push(index);
                }
            }
        }

        self.selected = retained
            .and_then(|source| {
                self.results
                    .iter()
                    .position(|&index| self.catalog.notes[index].source == *source)
            })
            .unwrap_or_default();
        if self.results.is_empty() && matches!(self.mode, Mode::Preview) {
            self.mode = Mode::List;
        }
        self.scroll.get_mut().reveal_selection();
        self.update_preview();
    }

    fn select(&mut self, index: usize) {
        self.scroll.get_mut().reveal_selection();
        if index != self.selected {
            self.selected = index;
            self.update_preview();
        }
    }

    fn update_preview(&mut self) {
        let mut preview = Preview::default();
        if let Some(entry) = self.selected() {
            preview = match &entry.source {
                Source::Paper(paper) => Preview::for_paper(paper),
                Source::Notebook(_) => Preview::with_links(|destination| {
                    SourceLink::parse_destination(destination).is_some()
                }),
            };
            preview.replace_source(entry.text.clone());
        }

        *self.preview.get_mut() = preview;
    }

    fn cycle_project(&mut self) {
        let projects = self.catalog.projects.records();
        self.project = match self.project {
            None => projects.first(),
            Some(id) => projects
                .iter()
                .skip_while(|project| project.id() != id)
                .nth(1),
        }
        .map(|project| project.id());
        self.filter(None);
    }

    fn search_key(&mut self, key: KeyEvent) {
        let Mode::Search(field) = &mut self.mode else {
            return;
        };

        match key.code {
            KeyCode::Esc => {
                self.query = field.previous.clone();
                self.mode = Mode::List;
            }
            KeyCode::Enter => self.mode = Mode::List,
            _ => {
                field.edit(key);
                self.query = field.query();
            }
        }
        self.filter(None);
    }

    pub(super) fn paste(&mut self, text: &str, mode: super::EditorInputMode) -> bool {
        match &mut self.mode {
            Mode::Search(field) => {
                field.paste(text);
                self.query = field.query();
                self.filter(None);
                true
            }
            Mode::Edit { .. } => self.editor.handle_paste(text, mode),
            _ => false,
        }
    }
}

impl Workspace {
    pub(super) fn notes_screen(&self) -> bool {
        self.destination == Destination::AllNotes && self.reader.is_none() && self.browse.is_none()
    }

    pub(super) fn notes_focused(&self) -> bool {
        self.notes_screen() && self.focus.get() == Focus::Content
    }

    pub(super) fn reload_notes(&mut self) {
        // Dropping the previous receiver discards late results from an earlier visit.
        let (sender, receiver) = mpsc::channel();
        self.all_notes.pending = Some(receiver);
        self.dashboard.request_notes(sender);
    }

    pub(super) fn show_all_notes(&mut self) {
        if !self.show_saved_papers() {
            return;
        }

        self.destination = Destination::AllNotes;
        let editor = std::mem::take(&mut self.all_notes.editor);
        self.all_notes = AllNotes {
            editor,
            ..AllNotes::default()
        };
        self.reload_notes();
    }

    /// Show only the paper notes belonging to the current notebook's project.
    pub(super) fn open_project_paper_notes(&mut self, project_id: ProjectId) {
        if !self.notebook_screen()
            || self.destination != Destination::ProjectNotebook(project_id)
            || !self.notebook.ready_to_leave()
        {
            return;
        }

        // The notebook can itself have been opened from a filtered All notes list.
        let notebook = self.suspend_notebook(project_id);
        let mut previous = Box::new(std::mem::take(&mut self.all_notes));

        self.all_notes.editor = std::mem::take(&mut previous.editor);
        self.all_notes.behind = Some(NotebookVisit { notebook, previous });
        self.all_notes.project = Some(project_id);
        self.all_notes.kind = Kind::Paper;

        self.destination = Destination::AllNotes;
        self.focus_pane(Focus::Content);
        self.reload_notes();
    }

    pub(super) fn paper_row_note(&self) -> Option<&Paper> {
        if self.reader.is_some() || self.browse.is_some() {
            return None;
        }

        let paper = match self.destination {
            Destination::Saved if !self.dashboard.editing_filter() => {
                self.dashboard.openable_paper()
            }
            Destination::ProjectPapers(_) => self.selected_project_paper(),
            _ => None,
        }?;
        self.dashboard
            .note_summaries
            .contains_key(&paper.id)
            .then_some(paper)
    }

    pub(super) fn edit_paper_note(&mut self, paper: Paper) {
        if self.all_notes.editing() && !self.finish_note_edit() {
            return;
        }

        self.all_notes.editor.visible = true;
        self.all_notes.editor.attach(&paper, None);
        self.all_notes.mode = Mode::Edit {
            title: paper.title,
            origin: self.destination,
        };
        self.destination = Destination::AllNotes;
        self.focus_pane(Focus::Content);
    }

    pub(super) fn finish_note_edit(&mut self) -> bool {
        let Mode::Edit { origin, .. } = self.all_notes.mode else {
            return true;
        };

        if self.all_notes.editor.flush().is_err() {
            self.focus_pane(Focus::Content);
            return false;
        }

        self.all_notes.editor.detach();
        self.all_notes.mode = Mode::List;
        self.destination = origin;
        self.dashboard.refresh_note_summaries();
        if origin == Destination::AllNotes {
            self.reload_notes();
        }
        true
    }

    fn open_notebook_note(&mut self, edit: bool) {
        let Some(Source::Notebook(project)) = self.all_notes.selected().map(|entry| &entry.source)
        else {
            return;
        };

        self.show_project_notebook(*project, true);
        if edit && self.notebook_screen() {
            self.notebook.edit_from_list();
        }
    }

    fn note_edit_key(&self, entry: &Entry) -> Option<KeyCode> {
        if let Source::Notebook(id) = entry.source {
            self.notebook_target(id)?;
        }

        let notes = &self.all_notes;
        if notes.behind.is_none() && matches!(notes.mode, Mode::List) {
            Some(KeyCode::Enter)
        } else {
            Some(KeyCode::Char('e'))
        }
    }

    fn edit_selected_note(&mut self) {
        match self.all_notes.selected().map(|entry| &entry.source) {
            Some(Source::Notebook(_)) => self.open_notebook_note(true),
            Some(Source::Paper(paper)) => self.edit_paper_note(paper.as_ref().clone()),
            None => {}
        }
    }

    fn note_page_actions(&mut self) {
        let notes = &self.all_notes;
        if notes.editing() {
            let Some(paper) = notes.editor.link_paper() else {
                return;
            };

            let link = notes.editor.link_at_cursor();
            self.open_page_actions(paper.clone(), link);
        } else if notes.pending.is_none()
            && let Some(entry) = notes.selected()
            && let Source::Paper(paper) = &entry.source
        {
            let links = notebook_sources::extract(&entry.text);
            self.open_page_actions(paper.as_ref().clone(), links);
        }
    }

    pub(super) fn follow_note_link(&mut self, link: SourceLink) {
        let notes = &self.all_notes;
        let editing = notes.editing();
        let paper = if editing {
            notes.editor.link_paper().cloned()
        } else {
            match notes.selected().map(|entry| &entry.source) {
                Some(Source::Paper(paper)) => Some(paper.as_ref().clone()),
                Some(Source::Notebook(_)) => Some(self.paper_for_source(&link)),
                None => None,
            }
        };
        let Some(paper) = paper.filter(|paper| &paper.id == link.paper_id()) else {
            return;
        };

        let Some(page) = link.page() else {
            if !editing && self.prepare_paper_change() {
                self.start_reader(paper.with_exact_pdf_url(), ReaderOrigin::AllNotes);
            }
            return;
        };

        if !self.prepare_note_reader() {
            return;
        }

        // Finishing the standalone editor restores the list it was opened from.
        let origin = match self.destination {
            Destination::Saved => ReaderOrigin::Saved(self.dashboard.origin()),
            Destination::ReadingQueue => ReaderOrigin::ReadingQueue(paper.id.clone()),
            Destination::ProjectPapers(id) => ReaderOrigin::ProjectPapers(id),
            _ => ReaderOrigin::AllNotes,
        };
        let source = PaperSource::new(paper, page);
        self.start_reader_instance(super::reader::Reader::for_source(source), origin);
    }

    fn prepare_note_reader(&mut self) -> bool {
        if !self.all_notes.editing() {
            if !self.prepare_paper_change() {
                return false;
            }
            self.notes.visible = true;
            return true;
        }

        // Keep the same text area and undo history. Detached edits never bookmark a paper.
        if self.all_notes.editor.flush().is_err() {
            return false;
        }

        self.all_notes.editor.take_nonempty_write();
        let editor = self.all_notes.editor.suspend();
        if !self.prepare_paper_change() {
            self.all_notes.editor = editor;
            return false;
        }

        self.notes = editor;
        true
    }

    fn open_note_paper(&mut self) {
        let Some(Source::Paper(paper)) = self.all_notes.selected().map(|entry| &entry.source)
        else {
            return;
        };
        let paper = paper.as_ref().clone().with_exact_pdf_url();

        self.notes.visible = true;
        self.start_reader(paper, ReaderOrigin::AllNotes);
    }

    pub(super) fn notes_key(&mut self, key: KeyEvent) {
        if self.all_notes.editing()
            && (key.code, key.modifiers)
                == (KeyCode::Char(EDITOR_ACTIONS_KEY), KeyModifiers::CONTROL)
        {
            self.note_page_actions();
            return;
        }

        let mode = self.editor_input_mode();
        let notes = &mut self.all_notes;

        match &mut notes.mode {
            Mode::Edit { .. } => {
                if !notes.editor.handle_key(key, mode) && key.code == KeyCode::Esc {
                    self.finish_note_edit();
                }
                return;
            }
            Mode::Search(_) => {
                notes.search_key(key);
                return;
            }
            _ => {}
        }

        if key.modifiers != KeyModifiers::NONE {
            return;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Left if matches!(notes.mode, Mode::Preview) => {
                notes.mode = Mode::List;
            }
            KeyCode::Esc => {
                if let Some(mut visit) = notes.behind.take() {
                    visit.previous.editor = std::mem::take(&mut notes.editor);
                    self.all_notes = *visit.previous;
                    self.restore_notebook_source(*visit.notebook);
                } else {
                    self.focus_pane(Focus::Navigation);
                }
            }
            KeyCode::Char('/') => {
                let field = Search::new(notes.query.clone(), notes.query.clone());
                notes.mode = Mode::Search(Box::new(field));
            }
            KeyCode::Char('t') if notes.behind.is_none() => {
                notes.mode = Mode::List;
                notes.kind = notes.kind.next();
                notes.filter(None);
            }
            KeyCode::Char('f') if notes.behind.is_none() => {
                notes.mode = Mode::List;
                notes.cycle_project();
            }
            KeyCode::Char('r') => self.reload_notes(),
            _ if notes.pending.is_some() => {}
            KeyCode::Enter | KeyCode::Right => {
                let Some(entry) = self.all_notes.selected() else {
                    return;
                };

                if self.note_edit_key(entry) == Some(key.code) {
                    self.edit_selected_note();
                } else {
                    self.all_notes.mode = Mode::Preview;
                }
            }
            KeyCode::Char('e') => self.edit_selected_note(),
            KeyCode::Char('o') => self.open_notebook_note(false),
            KeyCode::Char(ACTIONS_KEY) => self.note_page_actions(),
            KeyCode::Char('p') => self.open_note_paper(),
            _ if matches!(notes.mode, Mode::Preview) => notes.preview.get_mut().handle_key(key),
            code => {
                let page = notes.hits.borrow().len();
                let next = move_list_selection(code, notes.selected, notes.results.len(), page);
                notes.select(next);
            }
        }
    }
}
