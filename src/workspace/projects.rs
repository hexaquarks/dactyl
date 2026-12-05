mod dialog;
mod list;
mod native;

pub(super) use native::ProjectPapers;
mod view;

#[cfg(test)]
mod tests;

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::layout::Rect;

use crate::{
    library::{ReadingPosition, SavedPapers},
    paper::Paper,
    projects::{ProjectCommand, ProjectId, Projects},
};

use dialog::{Dialog, DialogAction};
use list::Cursor;

#[derive(Default)]
pub(super) struct ProjectUi {
    projects: Projects,
    active: Cursor<ProjectId>,
    archived: Cursor<ProjectId>,
    show_archived: bool,
    loaded: bool,
    load_error: Option<String>,
    pending: bool,
    error: Option<String>,
    feedback: Option<String>,
    dialog: Option<Dialog>,
    controls: view::ManagerControls,
    screen: Cell<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProjectOption {
    Rename(ProjectId),
    Archive(ProjectId),
    Restore(ProjectId),
}

pub(super) struct ProjectWrite {
    pub(super) command: ProjectCommand,
    pub(super) ensure_saved: Option<Box<ProjectSourceSave>>,
}

pub(super) struct ProjectSourceSave {
    pub(super) paper: Paper,
    pub(super) position: ReadingPosition,
}

pub(super) enum ProjectAction {
    Open(ProjectId),
    Options,
    Refresh,
    Submit(ProjectWrite),
}

impl ProjectUi {
    pub(super) fn projects(&self) -> &Projects {
        &self.projects
    }

    pub(super) fn replace(&mut self, projects: Projects) {
        let rows = self.manager_rows();
        if self.manager_cursor().selected(&rows).is_some() {
            self.manager_cursor_mut().remember(&rows);
        }
        self.projects = projects;
        self.loaded = true;
        self.load_error = None;
    }

    pub(super) fn can_add_to_project(&self) -> bool {
        self.loaded && !self.pending
    }

    pub(super) fn reconcile_saved(&mut self, saved: &SavedPapers) {
        if let Some(Dialog::Add(picker)) = self.dialog.as_mut() {
            picker.retain_saved(saved);
        }
    }

    pub(super) fn load_failed(&mut self, error: String) {
        self.load_error = Some(error);
    }

    pub(super) fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn clear_feedback(&mut self) {
        self.feedback = None;
    }

    pub(super) fn feedback(&self) -> Option<&str> {
        self.feedback.as_deref()
    }

    pub(super) fn show_add(&mut self, id: ProjectId) {
        self.show_dialog(Dialog::add_papers(id));
    }

    pub(super) fn show_destinations(
        &mut self,
        paper: Paper,
        saved: bool,
        position: ReadingPosition,
    ) {
        self.show_dialog(Dialog::destinations(paper, saved, position, &self.projects));
    }

    pub(super) fn show_remove(&mut self, id: ProjectId, paper: &Paper) {
        if let Some(project) = self.projects.get(id) {
            self.show_dialog(Dialog::remove_paper(id, project.name(), paper));
        }
    }

    pub(super) fn options(&self) -> Vec<ProjectOption> {
        if self.pending {
            return Vec::new();
        }

        let rows = self.manager_rows();
        let Some(&id) = self.manager_cursor().selected(&rows) else {
            return Vec::new();
        };

        if self.show_archived {
            return vec![ProjectOption::Restore(id)];
        }

        vec![ProjectOption::Rename(id), ProjectOption::Archive(id)]
    }

    pub(super) fn choose_option(&mut self, option: ProjectOption) -> Option<ProjectAction> {
        if self.pending {
            return None;
        }

        match option {
            ProjectOption::Rename(id) => {
                let project = self.projects.get(id)?;
                self.show_dialog(Dialog::rename(id, project.name()));
                None
            }
            ProjectOption::Archive(id) => {
                let project = self.projects.get(id)?;
                self.show_dialog(Dialog::archive(id, project.name()));
                None
            }
            ProjectOption::Restore(id) => Some(self.submit(ProjectWrite {
                command: ProjectCommand::Restore(id),
                ensure_saved: None,
            })),
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent, saved: &SavedPapers) -> Option<ProjectAction> {
        if self.pending {
            return None;
        }
        if let Some(dialog) = &mut self.dialog {
            let action = dialog.key(key, saved, &self.projects);
            return self.dialog_action(action);
        }

        match key.code {
            KeyCode::Char('n') if self.loaded => self.show_dialog(Dialog::create()),
            KeyCode::Char('f') => self.show_archived = !self.show_archived,
            KeyCode::Char('r') if self.load_error.is_some() => return Some(ProjectAction::Refresh),
            KeyCode::Enter if !self.show_archived => {
                let rows = self.manager_rows();
                let id = *self.manager_cursor().selected(&rows)?;
                return Some(ProjectAction::Open(id));
            }
            KeyCode::Char('a') if !self.options().is_empty() => {
                return Some(ProjectAction::Options);
            }
            other => {
                let rows = self.manager_rows();
                self.manager_cursor_mut().select_key(other, &rows);
            }
        }

        None
    }

    pub(super) fn mouse(
        &mut self,
        mouse: MouseEvent,
        saved: &SavedPapers,
    ) -> Option<ProjectAction> {
        if self.pending {
            return None;
        }
        if let Some(dialog) = &mut self.dialog {
            let action = dialog.mouse(
                mouse,
                saved,
                &self.projects,
                self.screen.get(),
                self.error.is_some(),
            );
            return self.dialog_action(action);
        }
        if let Some(key) = self.controls.key(mouse) {
            return self.key(key, saved);
        }

        let rows = self.manager_rows();
        self.manager_cursor_mut().mouse(mouse, &rows);
        None
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if !self.pending
            && let Some(dialog) = &mut self.dialog
            && dialog.paste(text)
        {
            self.error = None;
            return true;
        }

        false
    }

    pub(super) fn completed(&mut self, projects: Projects, feedback: String) {
        self.replace(projects);
        let rows = self.manager_rows();
        self.manager_cursor_mut().remember(&rows);
        self.pending = false;
        self.dialog = None;
        self.error = None;
        self.feedback = Some(feedback);
    }

    pub(super) fn failed(&mut self, error: String) {
        self.pending = false;
        self.error = Some(error);
    }

    pub(super) fn add_failed_after_save(&mut self, error: String) {
        if let Some(dialog) = &mut self.dialog {
            dialog.mark_source_saved();
        }
        self.failed(format!("Paper saved. Project add failed. {error}"));
    }

    fn submit(&mut self, write: ProjectWrite) -> ProjectAction {
        self.pending = true;
        self.error = None;
        self.clear_feedback();
        ProjectAction::Submit(write)
    }

    fn show_dialog(&mut self, dialog: Dialog) {
        if self.pending {
            return;
        }

        self.dialog = Some(dialog);
        self.error = None;
    }

    fn dialog_action(&mut self, action: DialogAction) -> Option<ProjectAction> {
        match action {
            DialogAction::Stay => {}
            DialogAction::Close => {
                self.dialog = self.dialog.take().and_then(Dialog::back);
                self.error = None;
            }
            DialogAction::NameProject => {
                if let Some(Dialog::Destinations(picker)) = self.dialog.take() {
                    self.show_dialog(Dialog::create_for_paper(picker));
                }
            }
            DialogAction::Submit(write) => {
                if let ProjectCommand::Create { name, .. } = &write.command
                    && let Err(error) = self.projects.validate_creation_name(name)
                {
                    self.error = Some(error.to_string());
                    return None;
                }

                return Some(self.submit(write));
            }
        }
        None
    }

    fn manager_rows(&self) -> Vec<(ProjectId, String)> {
        let mut rows: Vec<_> = self
            .projects
            .records()
            .iter()
            .filter(|record| record.is_archived() == self.show_archived)
            .collect();
        rows.sort_by(|left, right| left.name().cmp(right.name()));

        rows.into_iter()
            .map(|record| (record.id(), record.name().to_owned()))
            .collect()
    }

    fn manager_cursor(&self) -> &Cursor<ProjectId> {
        if self.show_archived {
            &self.archived
        } else {
            &self.active
        }
    }

    fn manager_cursor_mut(&mut self) -> &mut Cursor<ProjectId> {
        if self.show_archived {
            &mut self.archived
        } else {
            &mut self.active
        }
    }
}
