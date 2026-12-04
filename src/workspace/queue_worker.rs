use std::{collections::HashMap, io};

use time::OffsetDateTime;

use crate::{paper::PaperId, pdf::PdfCache};

use super::{
    notes,
    research::{MoveDirection, QueueCommand, QueueOutcome, QueueUndo, ReadingQueue, ResearchStore},
};

#[derive(Clone)]
pub(super) enum QueueJob {
    Refresh,
    Opened(PaperId, OffsetDateTime),
    Finish(PaperId),
    Remove(PaperId),
    Move(PaperId, MoveDirection),
    Undo(QueueUndo),
}

pub(super) struct QueueReply {
    pub(super) job: QueueJob,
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
    pub(super) fn run(self, store: &ResearchStore, cache: &PdfCache) -> QueueReply {
        let result = self.apply(store).map(|(queue, outcome)| {
            let details = paper_details(&queue, cache);
            QueueSnapshot {
                queue,
                outcome,
                details,
            }
        });
        QueueReply { job: self, result }
    }

    fn apply(&self, store: &ResearchStore) -> io::Result<(ReadingQueue, QueueOutcome)> {
        if matches!(self, Self::Refresh) {
            return store
                .load_queue()
                .map(|queue| (queue, QueueOutcome::Unchanged));
        }

        // Timestamp Undo after acquiring the library lock.
        let update = store.apply_queue_with(|| self.command())?;
        Ok((update.queue, update.outcome))
    }

    fn command(&self) -> QueueCommand {
        match self {
            Self::Refresh => unreachable!("Refresh reads the queue without a command"),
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
