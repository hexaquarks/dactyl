use crossterm::event::{KeyEvent, MouseEvent};
use ratatui::{Frame, layout::Rect};

use crate::{
    page_graphics::GraphicsStatus,
    paper::{Paper, PaperId},
    paper_source::PaperSource,
    pdf::PdfDocument,
    project_questions::ProjectQuestion,
    projects::ProjectId,
};

use super::{
    Workspace,
    notebook::{Navigation, ReaderAction},
    notebook_capture::{Capture, Command, Target},
    notebook_sources::SourceLink,
    pdf_loading::Surface,
    pdf_loads::LoadMode,
    sidebar::Destination,
    view::draw_empty_state,
};

pub(super) struct CitationPdf {
    id: PaperId,
    result: Option<std::io::Result<PdfDocument>>,
}

impl Workspace {
    // Sources and the reader are mutually exclusive. Share the bounded PDF workers
    // without marking a preview as opened or updating the paper's reading position.
    pub(super) fn poll_citation(&mut self) -> bool {
        let source = self
            .notebook
            .selected_source()
            .filter(|_| self.notebook_screen());
        let Some(source) = source else {
            if self.citation.take().is_some() && self.reader.is_none() {
                self.graphics.get_mut().clear();
                if let Some(loads) = &mut self.pdf_loads {
                    loads.cancel_queued();
                }
            }
            return false;
        };

        let id = source.paper_id();
        if self.citation.as_ref().is_none_or(|pdf| &pdf.id != id) {
            let paper = self.paper_for_source(source).with_exact_pdf_url();
            let Some(loads) = &mut self.pdf_loads else {
                return false;
            };

            self.graphics.get_mut().clear();
            loads.request(&paper, LoadMode::Open);
            self.citation = Some(CitationPdf {
                id: id.clone(),
                result: None,
            });
        }

        let pdf = self.citation.as_mut().expect("selected edition");
        if pdf.result.is_none() {
            pdf.result = self
                .pdf_loads
                .as_mut()
                .and_then(|loads| loads.poll(Some(id)));
            return pdf.result.is_some();
        }

        false
    }

    pub(super) fn draw_citation(&self, frame: &mut Frame, area: Rect) {
        let Some(source) = self.notebook.selected_source() else {
            return;
        };
        let id = source.paper_id();
        let result = self
            .citation
            .as_ref()
            .filter(|pdf| &pdf.id == id)
            .and_then(|pdf| pdf.result.as_ref());

        let mut graphics = self.graphics.borrow_mut();
        let message = match result {
            None => "Opening PDF…",
            Some(Err(_)) => {
                draw_empty_state(frame, area, "PDF unavailable");
                return;
            }
            Some(Ok(document)) => {
                let count = document.page_count();
                let page = source.page().map_or_else(
                    || self.dashboard.position(id).page.clamp(1, count),
                    |page| page.get(),
                );
                if page > count {
                    draw_empty_state(
                        frame,
                        area,
                        &format!("Page {page} unavailable. PDF has {count} physical pages."),
                    );
                    return;
                }

                match graphics.draw_citation(frame, area, document, page) {
                    GraphicsStatus::Pdf => return,
                    GraphicsStatus::Loading => "Rendering PDF…",
                    GraphicsStatus::Failed => {
                        draw_empty_state(frame, area, "Could not render PDF.");
                        return;
                    }
                }
            }
        };

        if !graphics.is_occluded() {
            self.pdf_loading
                .draw(frame, area, Surface::Reader, id, Some(message));
        }
    }

    pub(super) fn notebook_screen(&self) -> bool {
        self.reader.is_none()
            && self.browse.is_none()
            && matches!(self.destination, Destination::ProjectNotebook(_))
    }

    pub(super) fn notebook_target(&self, id: ProjectId) -> Option<Target> {
        self.project_ui
            .projects()
            .get(id)
            .filter(|project| !project.is_archived())
            .map(|project| Target {
                id,
                name: project.name().to_owned(),
            })
    }

    fn notebook_targets(&self) -> Vec<Target> {
        self.project_ui
            .projects()
            .records()
            .iter()
            .filter_map(|project| self.notebook_target(project.id()))
            .collect()
    }

    pub(super) fn has_notebook_target(&self) -> bool {
        self.project_ui
            .projects()
            .records()
            .iter()
            .any(|project| !project.is_archived())
    }

    pub(super) fn open_appended_notebook(&mut self) {
        let Some(project) = self.notebook.appended.as_ref().map(|target| target.id) else {
            return;
        };

        if !self.return_to_citing_notebook(project) {
            self.show_project_notebook(project, true);
        }
    }

    pub(super) fn capture_question_to_notebook(
        &mut self,
        project: ProjectId,
        question: &ProjectQuestion,
    ) {
        let mut targets = self.notebook_targets();
        if let Some(index) = targets.iter().position(|target| target.id == project) {
            targets.rotate_left(index);
        }
        let sources = question
            .origin()
            .into_iter()
            .chain(question.evidence())
            .map(|source| (source.paper().clone(), source.page()))
            .collect();

        self.notebook.capture = Some(Capture::question(
            question.text(),
            question.answer(),
            sources,
            targets,
        ));
        self.graphics.get_mut().set_occluded(true);
    }

    pub(super) fn begin_notebook_capture(&mut self, action: ReaderAction, expected: &PaperId) {
        let Some(source) = self
            .current_paper_source()
            .filter(|source| &source.paper().id == expected)
        else {
            return;
        };
        let paper = source.paper().clone();
        let page = source.page();
        let targets = self.notebook_targets();
        let capture = match action {
            ReaderAction::Page => Capture::page(paper, page, "", targets),
            ReaderAction::Note => Capture::note(paper, page, &self.notes.selection(), targets),
            ReaderAction::Chat => {
                let turns = self.assistant.finalized_turns(&paper.id).to_vec();
                Capture::chat(paper, turns, targets)
            }
        };

        self.notebook.capture = Some(capture);
        self.graphics.get_mut().set_occluded(true);
    }

    pub(super) fn notebook_dialog_key(&mut self, key: KeyEvent) -> bool {
        let Some(capture) = &mut self.notebook.capture else {
            return false;
        };
        let command = capture.handle_key(key);
        self.apply_notebook_capture(command);
        true
    }

    pub(super) fn notebook_dialog_mouse(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        let Some(capture) = &mut self.notebook.capture else {
            return false;
        };
        let command = capture.handle_mouse(mouse, screen);
        self.apply_notebook_capture(command);
        true
    }

    fn apply_notebook_capture(&mut self, command: Option<Command>) {
        match command {
            Some(Command::Cancel) => self.notebook.capture = None,
            Some(Command::Append {
                target,
                transfer,
                markdown,
            }) => {
                self.notebook.append(target, transfer, markdown);
            }
            None => {}
        }
    }

    pub(super) fn notebook_key(&mut self, key: KeyEvent) {
        let outcome = self.notebook.keyboard(key);
        self.apply_notebook_navigation(outcome);
    }

    pub(super) fn notebook_mouse(&mut self, mouse: MouseEvent) {
        let outcome = self.notebook.mouse(mouse);
        self.apply_notebook_navigation(outcome);
    }

    fn apply_notebook_navigation(&mut self, outcome: Navigation) {
        match outcome {
            Navigation::PaperNotes(project) => self.open_project_paper_notes(project),
            Navigation::Close => self.close_notebook_destination(),
            Navigation::OpenSource(source) => self.open_notebook_source(source),
            Navigation::Stay | Navigation::CloseSources => {}
        }
    }

    pub(super) fn open_notebook_source(&mut self, source: SourceLink) {
        let Destination::ProjectNotebook(project) = self.destination else {
            return;
        };
        if self.notebook.save_before_opening_source(&source) {
            return;
        }

        let paper = self.paper_for_source(&source);
        if let Some(page) = source.page() {
            self.open_paper_source_from(PaperSource::new(paper, page), |workspace| {
                workspace.leave_notebook_for_source(project)
            });
        } else if self.prepare_paper_change() {
            let origin = self.leave_notebook_for_source(project);
            self.start_reader(paper.with_exact_pdf_url(), origin);
        }
    }

    pub(super) fn paper_for_source(&self, source: &SourceLink) -> Paper {
        let id = source.paper_id();
        self.notebook_paper(id)
            .cloned()
            .unwrap_or_else(|| source_snapshot(id))
    }

    pub(super) fn notebook_paper(&self, id: &PaperId) -> Option<&Paper> {
        if let Destination::ProjectNotebook(project) = self.destination
            && let Some(record) = self.project_ui.projects().get(project)
            && let Some(paper) = record
                .questions()
                .iter()
                .flat_map(|question| question.origin().into_iter().chain(question.evidence()))
                .map(PaperSource::paper)
                .find(|paper| &paper.id == id)
        {
            return Some(paper);
        }

        self.dashboard
            .saved()
            .entries()
            .iter()
            .map(|entry| &entry.paper)
            .find(|paper| &paper.id == id)
    }
}

fn source_snapshot(id: &PaperId) -> Paper {
    Paper {
        id: id.clone(),
        title: id.label(),
        authors: Vec::new(),
        summary: String::new(),
        categories: Vec::new(),
        pdf_url: id.fallback_url(),
        published_at: None,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    use crossterm::event::{KeyCode, KeyModifiers};
    use tempfile::TempDir;
    use time::OffsetDateTime;

    use crate::library::{Library, ReadingPosition};
    use crate::projects::ProjectCommand;
    use crate::workspace::research::ResearchStore;

    use super::*;

    #[test]
    fn paper_only_link_opens_the_exact_edition_when_saved_metadata_names_a_revision() {
        let profile = TempDir::new().unwrap();
        let library = profile.path().join("library");
        let cache = profile.path().join("pdf");
        let project = ResearchStore::new(library.clone())
            .apply_project(ProjectCommand::Create {
                name: "Edition fixture".into(),
                papers: Vec::new(),
            })
            .unwrap()
            .id;
        let source = SourceLink::parse_destination("didakt://arxiv/2610.90002/v1").unwrap();
        let mut paper = source_snapshot(source.paper_id());
        paper.pdf_url = "https://example.org/pdf/2610.90002v2".into();
        Library::new(library.clone())
            .save(paper, ReadingPosition::default())
            .unwrap();

        fs::create_dir(&cache).unwrap();
        fs::write(
            cache.join("2610.90002v1.pdf"),
            include_bytes!("../../tests/fixtures/physical-pages.pdf"),
        )
        .unwrap();
        let mut workspace = Workspace::with_profile(library, cache).unwrap();
        poll_until(&mut workspace, |workspace| {
            workspace.notebook_target(project).is_some()
                && workspace.notebook_paper(source.paper_id()).is_some()
        });
        workspace.show_project_notebook(project, false);
        poll_until(&mut workspace, |workspace| {
            workspace.notebook.ready_to_leave()
        });

        workspace.open_notebook_source(source);
        let paper = &workspace.reader.as_ref().unwrap().paper;
        assert_eq!(paper.pdf_url, "https://arxiv.org/pdf/2610.90002v1");
    }

    #[test]
    fn escape_can_leave_a_notebook_before_its_initial_load_completes() {
        let profile = TempDir::new().unwrap();
        let library = profile.path().join("library");
        let cache = profile.path().join("pdf");
        let project = ResearchStore::new(library.clone())
            .apply_project(ProjectCommand::Create {
                name: "Loading fixture".into(),
                papers: Vec::new(),
            })
            .unwrap()
            .id;
        let mut workspace = Workspace::with_profile(library, cache).unwrap();
        poll_until(&mut workspace, |workspace| {
            workspace.notebook_target(project).is_some()
        });

        workspace.show_project_notebook(project, false);
        workspace.notebook_key(KeyEvent::from(KeyCode::Esc));
        assert!(workspace.destination == Destination::ProjectPapers(project));
    }

    #[test]
    fn appending_a_question_to_an_active_draft_preserves_the_editor_undo_step() {
        let profile = TempDir::new().unwrap();
        let library = profile.path().join("library");
        let pdf = profile.path().join("pdf");
        let project = ResearchStore::new(library.clone())
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: Vec::new(),
            })
            .unwrap()
            .id;
        let path = super::super::notebook_store::path(&library, project);
        let mut workspace = Workspace::with_profile(library, pdf).unwrap();
        let mut question =
            ProjectQuestion::new("Was the budget matched?", None, OffsetDateTime::UNIX_EPOCH)
                .unwrap();
        question.edit_answer("Yes", OffsetDateTime::UNIX_EPOCH);

        poll_until(&mut workspace, |workspace| {
            workspace.notebook_target(project).is_some()
        });
        workspace.show_project_notebook(project, false);
        poll_until(&mut workspace, |workspace| {
            workspace.notebook_key(KeyEvent::from(KeyCode::Char('e')));
            workspace.notebook.is_editing()
        });
        assert!(workspace.handle_paste("Author draft".into()));
        workspace.capture_question_to_notebook(project, &question);

        for key in [KeyCode::Enter, KeyCode::Enter, KeyCode::Tab, KeyCode::Enter] {
            assert!(workspace.notebook_dialog_key(KeyEvent::from(key)));
        }
        poll_until(&mut workspace, |workspace| {
            workspace.notebook.capture.is_none()
        });
        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.starts_with("Author draft"));
        assert!(combined.contains(question.text()));

        workspace.notebook_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        workspace.notebook_key(KeyEvent::from(KeyCode::Esc));
        poll_until(&mut workspace, |_| {
            fs::read_to_string(&path).unwrap() == "Author draft"
        });
    }

    fn poll_until(workspace: &mut Workspace, mut ready: impl FnMut(&mut Workspace) -> bool) {
        const TIMEOUT: Duration = Duration::from_secs(5);
        let deadline = Instant::now() + TIMEOUT;
        while !ready(workspace) {
            assert!(
                Instant::now() < deadline,
                "Notebook did not reach the expected state"
            );
            workspace.poll();
            thread::sleep(Duration::from_millis(5));
        }
    }
}
