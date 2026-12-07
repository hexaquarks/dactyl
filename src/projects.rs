use std::{collections::HashSet, fmt};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::paper::PaperId;
use crate::project_questions::{ProjectQuestion, QuestionState};
use crate::workspace::questions::{QuestionMutation, QuestionTarget};
use std::io;
use time::OffsetDateTime;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ProjectId(Uuid);

impl fmt::Display for ProjectId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Project {
    id: ProjectId,
    name: String,
    archived: bool,
    papers: Vec<PaperId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    questions: Vec<ProjectQuestion>,
}

impl Project {
    pub fn id(&self) -> ProjectId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_archived(&self) -> bool {
        self.archived
    }

    pub fn questions(&self) -> &[ProjectQuestion] {
        &self.questions
    }

    pub(crate) fn open_question_count(&self) -> usize {
        self.questions()
            .iter()
            .filter(|question| question.state() == QuestionState::Open)
            .count()
    }

    pub fn papers(&self) -> &[PaperId] {
        &self.papers
    }

    fn extend_papers(&mut self, papers: impl IntoIterator<Item = PaperId>) -> usize {
        let initial_count = self.papers.len();
        for paper in papers {
            if !self.papers.contains(&paper) {
                self.papers.push(paper);
            }
        }

        self.papers.len() - initial_count
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Projects {
    records: Vec<Project>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectError {
    BlankName,
    DuplicateName,
    Missing,
    Archived,
    InvalidRecords,
}

impl fmt::Display for ProjectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::BlankName => "Enter a project name.",
            Self::DuplicateName => "Project name already exists.",
            Self::Missing => "Project is no longer available.",
            Self::Archived => "Project is archived.",
            Self::InvalidRecords => "Invalid project records.",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ProjectError {}

#[derive(Debug)]
pub enum ProjectCommand {
    Create { name: String, papers: Vec<PaperId> },
    Rename { id: ProjectId, name: String },
    Archive(ProjectId),
    Restore(ProjectId),
    Add { id: ProjectId, papers: Vec<PaperId> },
    Remove { id: ProjectId, paper: PaperId },
}

impl ProjectCommand {
    /// Check these editions under the research-state write lock before applying the command.
    pub fn saved_editions(&self) -> &[PaperId] {
        match self {
            Self::Create { papers, .. } | Self::Add { papers, .. } => papers,
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectMemberships {
    pub active: usize,
    pub archived: usize,
}

impl Projects {
    pub fn validate(&self) -> Result<(), ProjectError> {
        let mut ids = HashSet::new();
        let mut active_names = HashSet::new();

        for project in &self.records {
            if !ids.insert(project.id)
                || project.name.is_empty()
                || project.name.trim() != project.name
            {
                return Err(ProjectError::InvalidRecords);
            }
            if !project.archived && !active_names.insert(project.name.to_lowercase()) {
                return Err(ProjectError::InvalidRecords);
            }

            let unique_papers: HashSet<_> = project.papers.iter().collect();
            if unique_papers.len() != project.papers.len() {
                return Err(ProjectError::InvalidRecords);
            }
        }

        Ok(())
    }

    pub fn apply(&mut self, command: ProjectCommand) -> Result<ProjectId, ProjectError> {
        let id = match command {
            ProjectCommand::Create { name, papers } => {
                return self.create_with_papers(&name, papers);
            }
            ProjectCommand::Rename { id, name } => {
                self.rename(id, &name)?;
                id
            }
            ProjectCommand::Archive(id) => {
                self.archive(id)?;
                id
            }
            ProjectCommand::Restore(id) => {
                self.restore(id)?;
                id
            }
            ProjectCommand::Add { id, papers } => {
                self.add_papers(id, papers)?;
                id
            }
            ProjectCommand::Remove { id, paper } => {
                self.remove_paper(id, &paper)?;
                id
            }
        };
        Ok(id)
    }

    pub fn memberships(&self, paper: &PaperId) -> ProjectMemberships {
        let mut counts = ProjectMemberships::default();
        for project in &self.records {
            if project.papers.contains(paper) {
                if project.archived {
                    counts.archived += 1;
                } else {
                    counts.active += 1;
                }
            }
        }

        counts
    }

    /// Remove library membership in every project during coordinated Saved removal.
    pub fn remove_saved_edition(&mut self, paper: &PaperId) -> bool {
        let mut changed = false;
        for project in &mut self.records {
            let before = project.papers.len();
            project.papers.retain(|member| member != paper);
            changed |= before != project.papers.len();
        }

        changed
    }

    pub fn apply_question(
        &mut self,
        mutation: &QuestionMutation<ProjectId>,
    ) -> io::Result<(ProjectId, bool)> {
        let id = match mutation.target() {
            QuestionTarget::Existing(id) => id,
            QuestionTarget::New(name) => {
                let question_id = mutation.question_id();
                if let Some(project) = self.records.iter().find(|project| {
                    project
                        .questions
                        .iter()
                        .any(|question| question.id() == question_id)
                }) {
                    return Ok((project.id(), false));
                }
                self.create(&name).map_err(io::Error::other)?
            }
        };

        let index = self.active_index(id).map_err(io::Error::other)?;
        let changed = mutation
            .apply(
                &mut self.records[index].questions,
                OffsetDateTime::now_utc(),
            )
            .map_err(io::Error::other)?;

        Ok((id, changed))
    }

    pub fn records(&self) -> &[Project] {
        &self.records
    }

    pub fn get(&self, id: ProjectId) -> Option<&Project> {
        self.records.iter().find(|project| project.id == id)
    }

    pub fn create(&mut self, name: &str) -> Result<ProjectId, ProjectError> {
        self.create_with_papers(name, [])
    }

    fn create_with_papers(
        &mut self,
        name: &str,
        papers: impl IntoIterator<Item = PaperId>,
    ) -> Result<ProjectId, ProjectError> {
        let name = self.validated_name(name, None)?.to_owned();
        let id = ProjectId(Uuid::new_v4());
        let mut project = Project {
            id,
            name,
            archived: false,
            papers: Vec::new(),
            questions: Vec::new(),
        };
        project.extend_papers(papers);

        self.records.push(project);
        Ok(id)
    }

    pub fn rename(&mut self, id: ProjectId, name: &str) -> Result<(), ProjectError> {
        let index = self.active_index(id)?;
        let name = self.validated_name(name, Some(id))?;

        self.records[index].name = name.to_owned();
        Ok(())
    }

    pub fn archive(&mut self, id: ProjectId) -> Result<(), ProjectError> {
        let index = self.index(id)?;
        self.records[index].archived = true;

        Ok(())
    }

    pub fn restore(&mut self, id: ProjectId) -> Result<(), ProjectError> {
        let index = self.index(id)?;
        let project = &self.records[index];
        self.validated_name(&project.name, Some(id))?;

        self.records[index].archived = false;
        Ok(())
    }

    /// The caller confirms these editions are saved within the shared write transaction.
    pub fn add_papers(
        &mut self,
        id: ProjectId,
        papers: impl IntoIterator<Item = PaperId>,
    ) -> Result<usize, ProjectError> {
        let index = self.active_index(id)?;

        Ok(self.records[index].extend_papers(papers))
    }

    pub fn remove_paper(&mut self, id: ProjectId, paper: &PaperId) -> Result<bool, ProjectError> {
        let index = self.active_index(id)?;
        let project_papers = &mut self.records[index].papers;
        let initial_count = project_papers.len();

        project_papers.retain(|member| member != paper);
        Ok(project_papers.len() != initial_count)
    }

    fn index(&self, id: ProjectId) -> Result<usize, ProjectError> {
        self.records
            .iter()
            .position(|project| project.id == id)
            .ok_or(ProjectError::Missing)
    }

    fn active_index(&self, id: ProjectId) -> Result<usize, ProjectError> {
        let index = self.index(id)?;
        if self.records[index].archived {
            return Err(ProjectError::Archived);
        }

        Ok(index)
    }

    fn validated_name<'a>(
        &self,
        name: &'a str,
        current_project: Option<ProjectId>,
    ) -> Result<&'a str, ProjectError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ProjectError::BlankName);
        }

        let lowercase_name = name.to_lowercase();
        let name_is_taken = self.records.iter().any(|project| {
            !project.archived
                && Some(project.id) != current_project
                && project.name.to_lowercase() == lowercase_name
        });
        if name_is_taken {
            return Err(ProjectError::DuplicateName);
        }

        Ok(name)
    }
}
