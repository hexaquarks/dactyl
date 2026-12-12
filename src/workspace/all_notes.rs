mod catalog;
mod view;

use std::{
    cell::RefCell,
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::{paper::Paper, projects::ProjectId, scrollbar::ListScroll};

use super::{
    Focus, Workspace,
    input::move_list_selection,
    library::search::Search,
    navigation::ReaderOrigin,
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
    Preview(Box<RefCell<Preview>>),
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

    pub(super) fn poll(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };

        let catalog = match pending.try_recv() {
            Ok(catalog) => catalog,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Catalog {
                warning: Some("Could not load notes".into()),
                ..Catalog::default()
            },
        };

        self.pending = None;
        let old = std::mem::replace(&mut self.catalog, catalog);
        let previous = self
            .results
            .get(self.selected)
            .and_then(|index| old.notes.get(*index));
        self.filter();

        if let Some(previous) = previous
            && let Some(index) = self
                .results
                .iter()
                .position(|&index| self.catalog.notes[index].source == previous.source)
        {
            self.selected = index;
            if let Mode::Preview(preview) = &mut self.mode {
                preview
                    .get_mut()
                    .replace_source(self.catalog.notes[self.results[index]].text.clone());
            }
        } else if matches!(self.mode, Mode::Preview(_)) {
            self.mode = Mode::List;
        }
        true
    }

    fn filter(&mut self) {
        self.selected = 0;
        self.scroll.get_mut().reveal_selection();
        self.results.clear();

        let project = self.project.and_then(|id| self.catalog.projects.get(id));
        if self.project.is_some() && project.is_none() {
            return;
        }

        let query = self.query.to_lowercase();
        for (index, entry) in self.catalog.notes.iter().enumerate() {
            if entry.matches(&query, self.kind, project) {
                self.results.push(index);
            }
        }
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
        self.filter();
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
        self.filter();
    }

    pub(super) fn paste(&mut self, text: &str, mode: super::EditorInputMode) -> bool {
        match &mut self.mode {
            Mode::Search(field) => {
                field.paste(text);
                self.query = field.query();
                self.filter();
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
        self.dashboard.noted.contains(&paper.id).then_some(paper)
    }

    pub(super) fn edit_paper_note(&mut self, paper: Paper) {
        if self.all_notes.editing() && !self.finish_note_edit() {
            return;
        }

        self.all_notes.editor.visible = true;
        self.all_notes.editor.attach(&paper);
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
        self.dashboard.refresh_note_ids();
        if origin == Destination::AllNotes {
            self.reload_notes();
        }
        true
    }

    fn open_note(&mut self, edit: bool) {
        let Some(entry) = self.all_notes.selected() else {
            return;
        };

        match &entry.source {
            Source::Notebook(id) if self.notebook_target(*id).is_some() => {
                self.show_project_notebook(*id, true);
                if edit && self.notebook_screen() {
                    self.notebook.edit_when_loaded();
                }
            }
            Source::Paper(paper) if edit => self.edit_paper_note(paper.as_ref().clone()),
            _ => {
                let mut preview = Preview::default();
                preview.replace_source(entry.text.clone());
                self.all_notes.mode = Mode::Preview(Box::new(RefCell::new(preview)));
            }
        }
    }

    pub(super) fn notes_key(&mut self, key: KeyEvent) {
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
            Mode::Preview(preview)
                if !matches!(key.code, KeyCode::Char('e' | 'p') | KeyCode::Esc) =>
            {
                preview.get_mut().handle_key(key);
                return;
            }
            _ => {}
        }

        if key.modifiers != KeyModifiers::NONE {
            return;
        }

        match key.code {
            KeyCode::Esc if matches!(notes.mode, Mode::Preview(_)) => notes.mode = Mode::List,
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
                notes.kind = notes.kind.next();
                notes.filter();
            }
            KeyCode::Char('f') if notes.behind.is_none() => notes.cycle_project(),
            KeyCode::Char('r') => self.reload_notes(),
            _ if notes.pending.is_some() => {}
            KeyCode::Enter => self.open_note(false),
            KeyCode::Char('e') => self.open_note(true),
            KeyCode::Char('p') => {
                if let Some(Entry {
                    source: Source::Paper(paper),
                    ..
                }) = notes.selected()
                {
                    let source = paper.as_ref().clone().with_exact_pdf_url();
                    self.start_reader(source, ReaderOrigin::AllNotes);
                }
            }
            code => {
                let page = notes.hits.borrow().len();
                notes.selected =
                    move_list_selection(code, notes.selected, notes.results.len(), page);
                notes.scroll.get_mut().reveal_selection();
            }
        }
    }
}
