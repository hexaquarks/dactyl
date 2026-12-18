use std::{collections::HashSet, time::Instant};

use super::{Discovery, FeedResults, ListPosition, ListScroll, Paper, Query, Request, Results};
use crate::discovery::MAX_RESULTS;

// Bound speculative downloads even on a very tall display.
const MAX_INITIAL_PAPERS: usize = 8;
const VERIFIED_LOOKAHEAD: usize = 2;
const SCROLL_BATCH: usize = 3;
const APPEND_DISTANCE: usize = 5;

#[derive(Clone, Default)]
pub(super) struct Paging {
    pub(super) fetched: Option<Instant>,
    // Count raw entries, including overlaps that are removed from the visible list.
    next: Option<usize>,
    // Only this prefix has been seen since the latest first-page refresh.
    confirmed: usize,
    buffered: Option<Vec<Paper>>,
    approaching: bool,
    pub(super) verified: bool,
    pub(super) failure: Option<String>,
}

impl Paging {
    pub(super) fn first(count: usize, last: bool) -> Self {
        Self {
            fetched: Some(Instant::now()),
            next: next_offset(0, count, last),
            confirmed: count,
            ..Self::default()
        }
    }
}

pub(super) enum Fetch {
    Initial,
    Resume,
    Refresh,
    Next,
}

impl Discovery {
    pub(super) fn request(&mut self, fetch: Option<(Fetch, Query)>) {
        self.generation += 1;
        let (pending, query) = fetch.unzip();
        self.pending = pending;
        self.update = Some(Request {
            generation: self.generation,
            query,
        });
    }

    pub(super) fn load_first_page(&mut self, mut papers: Vec<Paper>, last: bool) {
        if self.active_query.as_ref().is_some_and(Query::is_recent) {
            self.paging = Paging::first(papers.len(), last);
            remove_duplicates(&[], &mut papers);
            self.paging.confirmed = papers.len();
        }

        self.results = Results::Loaded {
            papers: papers.into(),
            announcements: false,
        };
        self.save_favorite();
        self.prefetch();
    }

    pub(super) fn skip_unavailable(&mut self, next: Option<usize>) {
        self.paging.verified = true;
        self.paging.next = next;
        if self.selected_paper().is_none() {
            self.results = Results::Failed("No readable PDF in this group of results.".into());
        } else if next.is_some() {
            self.paging.failure = Some("No readable PDF in this group of results.".into());
        }
    }

    pub(super) fn retry_page(&mut self) {
        self.paging.failure = None;
        if self.selected_paper().is_none() {
            self.results = Results::Loading;
        }

        self.prefetch();
    }

    pub(super) fn has_more(&self) -> bool {
        self.paging.next.is_some()
    }

    pub(super) fn add_readable(&mut self, paper: Paper) -> bool {
        // More verified papers can arrive before the final raw page offset.
        self.pending = Some(Fetch::Next);
        let mut papers = match &self.results {
            Results::Loaded { papers, .. } => {
                if papers
                    .iter()
                    .any(|old| old.id.work_id() == paper.id.work_id())
                {
                    return false;
                }

                papers.to_vec()
            }
            _ => Vec::new(),
        };

        // Only advance the raw offset after the whole batch completes.
        // An interrupted batch can then resume without losing slow copies.
        self.paging.next.get_or_insert(0);
        self.paging.verified = true;
        papers.push(paper);
        self.paging.confirmed = papers.len();
        self.results = Results::Loaded {
            papers: papers.into(),
            announcements: false,
        };
        true
    }

    pub(super) fn verification_target(&self) -> Option<usize> {
        let capacity = self.hits.borrow().paper_capacity;
        if capacity == 0 {
            return None;
        }

        // One bounded batch per selection. Only navigation can request more,
        // even when very few of the first candidates turn out to be readable.
        if self.paging.confirmed == 0 {
            Some(capacity.min(MAX_INITIAL_PAPERS))
        } else {
            Some(SCROLL_BATCH)
        }
    }

    pub(super) fn prefetch(&mut self) {
        if self.pending.is_some() || self.paging.buffered.is_some() {
            return;
        }

        if let (Some(start), Some(query)) = (self.paging.next, &self.active_query) {
            self.request(Some((Fetch::Next, query.page(start))));
        }
    }

    pub(super) fn approach_end(&mut self, end: usize) {
        if self.paging.confirmed == 0 {
            return;
        }

        if self.paging.verified {
            if self.paging.failure.is_none() && end + VERIFIED_LOOKAHEAD >= self.paging.confirmed {
                self.prefetch();
            }
            return;
        }

        self.paging.approaching = end >= self.paging.confirmed.saturating_sub(APPEND_DISTANCE);
        // A failed page leaves the offset intact. Retry only on another navigation.
        if self.paging.approaching && !self.append_buffer() {
            self.prefetch();
        }
    }

    pub(super) fn finish_page(&mut self, result: Result<FeedResults, String>) -> bool {
        if self.paging.verified {
            match result {
                Ok(FeedResults::Readable(paper)) => return self.add_readable(*paper),
                Ok(FeedResults::Verified { next }) => self.paging.next = next,
                Ok(FeedResults::Skipped { next }) => self.skip_unavailable(next),
                Err(reason) if self.selected_paper().is_some() => {
                    self.paging.failure = Some(reason)
                }
                Err(reason) => self.results = Results::Failed(reason),
                _ => return false,
            }
            return true;
        }

        let (Some(start), Results::Loaded { papers, .. }) = (self.paging.next, &self.results)
        else {
            return false;
        };
        let (mut incoming, last) = match result {
            Ok(FeedResults::Papers(page)) => (page, false),
            Ok(FeedResults::LastPage(page)) => (page, true),
            _ => return false,
        };

        self.paging.next = next_offset(start, incoming.len(), last);
        remove_duplicates(&papers[..self.paging.confirmed], &mut incoming);
        if incoming.is_empty() {
            if self.paging.next.is_none() && self.paging.confirmed < papers.len() {
                // The server reached the end before the retained papers reappeared.
                self.insert_page(self.paging.confirmed, incoming);
                return true;
            }

            // A full overlap advances the offset, but wait for input before trying again.
            return false;
        }

        self.paging.buffered = Some(incoming);
        self.paging.approaching && self.append_buffer()
    }

    fn append_buffer(&mut self) -> bool {
        let Some(incoming) = self.paging.buffered.take() else {
            return false;
        };

        self.insert_page(self.paging.confirmed, incoming);
        self.paging.approaching = false;
        self.prefetch();
        true
    }

    pub(super) fn refresh_page(&mut self, mut fresh: Vec<Paper>, last: bool) {
        let count = fresh.len();
        let approaching = self.paging.approaching;
        self.paging = Paging::first(count, last);
        self.paging.approaching = approaching;
        remove_duplicates(&[], &mut fresh);
        self.insert_page(0, fresh);
        self.save_favorite();
        self.prefetch();
    }

    // Cached papers keep the reader's place, but never count towards an API offset.
    // Insert each page ahead of the unverified tail and move both anchors by ID.
    fn insert_page(&mut self, at: usize, page: Vec<Paper>) {
        let Results::Loaded { papers, .. } = &self.results else {
            return;
        };

        let mut combined = papers[..at].to_vec();
        combined.extend(page);
        self.paging.confirmed = combined.len();
        if self.paging.next.is_some() && at < papers.len() {
            let mut tail = papers[at..].to_vec();
            remove_duplicates(&combined, &mut tail);
            combined.extend(tail);
        }

        let locate = |paper: &Paper| combined.iter().position(|item| item.id == paper.id);
        let selected = papers.get(self.result_cursor).and_then(locate);
        let top = self.hits.get_mut().papers.scroll.position();
        let record = papers.get(top.record).and_then(locate);

        self.result_cursor =
            selected.unwrap_or_else(|| self.result_cursor.min(combined.len().saturating_sub(1)));
        let scroll = &mut self.hits.get_mut().papers.scroll;
        if let Some(record) = record {
            if record != top.record {
                *scroll = ListScroll::at(ListPosition { record, ..top });
            }
        } else {
            *scroll = ListScroll::default();
        }

        self.results = Results::Loaded {
            papers: combined.into(),
            announcements: false,
        };
        if selected.is_none() {
            self.close_details();
        }
    }
}

fn next_offset(start: usize, count: usize, last: bool) -> Option<usize> {
    (!last && count == MAX_RESULTS).then_some(start + count)
}

fn remove_duplicates(existing: &[Paper], incoming: &mut Vec<Paper>) {
    let mut seen: HashSet<_> = existing.iter().map(|paper| paper.id.clone()).collect();
    incoming.retain(|paper| seen.insert(paper.id.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arxiv::parse_feed;
    use crate::discovery::{Completion, OpenAlexFilter, Route};
    use crate::paper::PaperId;

    #[test]
    fn verified_results_stream_in_place_and_stop_until_navigation() {
        let mut browse = Discovery::default();
        let query = Query::new(Route::OpenAlex(Some(OpenAlexFilter::Domain("1"))), "").unwrap();
        browse.active_query = Some(query.clone());
        browse.hits.get_mut().paper_capacity = 50;
        browse.request(Some((Fetch::Initial, query)));

        let request = browse.take_update().unwrap();
        let target = request.query.unwrap().verification_target;
        assert_eq!(target, Some(MAX_INITIAL_PAPERS));

        let mut paper = parse_feed(include_str!("../../../tests/fixtures/arxiv/papers.xml"))
            .unwrap()
            .remove(0);
        let digest = blake3::hash(b"edition").to_hex();
        paper.id = PaperId::openalex("W123", &digest).unwrap();
        let first = paper.clone();
        let readable = |paper| Completion {
            generation: request.generation,
            result: Ok(FeedResults::Readable(Box::new(paper))),
        };

        assert!(browse.finish(readable(first.clone())));
        assert!(!browse.finish(readable(first.clone())));
        browse.approach_end(1);
        assert!(browse.take_update().is_none());

        paper.id = PaperId::openalex("W456", &digest).unwrap();
        assert!(browse.finish(readable(paper.clone())));
        assert_eq!(browse.selected_paper(), Some(&first));
        assert_eq!(browse.paging.confirmed, 2);
        assert!(browse.finish(Completion {
            generation: request.generation,
            result: Ok(FeedResults::Verified { next: Some(7) }),
        }));
        browse.resume_query();
        assert!(browse.take_update().is_none());

        browse.approach_end(2);
        let pending = browse.take_update().unwrap();
        let next = pending.query.unwrap();
        assert_eq!(
            next.route(),
            Route::OpenAlex(Some(OpenAlexFilter::Domain("1")))
        );
        assert_eq!(next.start, 7);
        assert_eq!(next.verification_target, Some(SCROLL_BATCH));

        browse.request(None);
        assert!(!browse.finish(Completion {
            generation: pending.generation,
            result: Ok(FeedResults::Readable(Box::new(paper))),
        }));
        assert_eq!(browse.selected_paper(), Some(&first));
        assert!(browse.pending.is_none());
    }

    #[test]
    fn dead_links_advance_and_quota_errors_keep_the_last_readable_selection() {
        let mut browse = Discovery::default();
        let query = Query::new(Route::OpenAlex(Some(OpenAlexFilter::Topic("T11958"))), "").unwrap();
        browse.active_query = Some(query.clone());
        browse.request(Some((Fetch::Initial, query.clone())));

        let request = browse.take_update().unwrap();
        let skipped = 6;
        browse.finish(Completion {
            generation: request.generation,
            result: Ok(FeedResults::Skipped {
                next: Some(skipped),
            }),
        });
        assert!(browse.can_retry());
        assert!(browse.take_update().is_none());

        browse.retry_page();
        let request = browse.take_update().unwrap();
        assert_eq!(request.query, Some(query.page(skipped)));

        let mut paper = parse_feed(include_str!("../../../tests/fixtures/arxiv/papers.xml"))
            .unwrap()
            .remove(0);
        let digest = blake3::hash(b"edition").to_hex();
        paper.id = PaperId::openalex("W123", &digest).unwrap();
        let next = skipped + 1;
        browse.finish(Completion {
            generation: request.generation,
            result: Ok(FeedResults::Readable(Box::new(paper.clone()))),
        });
        assert_eq!(browse.selected_paper(), Some(&paper));
        assert!(browse.take_update().is_none());

        browse.finish(Completion {
            generation: request.generation,
            result: Ok(FeedResults::Verified { next: Some(next) }),
        });

        browse.approach_end(1);
        let request = browse.take_update().unwrap();
        assert_eq!(request.query, Some(query.page(next)));
        browse.finish(Completion {
            generation: request.generation,
            result: Err("Search limit reached".into()),
        });
        assert_eq!(browse.selected_paper(), Some(&paper));
        assert_eq!(browse.page_error(), Some("Search limit reached"));

        browse.approach_end(1);
        assert!(browse.take_update().is_none());
        browse.retry_page();
        assert_eq!(browse.take_update().unwrap().query, Some(query.page(next)));
    }
}
