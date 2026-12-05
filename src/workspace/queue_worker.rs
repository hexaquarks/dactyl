use std::{collections::HashMap, io};

use time::OffsetDateTime;

use crate::{
    library::{Library, ReadingPosition, SavedPaper},
    paper::{Paper, PaperId},
    pdf::PdfCache,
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
    pub(super) saved: Option<SavedPaper>,
    pub(super) result: io::Result<QueueSnapshot>,
}

pub(super) struct QueueSnapshot {
    pub(super) queue: ReadingQueue,
    pub(super) outcome: QueueOutcome,
    pub(super) details: HashMap<PaperId, QueueDetails>,
}

pub(super) struct QueueDetails {
    pub(super) cached: bool,
    pub(super) latest_note: Option<String>,
}

impl QueueJob {
    pub(super) fn run(
        self,
        library: &Library,
        store: &ResearchStore,
        cache: &PdfCache,
    ) -> QueueReply {
        let saved = match &self {
            Self::SaveAndAdd {
                paper,
                initial_position,
                ..
            } => {
                let paper = (**paper).clone();
                let result = if let Some(position) = initial_position {
                    library
                        .ensure_saved_at(paper, *position)
                        .map(|outcome| outcome.record)
                } else {
                    library.ensure_saved(paper)
                };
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
            let details = paper_details(&queue, cache);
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
        let update = store.apply_queue_with(|| self.command())?;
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

fn paper_details(queue: &ReadingQueue, cache: &PdfCache) -> HashMap<PaperId, QueueDetails> {
    let ids = queue
        .reading()
        .iter()
        .map(|entry| &entry.id)
        .chain(queue.up_next().iter().map(|entry| &entry.id));
    ids.filter_map(|id| {
        let path = cache.cached_path(id).ok()?;
        let details = QueueDetails {
            cached: path.is_file(),
            latest_note: notes::latest_excerpt(&path),
        };
        Some((id.clone(), details))
    })
    .collect()
}
