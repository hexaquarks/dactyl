mod arrivals;
mod feed;
mod picker;
mod preview;
pub(super) mod routes;
pub(super) mod session;
pub mod store;
pub(super) mod view;

use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};

use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::{
    arxiv::{CoverageCompletion, CoverageRequest, CoverageResult},
    paper::Paper,
};

#[derive(Default, Deserialize, Serialize)]
pub struct InboxState {
    follows: BTreeMap<String, Follow>,
    events: BTreeMap<String, InboxEvent>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    retired_works: VecDeque<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_viewed_arrival: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_work: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<arrivals::Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample: Option<crate::openalex::inbox::Sample>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_unread: BTreeMap<String, Date>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_at: Option<OffsetDateTime>,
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

    fn arrival_date(&self) -> Date {
        self.observed_at.to_offset(UtcOffset::UTC).date()
    }

    fn feed_date(&self) -> Date {
        if self.openalex() {
            self.event_time().to_offset(UtcOffset::UTC).date()
        } else {
            self.arrival_date()
        }
    }

    fn merge_metadata(&mut self, paper: Paper, complete: bool) {
        if self.paper.id != paper.id {
            return;
        }

        if self.paper.published_at.is_none() {
            self.paper.published_at = paper.published_at;
        }

        if complete {
            if self.paper.authors.is_empty() {
                self.paper.authors = paper.authors;
            }
            if self.paper.summary.is_empty() {
                self.paper.summary = paper.summary;
            }
            for category in paper.categories {
                if !self.paper.categories.contains(&category) {
                    self.paper.categories.push(category);
                }
            }
        }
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
                cursor: None,
                sample: None,
                pending_unread: BTreeMap::new(),
                failed_at: None,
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

    pub(super) fn unseen_edition_count(&self) -> usize {
        let today = OffsetDateTime::now_utc().date();
        self.events
            .values()
            .filter(|event| self.is_unseen(event, today))
            .map(InboxEvent::arrival_date)
            .collect::<BTreeSet<_>>()
            .len()
    }

    fn is_unseen(&self, event: &InboxEvent, today: Date) -> bool {
        self.visible_at(event, today)
            && self
                .last_viewed_arrival
                .is_none_or(|checkpoint| event.observed_at > checkpoint)
    }

    fn latest_unseen_arrival(&self) -> Option<OffsetDateTime> {
        let today = OffsetDateTime::now_utc().date();
        self.events
            .values()
            .filter(|event| self.is_unseen(event, today))
            .map(|event| event.observed_at)
            .max()
    }

    fn acknowledge_arrivals(&mut self, through: OffsetDateTime) {
        self.last_viewed_arrival = self.last_viewed_arrival.max(Some(through));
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
        // Only arXiv categories have announcement coverage checkpoints.
        let crate::discovery::Route::Arxiv(Some(_)) = crate::taxonomy::subscription_route(subject)?
        else {
            return None;
        };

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
            let event = match self.events.entry(paper.id.work_id().to_owned()) {
                Entry::Vacant(entry) => entry.insert(InboxEvent {
                    paper,
                    subjects: BTreeSet::new(),
                    announcement_subjects: BTreeSet::new(),
                    observed_at,
                    read_state: ReadState::Baseline,
                }),
                Entry::Occupied(entry) => {
                    let event = entry.into_mut();
                    event.merge_metadata(paper, complete);
                    event
                }
            };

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
