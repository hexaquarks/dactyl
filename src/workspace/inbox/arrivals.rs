use std::collections::{BTreeSet, VecDeque, btree_map::Entry};

use serde::{Deserialize, Serialize};
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    discovery::{ArrivalBatch, ArrivalRequest, OpenAlexFilter, Route},
    paper::PaperId,
    taxonomy::subscription_route,
};

use super::{InboxEvent, InboxState, ReadState, RefreshStatus};

pub(super) const CHECKS_PER_VISIT: usize = 3;
const OVERLAP: Duration = Duration::days(7);
const MAX_ARRIVALS: usize = 512;
// Keep work IDs beyond the full metadata window. A busy overlapping
// subject must not recycle evicted papers as today's unread arrivals.
const MAX_RETIRED_WORKS: usize = 8192;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Cursor {
    from: Date,
    through: Date,
    pub(super) start: usize,
    baseline: bool,
}

#[derive(Clone)]
pub(super) struct Check {
    pub subject: String,
    pub requested_more: bool,
    filter: OpenAlexFilter,
    follow_id: Uuid,
    checkpoint: Option<OffsetDateTime>,
    previous: Option<Cursor>,
    failed_at: Option<OffsetDateTime>,
    page: Cursor,
    checked_at: OffsetDateTime,
}

impl Check {
    pub fn new(state: &InboxState, subject: &str, at: OffsetDateTime, more: bool) -> Option<Self> {
        let Route::OpenAlex(Some(filter)) = subscription_route(subject)? else {
            return None;
        };
        let follow = state.follows.get(subject)?;
        let checkpoint = follow.checkpoint;
        let previous = follow.cursor;

        // A new check samples recent publications. Explicit paging stays on the
        // same date range, including after a restart or a change of UTC day.
        let page = if more {
            previous?
        } else {
            Cursor {
                from: checkpoint.unwrap_or(at).saturating_sub(OVERLAP).date(),
                through: at.date(),
                start: 0,
                baseline: checkpoint.is_none(),
            }
        };

        Some(Self {
            subject: subject.to_owned(),
            requested_more: false,
            filter,
            follow_id: follow.id,
            checkpoint,
            previous,
            failed_at: follow.failed_at,
            page,
            checked_at: at,
        })
    }

    pub fn continuation(&self) -> bool {
        self.page.start != 0
    }

    pub fn current(&self, state: &InboxState) -> bool {
        state.follows.get(&self.subject).is_some_and(|follow| {
            follow.id == self.follow_id
                && follow.checkpoint == self.checkpoint
                && follow.cursor == self.previous
                && follow.failed_at == self.failed_at
        })
    }

    fn request(&self, generation: u64, state: &InboxState) -> ArrivalRequest {
        let known = state
            .events
            .values()
            .filter(|event| event.openalex())
            .map(|event| event.paper.id.work_id().to_owned())
            .chain(state.retired_works.iter().cloned())
            .collect();

        ArrivalRequest {
            generation,
            filter: self.filter,
            from: self.page.from,
            through: self.page.through,
            start: self.page.start,
            known,
        }
    }
}

impl InboxEvent {
    fn openalex(&self) -> bool {
        matches!(self.paper.id, PaperId::OpenAlex { .. })
    }
}

impl InboxState {
    pub(super) fn visible(&self, event: &InboxEvent) -> bool {
        !event.openalex()
            || event
                .subjects
                .iter()
                .any(|key| self.follows.contains_key(key))
    }

    pub(super) fn apply_arrivals(
        &mut self,
        check: &Check,
        result: Result<ArrivalBatch, RefreshStatus>,
        observed_at: OffsetDateTime,
    ) -> RefreshStatus {
        if !check.current(self) {
            return RefreshStatus::Stale;
        }

        let follow = self
            .follows
            .get_mut(&check.subject)
            .expect("current follow");

        // Record failed attempts separately. They rotate behind untouched
        // subjects without advancing the overlap window or the page cursor.
        let batch = match result {
            Err(status) => {
                follow.failed_at = Some(observed_at);
                return status;
            }
            Ok(batch) => batch,
        };

        follow.failed_at = None;
        if !check.continuation() {
            // Records the last sample time, never a guarantee of complete coverage.
            follow.checkpoint = Some(check.checked_at);
        }
        follow.cursor = batch.next.map(|start| Cursor {
            start,
            ..check.page
        });

        for work in batch.matched_known {
            if let Some(event) = self.events.get_mut(&work) {
                event.subjects.insert(check.subject.clone());
            }
        }

        for paper in batch.papers {
            // The first verified edition owns this arrival. A second filter
            // must not change its PDF, read flag or local arrival day.
            let work = paper.id.work_id().to_owned();
            if self.retired_works.contains(&work) {
                continue;
            }

            let event = match self.events.entry(work) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(InboxEvent {
                    paper,
                    subjects: BTreeSet::new(),
                    announcement_subjects: BTreeSet::new(),
                    observed_at,
                    read_state: if check.page.baseline {
                        ReadState::Baseline
                    } else {
                        ReadState::Unread
                    },
                }),
            };
            event.subjects.insert(check.subject.clone());
        }

        self.trim_arrivals();
        RefreshStatus::Complete
    }

    fn trim_arrivals(&mut self) {
        let mut arrivals: Vec<_> = self
            .events
            .iter()
            .filter(|(_, event)| event.openalex())
            .map(|(key, event)| (event.observed_at, key.clone()))
            .collect();
        if arrivals.len() <= MAX_ARRIVALS {
            return;
        }

        arrivals.sort_unstable();
        for (_, key) in arrivals.iter().take(arrivals.len() - MAX_ARRIVALS) {
            self.events.remove(key);
            self.retired_works.push_back(key.clone());
        }
        while self.retired_works.len() > MAX_RETIRED_WORKS {
            self.retired_works.pop_front();
        }
    }
}

#[derive(Default)]
pub(super) struct Checks {
    pub pending: VecDeque<Check>,
    pub active: Option<Check>,
    pub saving: Option<Check>,
    pub cancel: bool,
    generation: u64,
}

impl Checks {
    pub fn running(&self) -> impl Iterator<Item = &Check> {
        self.pending.iter().chain(&self.active).chain(&self.saving)
    }

    pub fn retain_current(&mut self, state: &InboxState) {
        self.pending.retain(|check| check.current(state));
        if self
            .active
            .as_ref()
            .is_some_and(|check| !check.current(state))
        {
            self.active = None;
            self.cancel = true;
        }
    }

    pub fn take(&mut self, state: &InboxState) -> Option<ArrivalRequest> {
        // Wait for the previous commit so overlapping fields skip known PDFs.
        if self.active.is_some() || self.saving.is_some() {
            return None;
        }

        let check = self.pending.pop_front()?;
        self.generation += 1;
        let request = check.request(self.generation, state);
        self.active = Some(check);
        Some(request)
    }

    pub fn finish(&mut self, generation: u64) -> Option<Check> {
        if generation != self.generation {
            return None;
        }
        self.active.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paper::Paper;

    #[test]
    fn retired_work_is_not_reintroduced_as_a_new_edition_after_restart() {
        let now = OffsetDateTime::now_utc();
        let mut state = InboxState::default();
        state.follow("field:17", now);
        let check = Check::new(&state, "field:17", now, false).unwrap();
        let digest = blake3::hash(b"first edition").to_string();
        let paper = Paper {
            id: PaperId::openalex("W1", &digest).unwrap(),
            title: "Oldest".into(),
            authors: Vec::new(),
            summary: String::new(),
            categories: Vec::new(),
            pdf_url: "offline".into(),
            published_at: None,
        };
        let initial = ArrivalBatch {
            papers: vec![paper.clone()],
            ..ArrivalBatch::default()
        };
        state.apply_arrivals(&check, Ok(initial), now);
        state.set_read(&super::super::EventId::NewPaper("W1".into()), true);

        let later = now + Duration::DAY;
        let check = Check::new(&state, "field:17", later, false).unwrap();
        let papers = (2..=MAX_ARRIVALS + 1)
            .map(|number| Paper {
                id: PaperId::openalex(&format!("W{number}"), &digest).unwrap(),
                ..paper.clone()
            })
            .collect();
        let batch = ArrivalBatch {
            papers,
            ..ArrivalBatch::default()
        };
        state.apply_arrivals(&check, Ok(batch), later);
        let json = serde_json::to_vec(&state).unwrap();
        let state: InboxState = serde_json::from_slice(&json).unwrap();

        assert_eq!(state.events.len(), MAX_ARRIVALS);
        let retry = Check::new(&state, "field:17", later, false).unwrap();
        assert!(retry.request(1, &state).known.contains("W1"));
    }
}
