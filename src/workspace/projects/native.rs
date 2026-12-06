use std::io::ErrorKind;

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
};

use crate::workspace::text::truncate;
use crate::{
    paper::Paper,
    projects::ProjectId,
    theme,
    workspace::{
        Focus, Workspace, library::browser::Browser, library_worker::ProjectReply,
        navigation::ReaderOrigin, sidebar::Destination, view::below_header,
    },
};

use super::{
    ProjectAction,
    view::{CONTROL_GAP, ManagerControls},
};

#[derive(Default)]
pub(in crate::workspace) struct ProjectPapers {
    project: Option<ProjectId>,
    browser: Browser,
    controls: ManagerControls,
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
        if let Some(key) = self.project_papers.controls.key(mouse) {
            self.handle_project_key(key);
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
        let heading = Rect {
            height: area.height.min(1),
            ..area
        };
        let body = below_header(area, if area.height >= 6 { 2 } else { 1 });
        match self.destination {
            Destination::ManageProjects => {
                let title = if self.project_ui.show_archived {
                    " Manage projects / Archived"
                } else {
                    " Manage projects"
                };
                frame.render_widget(Line::styled(title, title_style), heading);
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

                let suffix = " | Papers";
                let name_width = usize::from(heading.width).saturating_sub(suffix.len() + 1);
                let title = if name_width > 0 {
                    format!(" {}{suffix}", truncate(project.name(), name_width))
                } else {
                    " Papers".into()
                };
                frame.render_widget(Line::styled(title, title_style), heading);
                let open_label = self
                    .selected_project_paper()
                    .map(|paper| self.dashboard.open_label(&paper.id));
                self.project_papers
                    .draw_controls(frame, body, open_label.as_deref());

                let list = below_header(body, 1);
                if open_label.is_some() {
                    let mut thumbnails = self.dashboard.thumbnails.borrow_mut();
                    let previews = (!self.overlay_open()).then_some(&mut *thumbnails);
                    self.project_papers.browser.draw(
                        frame,
                        list,
                        &self.dashboard,
                        focused,
                        previews,
                        &self.pdf_loading,
                    );
                } else {
                    frame.render_widget(
                        Line::styled("No papers in this project", theme::muted()),
                        list,
                    );
                }
            }
            _ => {}
        }
    }
}

impl ProjectPapers {
    fn draw_controls(&self, frame: &mut Frame, body: Rect, open_label: Option<&str>) {
        let line = Rect {
            height: body.height.min(1),
            ..body
        };
        if let Some(open_label) = open_label {
            let labels_width = open_label.len() + "Add papers".len() + "Remove".len();
            let use_compact_labels =
                labels_width + 2 * usize::from(CONTROL_GAP) > usize::from(line.width);
            let (open_label, add_label) = if use_compact_labels {
                let verb = open_label.split_whitespace().next().unwrap_or(open_label);
                (verb, "Add")
            } else {
                (open_label, "Add papers")
            };

            self.controls.draw(
                frame,
                line,
                &[
                    ("Enter", open_label, KeyCode::Enter),
                    ("a", add_label, KeyCode::Char('a')),
                    ("Del", "Remove", KeyCode::Delete),
                ],
            );
        } else {
            self.controls.draw(
                frame,
                line,
                &[("a", "Browse saved papers", KeyCode::Char('a'))],
            );
        }
    }
}
