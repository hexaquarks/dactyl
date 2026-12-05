pub(super) mod routes;
pub(super) mod session;
pub mod store;
pub(super) mod view;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    arxiv::{CoverageCompletion, CoverageRequest, CoverageResult},
    paper::Paper,
};

#[derive(Default, Deserialize, Serialize)]
pub struct InboxState {
    follows: BTreeMap<String, Follow>,
    events: BTreeMap<String, InboxEvent>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum EventId {
    NewPaper(String),
}

#[derive(Deserialize, Serialize)]
struct Follow {
    id: Uuid,
    followed_at: OffsetDateTime,
    checkpoint: Option<OffsetDateTime>,
}

#[derive(Deserialize, Serialize)]
pub struct InboxEvent {
    pub paper: Paper,
    pub subjects: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    announcement_subjects: BTreeSet<String>,
    pub observed_at: OffsetDateTime,
    pub read_state: ReadState,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub enum ReadState {
    Baseline,
    Unread,
    Read,
}

impl InboxEvent {
    pub fn is_read(&self) -> bool {
        self.read_state != ReadState::Unread
    }

    pub fn event_time(&self) -> OffsetDateTime {
        self.paper.published_at.unwrap_or(self.observed_at)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum RefreshStatus {
    Complete,
    Limited(String),
    Offline(String),
    Failed(String),
    Stale,
}

impl InboxState {
    pub fn follow(&mut self, subject: &str, followed_at: OffsetDateTime) {
        self.follows
            .entry(subject.to_owned())
            .or_insert_with(|| Follow {
                id: Uuid::new_v4(),
                followed_at,
                checkpoint: None,
            });
    }

    pub fn unfollow(&mut self, subject: &str) {
        self.follows.remove(subject);
    }

    pub fn checkpoint(&self, subject: &str) -> Option<OffsetDateTime> {
        self.follows.get(subject)?.checkpoint
    }

    pub fn events(&self) -> &BTreeMap<String, InboxEvent> {
        &self.events
    }

    pub fn event(&self, id: &EventId) -> Option<&InboxEvent> {
        match id {
            EventId::NewPaper(base) => self.events.get(base),
        }
    }

    pub(super) fn matching_subjects<'a>(&self, event: &'a InboxEvent) -> BTreeSet<&'a str> {
        // A complete search can verify a cross-listing even while that subject's check
        // is pending. Keep its display reasons separate from per-subject search history.
        let current_matches = event
            .paper
            .categories
            .iter()
            .filter(|category| self.follows.contains_key(*category));

        event
            .subjects
            .iter()
            .chain(&event.announcement_subjects)
            .chain(current_matches)
            .map(String::as_str)
            .collect()
    }

    pub fn set_read(&mut self, id: &EventId, read: bool) -> bool {
        let EventId::NewPaper(base) = id;
        let Some(event) = self.events.get_mut(base) else {
            return false;
        };

        event.read_state = if read {
            ReadState::Read
        } else {
            ReadState::Unread
        };
        true
    }

    pub(super) fn ordered_events(
        &self,
        unread_only: bool,
        pinned: Option<&EventId>,
    ) -> Vec<EventId> {
        let mut events: Vec<_> = self
            .events
            .iter()
            .filter_map(|(base, event)| {
                let id = EventId::NewPaper(base.clone());
                (!unread_only || !event.is_read() || pinned == Some(&id)).then_some((id, event))
            })
            .collect();

        events.sort_by(|(left_id, left), (right_id, right)| {
            right
                .event_time()
                .cmp(&left.event_time())
                .then_with(|| left_id.cmp(right_id))
        });

        events.into_iter().map(|(id, _)| id).collect()
    }

    pub(super) fn unread_count(&self) -> usize {
        self.events
            .values()
            .filter(|event| !event.is_read())
            .count()
    }

    fn is_current(&self, request: &CoverageRequest) -> bool {
        self.follows.get(&request.subject).is_some_and(|follow| {
            follow.id == request.follow_id && follow.checkpoint == request.checkpoint
        })
    }

    pub fn refresh_request(
        &self,
        subject: &str,
        through: OffsetDateTime,
    ) -> Option<CoverageRequest> {
        let follow = self.follows.get(subject)?;
        let previous = follow.checkpoint.unwrap_or(follow.followed_at);
        if through < previous || follow.checkpoint == Some(through) {
            return None;
        }

        Some(CoverageRequest {
            subject: subject.to_owned(),
            follow_id: follow.id,
            followed_at: follow.followed_at,
            checkpoint: follow.checkpoint,
            through,
        })
    }

    pub fn apply(
        &mut self,
        completion: CoverageCompletion,
        observed_at: OffsetDateTime,
    ) -> RefreshStatus {
        let CoverageCompletion { request, result } = completion;
        let Some(follow) = self.follows.get_mut(&request.subject) else {
            return RefreshStatus::Stale;
        };

        // A refollow creates a new identity even if both actions share a clock tick.
        if follow.id != request.follow_id || follow.checkpoint != request.checkpoint {
            return RefreshStatus::Stale;
        }

        let (papers, complete) = match result {
            CoverageResult::Complete(papers) => (papers, true),
            CoverageResult::Announcements(papers) => (papers, false),
            CoverageResult::Limited { reason } => return RefreshStatus::Limited(reason),
            CoverageResult::Offline(reason) => return RefreshStatus::Offline(reason),
            CoverageResult::Failed(reason) => return RefreshStatus::Failed(reason),
        };

        for paper in papers {
            if !complete && !paper.categories.contains(&request.subject) {
                continue;
            }

            let published_at = paper.published_at;
            let submitted_after_follow = published_at.is_some_and(|date| date > follow.followed_at);
            let paper_id = paper.id.clone();
            let event = self
                .events
                .entry(paper.id.arxiv_id().to_owned())
                .or_insert_with(|| InboxEvent {
                    paper,
                    subjects: BTreeSet::new(),
                    announcement_subjects: BTreeSet::new(),
                    observed_at,
                    read_state: ReadState::Baseline,
                });

            if event.paper.id == paper_id && event.paper.published_at.is_none() {
                event.paper.published_at = published_at;
            }

            if !complete {
                if !event.subjects.contains(&request.subject) {
                    event.announcement_subjects.insert(request.subject.clone());
                }
                continue;
            }

            // An announcement tells us the paper exists, even before search indexes it.
            event.announcement_subjects.remove(&request.subject);
            let new_match = event.subjects.insert(request.subject.clone());
            // The API can index an older submission after a complete baseline.
            let appeared_after_baseline = follow.checkpoint.is_some() && new_match;
            let is_new = submitted_after_follow || appeared_after_baseline;

            if is_new && event.read_state == ReadState::Baseline {
                event.read_state = ReadState::Unread;
            }
        }

        if !complete {
            // Daily announcements include replacements and cannot certify the submitted-date range.
            return RefreshStatus::Limited("Only daily announcements are available".into());
        }

        follow.checkpoint = Some(request.through);
        RefreshStatus::Complete
    }
}
