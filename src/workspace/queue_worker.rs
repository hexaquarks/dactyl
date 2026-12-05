use std::{collections::HashMap, io, path::Path};

use time::OffsetDateTime;

use crate::{
    library::{Library, ReadingPosition, SaveOutcome},
    page_graphics::PdfRevision,
    paper::{Paper, PaperId},
    pdf::{PdfCache, validate_cached_pdf},
};

use super::{
    notes,
    research::{MoveDirection, QueueCommand, QueueOutcome, QueueUndo, ReadingQueue, ResearchStore},
};

#[derive(Clone)]
pub(super) enum QueueJob {
    Refresh,
    SaveAndAdd {
        paper: Box<Paper>,
        opened_at: Option<OffsetDateTime>,
        initial_position: Option<ReadingPosition>,
    },
    Opened(PaperId, OffsetDateTime),
    Finish(PaperId),
    Remove(PaperId),
    Move(PaperId, MoveDirection),
    Undo(QueueUndo),
}

pub(super) struct QueueReply {
    pub(super) job: QueueJob,
    pub(super) saved: Option<SaveOutcome>,
    pub(super) result: io::Result<QueueSnapshot>,
}

pub(super) struct QueueSnapshot {
    pub(super) queue: ReadingQueue,
    pub(super) outcome: QueueOutcome,
    pub(super) details: HashMap<PaperId, QueueDetails>,
}

pub(super) struct QueueDetails {
    pub(super) pdf_status: QueuePdfStatus,
    pub(super) latest_note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueuePdfStatus {
    Ready,
    Missing,
    Unavailable,
}

#[derive(Default)]
pub(super) struct QueuePdfChecks {
    by_edition: HashMap<PaperId, (PdfRevision, QueuePdfStatus)>,
}

impl QueuePdfChecks {
    fn status(&mut self, id: &PaperId, path: &Path) -> QueuePdfStatus {
        let revision = match PdfRevision::read(path) {
            Ok(revision) => revision,
            Err(error) => {
                self.by_edition.remove(id);
                return if error.kind() == io::ErrorKind::NotFound {
                    QueuePdfStatus::Missing
                } else {
                    QueuePdfStatus::Unavailable
                };
            }
        };
        if let Some(&(checked, status)) = self.by_edition.get(id)
            && checked == revision
        {
            return status;
        }

        let status = if validate_cached_pdf(path).is_ok() {
            QueuePdfStatus::Ready
        } else {
            QueuePdfStatus::Unavailable
        };
        // An atomic replacement can race with Poppler. Only report the revision it checked.
        if PdfRevision::read(path).ok() != Some(revision) {
            self.by_edition.remove(id);
            return QueuePdfStatus::Unavailable;
        }

        self.by_edition.insert(id.clone(), (revision, status));
        status
    }
}

impl QueueJob {
    pub(super) fn run(
        self,
        library: &Library,
        store: &ResearchStore,
        cache: &PdfCache,
        checks: &mut QueuePdfChecks,
    ) -> QueueReply {
        let saved = match &self {
            Self::SaveAndAdd {
                paper,
                initial_position,
                ..
            } => {
                let paper = (**paper).clone();
                let position = initial_position.unwrap_or_default();
                let result = library.ensure_saved_at(paper, position);
                match result {
                    Ok(record) => Some(record),
                    Err(error) => {
                        return QueueReply {
                            job: self,
                            saved: None,
                            result: Err(error),
                        };
                    }
                }
            }
            _ => None,
        };
        let result = self.apply(store).map(|(queue, outcome)| {
            let details = paper_details(&queue, cache, checks);
            QueueSnapshot {
                queue,
                outcome,
                details,
            }
        });
        // A competing unlink can win after ensure_saved releases the library lock.
        let saved = if result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            None
        } else {
            saved
        };
        QueueReply {
            job: self,
            saved,
            result,
        }
    }

    pub(super) fn add_target(&self) -> Option<&PaperId> {
        match self {
            Self::SaveAndAdd { paper, .. } => Some(&paper.id),
            _ => None,
        }
    }

    fn apply(&self, store: &ResearchStore) -> io::Result<(ReadingQueue, QueueOutcome)> {
        if matches!(self, Self::Refresh) {
            return store
                .load_queue()
                .map(|queue| (queue, QueueOutcome::Unchanged));
        }

        // Assign Add and Undo activation time after acquiring the library lock.
        let update = if matches!(self, Self::Opened(..)) {
            store.apply_queue(self.command())?
        } else {
            store.apply_queue_with(|| self.command())?
        };
        Ok((update.queue, update.outcome))
    }

    fn command(&self) -> QueueCommand {
        match self {
            Self::Refresh => unreachable!("Refresh reads the queue without a command"),
            Self::SaveAndAdd {
                paper, opened_at, ..
            } => QueueCommand::Add {
                id: paper.id.clone(),
                queued_at: OffsetDateTime::now_utc(),
                opened_at: *opened_at,
            },
            Self::Opened(id, at) => QueueCommand::Opened {
                id: id.clone(),
                at: *at,
            },
            Self::Finish(id) => QueueCommand::Finish(id.clone()),
            Self::Remove(id) => QueueCommand::Remove(id.clone()),
            Self::Move(id, direction) => QueueCommand::Move {
                id: id.clone(),
                direction: *direction,
            },
            Self::Undo(token) => QueueCommand::Undo {
                token: token.clone(),
                at: OffsetDateTime::now_utc(),
            },
        }
    }
}

fn paper_details(
    queue: &ReadingQueue,
    cache: &PdfCache,
    checks: &mut QueuePdfChecks,
) -> HashMap<PaperId, QueueDetails> {
    let ids = queue
        .reading()
        .iter()
        .map(|entry| &entry.id)
        .chain(queue.up_next().iter().map(|entry| &entry.id));
    let details = ids
        .filter_map(|id| {
            let path = cache.cached_path(id).ok()?;
            let details = QueueDetails {
                pdf_status: checks.status(id, &path),
                latest_note: notes::latest_excerpt(&path),
            };
            Some((id.clone(), details))
        })
        .collect::<HashMap<_, _>>();
    checks.by_edition.retain(|id, _| details.contains_key(id));

    details
}

#[cfg(test)]
mod tests {
    use std::{fs, num::NonZeroU32};

    use super::*;

    #[test]
    fn queue_refresh_reports_a_corrupt_pdf_and_detects_a_replacement() {
        let profile = tempfile::tempdir().unwrap();
        let library_directory = profile.path().join("library");
        let library = Library::new(library_directory.clone());
        let store = ResearchStore::new(library_directory);
        let cache = PdfCache::new(profile.path().join("pdfs"));
        let mut checks = QueuePdfChecks::default();
        let paper = Paper {
            id: PaperId::new("2601.12345", NonZeroU32::MIN),
            title: "Queue cache fixture".into(),
            authors: Vec::new(),
            summary: String::new(),
            categories: Vec::new(),
            pdf_url: String::new(),
            published_at: None,
        };
        let path = cache.cached_path(&paper.id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        let queued = QueueJob::SaveAndAdd {
            paper: Box::new(paper.clone()),
            opened_at: None,
            initial_position: None,
        }
        .run(&library, &store, &cache, &mut checks)
        .result
        .unwrap();
        assert_eq!(
            queued.details[&paper.id].pdf_status,
            QueuePdfStatus::Missing
        );
        assert_eq!(queued.queue.up_next()[0].id, paper.id);

        fs::write(&path, b"%PDF-1.7\nAn incomplete PDF").unwrap();
        let damaged = QueueJob::Refresh
            .run(&library, &store, &cache, &mut checks)
            .result
            .unwrap();
        assert_eq!(
            damaged.details[&paper.id].pdf_status,
            QueuePdfStatus::Unavailable
        );

        let replacement = path.with_extension("staged");
        fs::write(
            &replacement,
            include_bytes!("../../tests/fixtures/physical-pages.pdf"),
        )
        .unwrap();
        fs::rename(replacement, &path).unwrap();
        let repaired = QueueJob::Refresh
            .run(&library, &store, &cache, &mut checks)
            .result
            .unwrap();
        assert_eq!(
            repaired.details[&paper.id].pdf_status,
            QueuePdfStatus::Ready
        );
        assert_eq!(repaired.queue.up_next()[0].id, paper.id);
    }
}
