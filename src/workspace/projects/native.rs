use std::io::ErrorKind;

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
};

use crate::{
    paper::Paper,
    projects::ProjectId,
    theme,
    workspace::{
        Focus, Workspace,
        library::{browser::Browser, paper_list_areas},
        library_worker::ProjectReply,
        navigation::ReaderOrigin,
        sidebar::{Destination, project_heading},
        view::below_header,
    },
};

use super::ProjectAction;

#[derive(Default)]
pub(in crate::workspace) struct ProjectPapers {
    project: Option<ProjectId>,
    browser: Browser,
}

impl Workspace {
    pub(in crate::workspace) fn project_screen(&self) -> bool {
        self.reader.is_none()
            && self.browse.is_none()
            && matches!(
                self.destination,
                Destination::ManageProjects | Destination::ProjectPapers(_)
            )
    }

    pub(in crate::workspace) fn show_project_destination(&mut self, destination: Destination) {
        if !self.prepare_paper_change() {
            return;
        }

        self.dashboard.queue.depart();
        self.project_ui.clear_feedback();
        self.browse = None;
        self.reader_origin = None;
        self.discovery.clear_findings();
        self.reset_reader();
        self.destination = destination;
        self.focus_pane(Focus::Content);
        self.dashboard.refresh();
        self.refresh_projects();
        self.reindex_project_papers();
    }

    pub(in crate::workspace) fn refresh_projects(&mut self) {
        if !self.dashboard.request_projects() {
            self.project_ui
                .load_failed("Project worker is unavailable.".into());
        }
    }

    pub(in crate::workspace) fn poll_projects(&mut self) {
        for reply in self.dashboard.take_project_replies() {
            match reply {
                ProjectReply::QuestionWritten(Ok(update)) => {
                    self.project_ui.replace(update.projects);
                    self.question_write_succeeded();
                }
                ProjectReply::QuestionConflict { question, projects } => {
                    self.project_ui.replace(projects);
                    let latest = self
                        .project_ui
                        .projects()
                        .records()
                        .iter()
                        .flat_map(|project| project.questions())
                        .find(|current| current.id() == question);
                    if let Some(latest) = latest {
                        self.questions.write_conflicted(latest);
                    } else {
                        self.questions.write_failed("This question is unavailable.");
                    }
                }
                ProjectReply::QuestionWritten(Err(error)) => {
                    self.questions.write_failed(error.to_string());
                    if error.kind() != ErrorKind::WouldBlock {
                        self.refresh_projects();
                    }
                }
                ProjectReply::Loaded(Ok(projects)) => self.project_ui.replace(projects),
                ProjectReply::Loaded(Err(error)) => self.project_ui.load_failed(error.to_string()),
                ProjectReply::Written(Ok((projects, feedback))) => {
                    self.project_ui.completed(projects, feedback);
                }
                ProjectReply::Written(Err(failure)) => {
                    let busy = failure.error.kind() == ErrorKind::WouldBlock;
                    let error = failure.error.to_string();
                    if failure.saved_source {
                        self.project_ui.add_failed_after_save(error);
                    } else {
                        self.project_ui.failed(error);
                    }
                    if !busy {
                        self.dashboard.refresh();
                        self.refresh_projects();
                    }
                }
            }
        }

        self.sidebar.update_projects(self.project_ui.projects());
        self.project_ui.reconcile_saved(self.dashboard.saved());
        self.reindex_project_papers();
    }

    pub(in crate::workspace) fn reindex_project_papers(&mut self) {
        let Destination::ProjectPapers(id) = self.destination else {
            return;
        };
        if self.project_papers.project != Some(id) {
            self.project_papers = ProjectPapers {
                project: Some(id),
                ..ProjectPapers::default()
            };
        }

        let members = self
            .project_ui
            .projects()
            .get(id)
            .filter(|project| !project.is_archived())
            .map(|project| project.papers())
            .unwrap_or_default();
        self.project_papers
            .browser
            .refresh_project(self.dashboard.saved(), members);
    }

    pub(in crate::workspace) fn selected_project_paper(&self) -> Option<&Paper> {
        self.project_papers.browser.selected(self.dashboard.saved())
    }

    pub(in crate::workspace) fn apply_project_action(&mut self, action: Option<ProjectAction>) {
        match action {
            Some(ProjectAction::Open(id)) => {
                self.show_project_destination(Destination::ProjectPapers(id))
            }
            Some(ProjectAction::Options) => self.open_actions(),
            Some(ProjectAction::Refresh) => self.refresh_projects(),
            Some(ProjectAction::Submit(write)) => {
                if !self.dashboard.write_project(write) {
                    self.project_ui
                        .failed("Project worker is unavailable.".into());
                }
            }
            None => {}
        }
    }

    pub(in crate::workspace) fn handle_project_key(&mut self, key: KeyEvent) -> bool {
        if self.project_ui.has_dialog()
            || self.project_screen() && self.destination == Destination::ManageProjects
        {
            let action = self.project_ui.key(key, self.dashboard.saved());
            self.apply_project_action(action);
            return true;
        }
        if !self.project_screen() {
            return false;
        }

        let Destination::ProjectPapers(id) = self.destination else {
            return false;
        };
        match key.code {
            KeyCode::Char('a') => self.project_ui.show_add(id),
            KeyCode::Delete => {
                if let Some(paper) = self.selected_project_paper().cloned() {
                    self.project_ui.show_remove(id, &paper);
                }
            }
            KeyCode::Enter => {
                if let Some(paper) = self.selected_project_paper().cloned() {
                    self.start_reader(paper, ReaderOrigin::ProjectPapers(id));
                } else {
                    self.project_ui.show_add(id);
                }
            }
            KeyCode::Esc => self.show_project_destination(Destination::ManageProjects),
            other => self.project_papers.browser.handle_key(other),
        }
        true
    }

    pub(in crate::workspace) fn handle_project_mouse(
        &mut self,
        mouse: MouseEvent,
        area: Rect,
    ) -> bool {
        if self.project_ui.has_dialog() {
            let action = self.project_ui.mouse(mouse, self.dashboard.saved());
            self.apply_project_action(action);
            return true;
        }
        let point = Position::new(mouse.column, mouse.row);
        if !self.project_screen()
            || !area.contains(point)
                && !matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            return false;
        }

        if !crate::scrollbar::is_wheel(mouse) {
            self.focus_pane(Focus::Content);
        }
        if self.destination == Destination::ManageProjects {
            let action = self.project_ui.mouse(mouse, self.dashboard.saved());
            self.apply_project_action(action);
            return true;
        }

        if self.project_papers.browser.scroll_mouse(mouse) {
            return true;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.project_papers.browser.select_at(point),
            _ => return false,
        }
        true
    }

    pub(in crate::workspace) fn draw_project_screen(&self, frame: &mut Frame, area: Rect) {
        let focused = self.focus.get() == Focus::Content;
        let title_style = theme::pane_title(focused).bold();
        let (content, heading) = if self.destination == Destination::ManageProjects {
            let inset = area.inner(theme::pane_inset(area));
            (inset, inset)
        } else {
            paper_list_areas(area)
        };
        let body = below_header(content, if content.height >= 6 { 2 } else { 1 });
        let heading = Rect {
            height: heading.height.min(1),
            ..heading
        };
        match self.destination {
            Destination::ManageProjects => {
                let title = if self.project_ui.show_archived {
                    "Manage projects / Archived"
                } else {
                    "Manage projects"
                };
                let heading = Rect::new(
                    heading.x.saturating_add(1),
                    heading.y,
                    heading.width.saturating_sub(1),
                    heading.height,
                );
                let title = Line::styled(title, title_style);
                frame.render_widget(self.destination.heading(title, heading.width), heading);
                self.project_ui.draw_manager(frame, body, focused);
            }
            Destination::ProjectPapers(id) => {
                let active = self
                    .project_ui
                    .projects()
                    .get(id)
                    .filter(|project| !project.is_archived());
                let Some(project) = active else {
                    frame.render_widget(
                        Line::styled("Project is unavailable", theme::muted()),
                        heading,
                    );
                    return;
                };

                let title =
                    project_heading(project.name(), " | ", "Papers", heading.width, title_style);
                frame.render_widget(title, heading);
                if self.selected_project_paper().is_some() {
                    let mut thumbnails = self.dashboard.thumbnails.borrow_mut();
                    let previews = (!self.overlay_open()).then_some(&mut *thumbnails);
                    self.project_papers.browser.draw(
                        frame,
                        body,
                        &self.dashboard,
                        focused,
                        previews,
                        &self.pdf_loading,
                    );
                } else {
                    frame.render_widget(
                        Line::styled("No papers in this project", theme::muted()),
                        Rect {
                            x: heading.x,
                            width: heading.width,
                            ..body
                        },
                    );
                }
            }
            _ => {}
        }
    }
}
