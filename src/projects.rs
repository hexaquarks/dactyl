use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::paper::PaperId;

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

    pub fn papers(&self) -> &[PaperId] {
        &self.papers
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
}

impl Projects {
    pub fn records(&self) -> &[Project] {
        &self.records
    }

    pub fn get(&self, id: ProjectId) -> Option<&Project> {
        self.records.iter().find(|project| project.id == id)
    }

    pub fn create(&mut self, name: &str) -> Result<ProjectId, ProjectError> {
        let name = self.validated_name(name, None)?.to_owned();
        let id = ProjectId(Uuid::new_v4());

        self.records.push(Project {
            id,
            name,
            archived: false,
            papers: Vec::new(),
        });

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
        let project_papers = &mut self.records[index].papers;
        let initial_count = project_papers.len();

        for paper in papers {
            if !project_papers.contains(&paper) {
                project_papers.push(paper);
            }
        }

        Ok(project_papers.len() - initial_count)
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
