use std::collections::{BTreeMap, BTreeSet};

use reqwest::Url;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::paper::Paper;

use super::{SearchPage, query};

const CHECK_OVERLAP: Duration = Duration::days(3);
const SEARCH_WINDOW: Duration = Duration::days(7);
// arXiv caps results per query. A result set at the cap may have more unseen papers.
const SEARCH_RESULT_CAP: usize = 30_000;

#[derive(Clone, Debug)]
pub struct CoverageRequest {
    pub(crate) subject: String,
    pub(crate) follow_id: Uuid,
    pub(crate) followed_at: OffsetDateTime,
    pub(crate) checkpoint: Option<OffsetDateTime>,
    pub(crate) through: OffsetDateTime,
}

impl CoverageRequest {
    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub(crate) fn same_check(&self, other: &Self) -> bool {
        self.subject == other.subject
            && self.follow_id == other.follow_id
            && self.checkpoint == other.checkpoint
    }
}

#[derive(Debug)]
pub struct CoverageCompletion {
    pub request: CoverageRequest,
    pub result: CoverageResult,
}

#[derive(Debug)]
pub enum CoverageResult {
    Complete(Vec<Paper>),
    // Daily announcements can supply metadata without proving submitted-date coverage.
    Announcements(Vec<Paper>),
    Limited { reason: String },
    Offline(String),
    Failed(String),
}

pub(super) struct CoverageJob {
    pub request: CoverageRequest,
    pub daily_fallback: bool,
    window_start: OffsetDateTime,
    window_end: OffsetDateTime,
    final_minute: OffsetDateTime,
    offset: usize,
    total: Option<usize>,
    overlap_id: Option<String>,
    window_ids: BTreeSet<String>,
    papers: BTreeMap<String, Paper>,
}

impl CoverageJob {
    pub fn new(request: CoverageRequest) -> Self {
        let previous = request.checkpoint.unwrap_or(request.followed_at);
        // Cover late indexing over a weekend and seed recent older entries on the first check.
        let window_start = utc_minute(previous.saturating_sub(CHECK_OVERLAP));
        let final_minute = utc_minute(request.through);
        let window_end = window_start.saturating_add(SEARCH_WINDOW).min(final_minute);

        Self {
            request,
            daily_fallback: false,
            window_start,
            window_end,
            final_minute,
            offset: 0,
            total: None,
            overlap_id: None,
            window_ids: BTreeSet::new(),
            papers: BTreeMap::new(),
        }
    }

    pub fn url(&self, endpoint: &Url) -> Url {
        query::coverage_page_url(
            endpoint,
            &self.request.subject,
            self.window_start,
            self.window_end,
            self.offset,
        )
    }

    pub fn accept_page(&mut self, page: SearchPage) -> Option<CoverageResult> {
        if let Err(reason) = self.validate_page(&page) {
            return Some(CoverageResult::Limited {
                reason: reason.into(),
            });
        }

        let end_offset = self.offset + page.papers.len();
        self.total = Some(page.total);

        if end_offset < page.total {
            // Ask for the last row again so the next page can verify the boundary.
            self.overlap_id = page
                .papers
                .last()
                .map(|paper| paper.id.arxiv_id().to_owned());
            self.offset = end_offset - 1;
            self.collect_papers(page.papers);
            return None;
        }

        self.collect_papers(page.papers);
        if self.window_ids.len() != page.total {
            return Some(CoverageResult::Limited {
                reason: "The arXiv result set shifted between pages".into(),
            });
        }

        if self.window_end == self.final_minute {
            let papers = std::mem::take(&mut self.papers).into_values().collect();
            return Some(CoverageResult::Complete(papers));
        }

        self.advance_window();

        None
    }

    fn validate_page(&self, page: &SearchPage) -> Result<(), &'static str> {
        if page.total >= SEARCH_RESULT_CAP {
            return Err("The arXiv search reached its result limit");
        }

        let expected_size = page
            .total
            .saturating_sub(self.offset)
            .min(query::MAX_RESULTS);
        if page.start != self.offset
            || self.total.is_some_and(|total| total != page.total)
            || page.papers.len() != expected_size
        {
            return Err("The arXiv response did not cover the requested page");
        }

        let first_id = page.papers.first().map(|paper| paper.id.arxiv_id());
        if let Some(overlap_id) = self.overlap_id.as_deref()
            && first_id != Some(overlap_id)
        {
            return Err("The arXiv result set shifted between pages");
        }

        for paper in &page.papers {
            let in_subject = paper.categories.contains(&self.request.subject);
            let in_window = paper
                .published_at
                .map(utc_minute)
                .is_some_and(|minute| (self.window_start..=self.window_end).contains(&minute));

            if !in_subject || !in_window {
                return Err("The arXiv response included a paper outside the requested coverage");
            }
        }

        Ok(())
    }

    fn collect_papers(&mut self, papers: Vec<Paper>) {
        for paper in papers {
            let base_id = paper.id.arxiv_id().to_owned();
            self.window_ids.insert(base_id.clone());

            // The upper query minute can include later seconds than this check covers.
            if paper
                .published_at
                .is_some_and(|date| date <= self.request.through)
            {
                self.papers.entry(base_id).or_insert(paper);
            }
        }
    }

    fn advance_window(&mut self) {
        // Search bounds are inclusive. Keep the shared minute on both sides of the seam.
        self.window_start = self.window_end;
        self.window_end = self
            .window_start
            .saturating_add(SEARCH_WINDOW)
            .min(self.final_minute);
        self.offset = 0;
        self.total = None;
        self.overlap_id = None;
        self.window_ids.clear();
    }
}

fn utc_minute(timestamp: OffsetDateTime) -> OffsetDateTime {
    // Unix timestamps use UTC. Euclidean division also rounds pre-epoch times down.
    let seconds_per_minute = Duration::MINUTE.whole_seconds();
    let seconds = timestamp.unix_timestamp().div_euclid(seconds_per_minute) * seconds_per_minute;

    OffsetDateTime::from_unix_timestamp(seconds).expect("minute of a valid UTC timestamp")
}
