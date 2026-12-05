use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::paper::PaperId;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ReadingQueue {
    revision: Uuid,
    up_next: Vec<QueuedPaper>,
    reading: Vec<StartedPaper>,
    finished: Vec<PaperId>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QueuedPaper {
    pub id: PaperId,
    active_since: OffsetDateTime,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StartedPaper {
    pub id: PaperId,
    pub last_opened: OffsetDateTime,
    active_since: OffsetDateTime,
}

pub enum QueueCommand {
    Add {
        id: PaperId,
        queued_at: OffsetDateTime,
        opened_at: Option<OffsetDateTime>,
    },
    Opened {
        id: PaperId,
        at: OffsetDateTime,
    },
    Move {
        id: PaperId,
        direction: MoveDirection,
    },
    Finish(PaperId),
    Remove(PaperId),
    Undo {
        token: QueueUndo,
        at: OffsetDateTime,
    },
}

#[derive(Clone, Copy)]
pub enum MoveDirection {
    Earlier,
    Later,
}

#[derive(Debug)]
pub enum QueueOutcome {
    Unchanged,
    Changed,
    UndoAvailable(QueueUndo),
    Conflict,
}

#[derive(Clone, Debug)]
pub struct QueueUndo {
    id: PaperId,
    previous: ReadingQueue,
    expected_revision: Uuid,
}

impl ReadingQueue {
    pub fn up_next(&self) -> &[QueuedPaper] {
        &self.up_next
    }

    pub fn reading(&self) -> &[StartedPaper] {
        &self.reading
    }

    pub fn is_finished(&self, id: &PaperId) -> bool {
        self.finished.contains(id)
    }

    pub(super) fn apply(&mut self, command: QueueCommand) -> QueueOutcome {
        let changed = match command {
            QueueCommand::Add {
                id,
                queued_at,
                opened_at,
            } => self.add(id, queued_at, opened_at),
            QueueCommand::Opened { id, at } => self.record_open(id, at),
            QueueCommand::Move { id, direction } => self.move_up_next(&id, direction),
            QueueCommand::Finish(id) => return self.remove_active(id, true),
            QueueCommand::Remove(id) => return self.remove_active(id, false),
            QueueCommand::Undo { token, at } => return self.undo(token, at),
        };

        if changed {
            self.advance_revision();
            QueueOutcome::Changed
        } else {
            QueueOutcome::Unchanged
        }
    }

    pub(super) fn unlink(&mut self, id: &PaperId, library_record_removed: bool) -> bool {
        let removed_active = self.discard_active(id);
        let removed_finished = self.clear_finished(id);
        let changed = library_record_removed || removed_active || removed_finished;

        if changed {
            // Undo may still hold an edition whose queue entry was already removed.
            self.advance_revision();
        }

        changed
    }

    fn add(
        &mut self,
        id: PaperId,
        queued_at: OffsetDateTime,
        opened_at: Option<OffsetDateTime>,
    ) -> bool {
        if self.contains_active(&id) {
            return false;
        }

        self.clear_finished(&id);

        let queued = QueuedPaper {
            id,
            active_since: queued_at,
        };
        if let Some(last_opened) = opened_at {
            self.start_reading(queued, last_opened);
        } else {
            self.up_next.push(queued);
        }

        true
    }

    fn record_open(&mut self, id: PaperId, at: OffsetDateTime) -> bool {
        if let Some(index) = self.up_next.iter().position(|entry| entry.id == id) {
            if at < self.up_next[index].active_since {
                return false;
            }

            let queued = self.up_next.remove(index);
            self.start_reading(queued, at);
            return true;
        }

        let Some(current) = self.reading.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };

        // A delayed event may belong to an earlier queue entry or reader session.
        if at < current.active_since || at <= current.last_opened {
            return false;
        }

        current.last_opened = at;
        self.sort_reading();
        true
    }

    fn start_reading(&mut self, queued: QueuedPaper, last_opened: OffsetDateTime) {
        self.reading.push(StartedPaper {
            id: queued.id,
            last_opened,
            active_since: queued.active_since,
        });
        self.sort_reading();
    }

    fn sort_reading(&mut self) {
        self.reading.sort_by(|first, second| {
            second
                .last_opened
                .cmp(&first.last_opened)
                .then_with(|| first.id.arxiv_id().cmp(second.id.arxiv_id()))
                .then_with(|| first.id.version().cmp(&second.id.version()))
        });
    }

    fn move_up_next(&mut self, id: &PaperId, direction: MoveDirection) -> bool {
        let Some(index) = self.up_next.iter().position(|entry| entry.id == *id) else {
            return false;
        };

        let neighbor = match direction {
            MoveDirection::Earlier => index.checked_sub(1),
            MoveDirection::Later => (index + 1 < self.up_next.len()).then_some(index + 1),
        };
        let Some(neighbor) = neighbor else {
            return false;
        };

        self.up_next.swap(index, neighbor);
        true
    }

    fn remove_active(&mut self, id: PaperId, finished: bool) -> QueueOutcome {
        if !self.contains_active(&id) {
            return QueueOutcome::Unchanged;
        }

        let previous = self.clone();
        self.discard_active(&id);
        if finished {
            self.finished.push(id.clone());
        }

        self.advance_revision();
        QueueOutcome::UndoAvailable(QueueUndo {
            id,
            previous,
            expected_revision: self.revision,
        })
    }

    fn undo(&mut self, token: QueueUndo, at: OffsetDateTime) -> QueueOutcome {
        if self.revision != token.expected_revision {
            return QueueOutcome::Conflict;
        }

        *self = token.previous;

        // Restore the old bucket and order. Ignore delayed opens from the gap
        // when this edition was outside the queue.
        if let Some(entry) = self.up_next.iter_mut().find(|entry| entry.id == token.id) {
            entry.active_since = entry.active_since.max(at);
        }
        if let Some(entry) = self.reading.iter_mut().find(|entry| entry.id == token.id) {
            entry.active_since = entry.active_since.max(at);
        }

        self.advance_revision();
        QueueOutcome::Changed
    }

    fn contains_active(&self, id: &PaperId) -> bool {
        self.up_next.iter().any(|entry| entry.id == *id)
            || self.reading.iter().any(|entry| entry.id == *id)
    }

    fn discard_active(&mut self, id: &PaperId) -> bool {
        let previous_count = self.up_next.len() + self.reading.len();
        self.up_next.retain(|entry| entry.id != *id);
        self.reading.retain(|entry| entry.id != *id);

        previous_count != self.up_next.len() + self.reading.len()
    }

    fn clear_finished(&mut self, id: &PaperId) -> bool {
        let previous_count = self.finished.len();
        self.finished.retain(|entry| entry != id);

        previous_count != self.finished.len()
    }

    fn advance_revision(&mut self) {
        self.revision = Uuid::new_v4();
    }
}
