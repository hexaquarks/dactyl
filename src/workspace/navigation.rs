use crate::page_graphics::PdfViewport;
use crate::paper::{Paper, PaperId};
use crate::projects::ProjectId;

use super::{
    Focus, Workspace, discovery, library,
    notebook::Document as NotebookDocument,
    notes::Notes,
    pdf_loads::LoadMode,
    reader::Reader,
    sidebar::{self, Action, Destination},
};

pub(super) enum ReaderOrigin {
    AllNotes,
    Saved(library::Origin),
    ReadingQueue(PaperId),
    Inbox,
    Browse(Box<BrowseOrigin>),
    ProjectPapers(ProjectId),
    ProjectQuestions(ProjectId),
    ProjectNotebook(Box<NotebookSourceOrigin>),
}

pub(super) struct NotebookOrigin {
    panes: PaneOrigin,
    reader: Option<SuspendedReader>,
}

pub(super) struct NotebookSourceOrigin {
    project: ProjectId,
    document: NotebookDocument,
    behind: Option<NotebookOrigin>,
}

pub(super) struct BrowseVisit {
    destination: Destination,
    behind: PaneOrigin,
    entry: BrowseEntry,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowseEntry {
    Shortcut,
    Destination,
    Startup,
}

pub(super) struct BrowseOrigin {
    visit: BrowseVisit,
    results: discovery::Origin,
    behind: Option<SuspendedReader>,
    reopened_reader: Option<ReopenedReader>,
}

enum ReopenedReader {
    AllNotes,
    ReadingQueue(PaperId),
    Inbox,
    ProjectPapers(ProjectId),
    ProjectQuestions(ProjectId),
    ProjectNotebook(Box<NotebookSourceOrigin>),
}

struct SuspendedReader {
    reader: Reader,
    viewport: Option<PdfViewport>,
    origin: Option<ReaderOrigin>,
    notes: Notes,
}

#[derive(Clone, Copy)]
struct PaneOrigin {
    destination: Destination,
    focus: Focus,
    last_work_pane: Focus,
    zoom: Option<Focus>,
    sidebar: Option<(sidebar::Origin, bool)>,
}

impl ReaderOrigin {
    pub(super) fn notebook_source(&self) -> Option<&NotebookSourceOrigin> {
        match self {
            Self::ProjectNotebook(origin) => Some(origin),
            Self::Browse(origin) => match &origin.reopened_reader {
                Some(ReopenedReader::ProjectNotebook(origin)) => Some(origin),
                _ => None,
            },
            _ => None,
        }
    }

    fn into_notebook_source(self) -> Option<Box<NotebookSourceOrigin>> {
        match self {
            Self::ProjectNotebook(origin) => Some(origin),
            Self::Browse(origin) => match origin.reopened_reader {
                Some(ReopenedReader::ProjectNotebook(origin)) => Some(origin),
                _ => None,
            },
            _ => None,
        }
    }

    fn take_interrupted_reader(&mut self, id: &PaperId) -> Option<SuspendedReader> {
        let Self::Browse(origin) = self else {
            return None;
        };

        let interrupted = origin.behind.as_mut()?;
        if interrupted.reader.paper.id == *id {
            return origin.behind.take();
        }

        interrupted.origin.as_mut()?.take_interrupted_reader(id)
    }
}

impl Workspace {
    fn pane_origin(&self) -> PaneOrigin {
        let focus = self.focus.get();
        PaneOrigin {
            destination: self.destination,
            focus,
            last_work_pane: self.last_work_pane,
            zoom: self.zoom,
            sidebar: (focus == Focus::Navigation)
                .then(|| (self.sidebar.origin(), self.wide_tree_visible)),
        }
    }

    fn restore_panes(&mut self, origin: PaneOrigin) {
        self.destination = origin.destination.available();
        self.focus.set(origin.focus);
        self.last_work_pane = origin.last_work_pane;
        self.zoom = origin.zoom;
        if let Some((sidebar, tree_visible)) = origin.sidebar {
            self.wide_tree_visible = tree_visible;
            self.sidebar
                .restore(sidebar, &self.discovery.favorite_subjects());
        }
        self.reindex_project_papers();
    }

    pub(super) fn show_discovery(&mut self) {
        self.show_browse(Destination::Browse, BrowseEntry::Shortcut);
    }

    pub(super) fn start_in_browse(&mut self) {
        self.show_browse(Destination::Browse, BrowseEntry::Startup);
        self.discovery.focus_papers();
    }

    pub(super) fn browse_inbox_subjects(&mut self) {
        let subjects = self.discovery.favorite_subjects();
        let destination = match subjects.as_slice() {
            [code] => Destination::Followed(code),
            _ => Destination::Browse,
        };
        self.show_browse(destination, BrowseEntry::Shortcut);
        if self.browse.is_some() && !matches!(destination, Destination::Followed(_)) {
            self.discovery.show_inbox_subjects(!subjects.is_empty());
        }
    }

    fn show_browse(&mut self, destination: Destination, entry: BrowseEntry) {
        if entry == BrowseEntry::Shortcut
            && let Some(visit) = &mut self.browse
        {
            if visit.destination != destination {
                self.discovery.close_details();
                let scope = match destination {
                    Destination::Followed(code) => Some(code),
                    _ => None,
                };
                self.discovery.open_scope(scope);
                visit.destination = destination;
                self.destination = destination;
            }
            self.focus_pane(Focus::Content);
            return;
        }
        if !self.flush_notes_before_leaving() {
            return;
        }

        self.dashboard.queue.depart();
        self.project_ui.clear_feedback();
        let behind = self.pane_origin();
        self.discovery.close_details();
        if entry != BrowseEntry::Shortcut {
            self.reader_origin = None;
            self.notes.detach();
            self.reset_reader();
        }

        match (destination, entry) {
            (Destination::Followed(code), _) => self.discovery.open_scope(Some(code)),
            (Destination::Browse, BrowseEntry::Destination | BrowseEntry::Startup) => {
                let use_default_subject = entry == BrowseEntry::Destination;
                self.discovery.open_general(use_default_subject);
            }
            _ => self.discovery.open_scope(None),
        }

        self.browse = Some(BrowseVisit {
            destination,
            behind,
            entry,
        });
        self.destination = destination;
        self.focus_pane(Focus::Content);
        self.graphics.get_mut().set_occluded(true);
    }

    pub(super) fn back_from_browse(&mut self) {
        if self.browse_can_go_back() {
            self.dismiss_browse();
        }
    }

    pub(super) fn browse_can_go_back(&self) -> bool {
        self.browse
            .as_ref()
            .is_some_and(|visit| visit.entry == BrowseEntry::Shortcut)
    }

    pub(super) fn dismiss_browse(&mut self) {
        if let Some(visit) = self.browse.take() {
            self.discovery.close_details();
            self.restore_panes(visit.behind);
        }
    }

    pub(super) fn apply_sidebar_action(&mut self, action: Action) {
        let Action::Navigate(destination) = action;
        if self.notebook_screen() {
            if destination == self.destination {
                self.focus_pane(Focus::Content);
                return;
            }
            if !self.flush_notes_before_leaving() {
                return;
            }

            self.notebook.close();
            self.notebook_origin = None;
        }

        match destination {
            Destination::AllNotes => self.show_all_notes(),
            Destination::Inbox => self.show_inbox(),
            Destination::ReadingQueue => {
                self.show_reading_queue();
            }
            Destination::Saved => {
                self.show_saved_papers();
            }
            Destination::Browse | Destination::Followed(_) => {
                self.show_browse(destination, BrowseEntry::Destination);
            }
            Destination::ManageProjects | Destination::ProjectPapers(_) => {
                self.show_project_destination(destination);
            }
            Destination::ProjectQuestions(id) => self.show_question_project(id),
            Destination::ProjectNotebook(id) => {
                self.show_project_notebook(id, false);
            }
        }
    }

    pub(super) fn show_saved_papers(&mut self) -> bool {
        if !self.prepare_paper_change() {
            return false;
        }

        self.dashboard.queue.depart();
        self.project_ui.clear_feedback();
        self.browse = None;
        self.discovery.close_details();
        self.reader_origin = None;
        self.reset_reader();
        self.destination = Destination::Saved;
        self.focus_pane(Focus::Content);
        self.dashboard.refresh();
        self.refresh_projects();
        true
    }

    pub(super) fn open_discovery_result(&mut self, paper: Paper) {
        if self.browse.is_none() || !self.flush_notes_before_leaving() {
            return;
        }

        let results = self.discovery.origin();
        let mut visit = self.browse.take().expect("Browse produced the paper");
        self.discovery.clear_findings();
        self.discovery.preview.get_mut().hide();
        self.destination = visit.destination;

        if visit.entry == BrowseEntry::Shortcut
            && !self.reading_edition(&paper.id)
            && let Some(interrupted) = self
                .reader_origin
                .as_mut()
                .and_then(|origin| origin.take_interrupted_reader(&paper.id))
        {
            // An already visited edition keeps its position and replaces its old return address.
            self.reset_reader();
            self.resume_reader(interrupted);
        }

        if self.reading_edition(&paper.id) {
            // Reselecting the current edition updates its route without nesting another reader.
            let (behind, reopened_reader) = match self.reader_origin.take() {
                Some(ReaderOrigin::Browse(origin)) if visit.entry == BrowseEntry::Shortcut => {
                    visit.behind = origin.visit.behind;
                    (origin.behind, origin.reopened_reader)
                }
                Some(ReaderOrigin::Inbox) if visit.entry == BrowseEntry::Shortcut => {
                    visit.behind.destination = Destination::Inbox;
                    (None, Some(ReopenedReader::Inbox))
                }
                Some(ReaderOrigin::ReadingQueue(id)) if visit.entry == BrowseEntry::Shortcut => {
                    visit.behind.destination = Destination::ReadingQueue;
                    (None, Some(ReopenedReader::ReadingQueue(id)))
                }
                Some(ReaderOrigin::ProjectPapers(id)) if visit.entry == BrowseEntry::Shortcut => {
                    visit.behind.destination = Destination::ProjectPapers(id);
                    (None, Some(ReopenedReader::ProjectPapers(id)))
                }
                Some(ReaderOrigin::AllNotes) if visit.entry == BrowseEntry::Shortcut => {
                    visit.behind.destination = Destination::AllNotes;
                    (None, Some(ReopenedReader::AllNotes))
                }
                Some(ReaderOrigin::ProjectQuestions(id))
                    if visit.entry == BrowseEntry::Shortcut =>
                {
                    visit.behind.destination = Destination::ProjectQuestions(id);
                    (None, Some(ReopenedReader::ProjectQuestions(id)))
                }
                Some(ReaderOrigin::ProjectNotebook(origin))
                    if visit.entry == BrowseEntry::Shortcut =>
                {
                    visit.behind.destination = Destination::ProjectNotebook(origin.project);
                    (None, Some(ReopenedReader::ProjectNotebook(origin)))
                }
                _ => {
                    visit.behind = PaneOrigin::saved_list();
                    (None, None)
                }
            };
            self.reader_origin = Some(ReaderOrigin::Browse(Box::new(BrowseOrigin {
                visit,
                results,
                behind,
                reopened_reader,
            })));
            self.focus_pane(Focus::Content);
            return;
        }

        let mut behind = None;
        if let Some(reader) = self.reader.take() {
            if visit.entry == BrowseEntry::Shortcut {
                let side_mode = self.notes.visible;
                behind = Some(SuspendedReader {
                    reader,
                    viewport: self.graphics.get_mut().take_viewport(),
                    origin: self.reader_origin.take(),
                    notes: self.notes.suspend(),
                });
                self.notes.visible = side_mode;
            } else {
                visit.behind = PaneOrigin::saved_list();
                self.notes.detach();
            }
        }

        let origin = ReaderOrigin::Browse(Box::new(BrowseOrigin {
            visit,
            results,
            behind,
            reopened_reader: None,
        }));
        self.start_reader(paper, origin);
    }

    pub(super) fn return_from_paper(&mut self) {
        // A Browse shortcut that reselected the same paper shares the live reader.
        let keep_reader = matches!(
            self.reader_origin.as_ref(),
            Some(ReaderOrigin::Browse(origin)) if origin.reopened_reader.is_some()
        );
        let can_return = if keep_reader {
            self.flush_notes_before_leaving()
        } else {
            self.prepare_paper_change()
        };
        if !can_return {
            return;
        }

        if !keep_reader {
            self.reset_reader();
        }

        match self.reader_origin.take() {
            Some(ReaderOrigin::Saved(origin)) => {
                self.dashboard.restore(origin);
                self.restore_panes(PaneOrigin::saved_list());
                self.dashboard.refresh();
            }
            Some(ReaderOrigin::AllNotes) => {
                self.destination = Destination::AllNotes;
                self.focus_pane(Focus::Content);
                self.reload_notes();
            }
            Some(ReaderOrigin::ReadingQueue(id)) => {
                self.destination = Destination::ReadingQueue;
                self.dashboard.queue.select(id);
                self.dashboard
                    .queue_job(super::queue_worker::QueueJob::Refresh);
                self.focus_pane(Focus::Content);
            }
            Some(ReaderOrigin::Browse(mut origin)) => {
                self.reader_origin = origin.reopened_reader.take().map(|reader| match reader {
                    ReopenedReader::ReadingQueue(id) => ReaderOrigin::ReadingQueue(id),
                    ReopenedReader::AllNotes => ReaderOrigin::AllNotes,
                    ReopenedReader::Inbox => ReaderOrigin::Inbox,
                    ReopenedReader::ProjectPapers(id) => ReaderOrigin::ProjectPapers(id),
                    ReopenedReader::ProjectQuestions(id) => ReaderOrigin::ProjectQuestions(id),
                    ReopenedReader::ProjectNotebook(origin) => {
                        ReaderOrigin::ProjectNotebook(origin)
                    }
                });
                self.restore_browse(*origin);
            }
            Some(ReaderOrigin::Inbox) => self.restore_inbox_origin(),
            Some(ReaderOrigin::ProjectQuestions(id)) => self.show_question_project(id),
            Some(ReaderOrigin::ProjectNotebook(origin)) => self.restore_notebook_source(*origin),
            Some(ReaderOrigin::ProjectPapers(id)) => {
                self.destination = Destination::ProjectPapers(id);
                self.focus_pane(Focus::Content);
                self.dashboard.refresh();
                self.refresh_projects();
            }
            None => self.restore_panes(PaneOrigin::saved_list()),
        }
    }

    pub(super) fn show_project_notebook(&mut self, id: ProjectId, remember_origin: bool) {
        let Some(target) = self.notebook_target(id) else {
            return;
        };
        if !self.flush_notes_before_leaving() || !self.notebook.open(target) {
            return;
        }

        self.notebook.set_input_mode(self.editor_input_mode());
        self.dismiss_browse();
        self.notebook_origin = remember_origin.then(|| {
            let panes = self.pane_origin();
            let reader = self.reader.take().map(|reader| SuspendedReader {
                reader,
                viewport: self.graphics.get_mut().take_viewport(),
                origin: self.reader_origin.take(),
                notes: self.notes.suspend(),
            });

            NotebookOrigin { panes, reader }
        });
        self.reader_origin = None;
        self.notes.detach();
        self.reset_reader();
        self.destination = Destination::ProjectNotebook(id);
        self.notebook.appended = None;
        self.focus_pane(Focus::Content);
    }

    pub(super) fn close_notebook_destination(&mut self) {
        self.notebook.close();
        if let Some(origin) = self.notebook_origin.take() {
            if origin.panes.destination == Destination::AllNotes {
                self.reload_notes();
            }
            self.restore_panes(origin.panes);
            if let Some(reader) = origin.reader {
                self.resume_reader(reader);
                self.load_reader_chat(false);
            }
        } else if let Destination::ProjectNotebook(id) = self.destination {
            self.show_project_destination(Destination::ProjectPapers(id));
        }
    }

    pub(super) fn leave_notebook_for_source(&mut self, project: ProjectId) -> ReaderOrigin {
        ReaderOrigin::ProjectNotebook(self.suspend_notebook(project))
    }

    pub(super) fn suspend_notebook(&mut self, project: ProjectId) -> Box<NotebookSourceOrigin> {
        let document = self.notebook.suspend();
        Box::new(NotebookSourceOrigin {
            project,
            document,
            behind: self.notebook_origin.take(),
        })
    }

    pub(super) fn return_to_citing_notebook(&mut self, project: ProjectId) -> bool {
        let source = self
            .reader_origin
            .as_ref()
            .and_then(ReaderOrigin::notebook_source);
        if !source.is_some_and(|source| source.project == project) {
            return false;
        }
        if !self.prepare_paper_change() {
            return true;
        }

        self.dismiss_browse();
        // The notebook is already behind this reader. Reuse it when the reader appends to it.
        let origin = self
            .reader_origin
            .take()
            .and_then(ReaderOrigin::into_notebook_source)
            .expect("the cited notebook matches the capture destination");
        self.reset_reader();
        self.restore_notebook_source(*origin);
        true
    }

    pub(super) fn restore_notebook_source(&mut self, origin: NotebookSourceOrigin) {
        self.destination = Destination::ProjectNotebook(origin.project);
        self.notebook_origin = origin.behind;
        self.notebook.appended = None;
        self.notebook.resume(origin.document);
        self.notebook.set_input_mode(self.editor_input_mode());
        self.focus_pane(Focus::Content);
    }

    fn restore_browse(&mut self, origin: BrowseOrigin) {
        self.restore_panes(origin.visit.behind);
        if let Some(behind) = origin.behind {
            self.resume_reader(behind);
        } else {
            self.dashboard.refresh();
        }

        self.discovery.restore(origin.results);
        self.destination = origin.visit.destination;
        self.browse = Some(origin.visit);
        self.focus_pane(Focus::Content);
    }

    fn reading_edition(&self, id: &PaperId) -> bool {
        self.reader
            .as_ref()
            .is_some_and(|reader| reader.paper.id == *id)
    }

    fn resume_reader(&mut self, interrupted: SuspendedReader) {
        if interrupted.reader.is_loading()
            && let Some(loads) = &mut self.pdf_loads
        {
            loads.request(&interrupted.reader.paper, LoadMode::Open);
        }

        if let Some(viewport) = interrupted.viewport {
            self.graphics.get_mut().restore_viewport(viewport);
        }

        self.page_visit = None;
        self.reader = Some(interrupted.reader);
        self.reader_origin = interrupted.origin;
        self.notes = interrupted.notes;
    }
}

impl PaneOrigin {
    fn saved_list() -> Self {
        Self {
            destination: Destination::Saved,
            focus: Focus::Content,
            last_work_pane: Focus::Content,
            zoom: None,
            sidebar: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::Projects;

    #[test]
    fn question_return_addresses_keep_the_project_when_restoring_panes_or_leaving_a_reader() {
        let mut projects = Projects::default();
        let id = projects.create("Replication").unwrap();
        let questions = Destination::ProjectQuestions(id);
        let expected = if cfg!(feature = "project-questions") {
            questions
        } else {
            Destination::ProjectPapers(id)
        };

        let mut workspace = Workspace::default();
        workspace.project_ui.replace(projects);
        workspace.destination = questions;
        workspace.show_discovery();
        workspace.dismiss_browse();
        assert!(workspace.destination == expected);

        workspace.destination = Destination::Saved;
        workspace.reader_origin = Some(ReaderOrigin::ProjectQuestions(id));
        workspace.return_from_paper();
        assert!(workspace.destination == expected);
    }
}
