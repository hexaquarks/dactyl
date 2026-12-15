use std::{cmp::Reverse, fs, io, path::Path};

use time::OffsetDateTime;

use crate::{
    paper::Paper,
    paper_notes::PaperNotes,
    projects::{Project, ProjectId, Projects},
    workspace::{notebook_store, research::ResearchStore},
};

#[derive(Default)]
pub(in crate::workspace) struct Catalog {
    pub(super) notes: Vec<Entry>,
    pub(super) projects: Projects,
    pub(super) warning: Option<String>,
}

pub(super) struct Entry {
    pub title: String,
    pub source: Source,
    pub modified: OffsetDateTime,
    pub text: String,
    searchable: String,
}

#[derive(PartialEq)]
pub(super) enum Source {
    Paper(Box<Paper>),
    Notebook(ProjectId),
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum Kind {
    #[default]
    All,
    Paper,
    Notebook,
}

impl Kind {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Paper,
            Self::Paper => Self::Notebook,
            Self::Notebook => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All types",
            Self::Paper => "Paper notes",
            Self::Notebook => "Notebooks",
        }
    }
}

impl Entry {
    fn new(title: String, source: Source, modified: OffsetDateTime, text: String) -> Self {
        let searchable = format!("{title}\n{text}").to_lowercase();

        Self {
            title,
            source,
            modified,
            text,
            searchable,
        }
    }

    fn notebook(library: &Path, project: &Project) -> io::Result<Option<Self>> {
        let path = notebook_store::path(library, project.id());
        let Some(markdown) = notebook_store::load(&path)? else {
            return Ok(None);
        };

        // Transfer markers are bookkeeping, never part of search results or excerpts.
        let text = markdown
            .lines()
            .filter(|line| !notebook_store::is_transfer_marker(line))
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            return Ok(None);
        }

        let modified = fs::metadata(path)?.modified()?.into();
        Ok(Some(Self::new(
            project.name().to_owned(),
            Source::Notebook(project.id()),
            modified,
            text,
        )))
    }

    pub fn matches(&self, query: &str, kind: Kind, project: Option<&Project>) -> bool {
        if !self.searchable.contains(query) {
            return false;
        }

        match &self.source {
            Source::Paper(paper) => {
                kind != Kind::Notebook
                    && project.is_none_or(|project| project.papers().contains(&paper.id))
            }
            Source::Notebook(id) => {
                kind != Kind::Paper && project.is_none_or(|project| project.id() == *id)
            }
        }
    }
}

impl Catalog {
    // Imported notes may have no metadata sidecar. Only use the exact saved edition.
    pub(super) fn resolve_paper_titles(&mut self, saved: &crate::library::SavedPapers) {
        let papers: std::collections::HashMap<_, _> = saved
            .entries()
            .iter()
            .map(|entry| (&entry.paper.id, &entry.paper))
            .collect();

        for entry in &mut self.notes {
            if let Source::Paper(paper) = &mut entry.source
                && paper.title == paper.id.to_string()
                && let Some(saved) = papers.get(&paper.id)
            {
                paper.as_mut().clone_from(*saved);
                entry.title.clone_from(&paper.title);
                entry
                    .searchable
                    .push_str(&format!("\n{}", paper.title.to_lowercase()));
            }
        }
    }

    pub(in crate::workspace) fn load(
        library: &Path,
        papers: &PaperNotes,
        research: &ResearchStore,
    ) -> Self {
        let mut catalog = Catalog::default();
        let mut warnings = Vec::new();
        match papers.list_with_warnings() {
            Ok((notes, issues)) => {
                warnings.extend(issues);
                for note in notes {
                    catalog.notes.push(Entry::new(
                        note.paper.title.clone(),
                        Source::Paper(Box::new(note.paper)),
                        note.modified_at,
                        note.markdown,
                    ));
                }
            }
            Err(error) => warnings.push(format!("Could not load paper notes. {error}")),
        }

        match research.load_projects() {
            Ok(projects) => catalog.projects = projects,
            Err(error) => warnings.push(format!("Could not load projects. {error}")),
        }
        for project in catalog.projects.records() {
            match Entry::notebook(library, project) {
                Ok(Some(entry)) => catalog.notes.push(entry),
                Ok(None) => {}
                Err(error) => warnings.push(format!("Could not read {}. {error}", project.name())),
            }
        }

        catalog.warning = warnings.first().map(|first| {
            if warnings.len() > 1 {
                format!("{} warnings. {first}", warnings.len())
            } else {
                first.clone()
            }
        });
        catalog.notes.sort_by_key(|entry| Reverse(entry.modified));
        catalog
    }
}
