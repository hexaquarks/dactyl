use std::{collections::HashSet, time::Instant};

use super::{Discovery, FeedResults, ListPosition, ListScroll, Paper, Query, Request, Results};
use crate::discovery::MAX_RESULTS;

// Bound speculative downloads even on a very tall display.
const MAX_INITIAL_PAPERS: usize = 8;
// Each batch already limits parallel downloads and alternate copies. Cap the
// entire fill too, including pages where every candidate fails verification.
const MAX_FILL_BATCHES: usize = 6;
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
    batches: usize,
    added_in_batch: bool,
    navigation_end: usize,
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

    pub(super) fn finish_verification(&mut self, next: Option<usize>) {
        self.paging.verified = true;
        let start = self.paging.next.unwrap_or_default();
        self.paging.next = next.filter(|&offset| offset > start);

        // An empty page or a batch of duplicates can advance the raw offset
        // without adding a row. Keep scanning only while the fill has budget.
        if self.paging.added_in_batch || self.can_fill_verified() {
            return;
        }

        if self.selected_paper().is_none() {
            self.results = Results::Failed("No readable PDF in this group of results.".into());
        } else if self.has_more() {
            self.paging.failure = Some("No new readable PDF in this group of results.".into());
        }
    }

    pub(super) fn retry_page(&mut self) {
        self.paging.failure = None;
        self.paging.batches = 0;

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
        self.paging.added_in_batch = true;

        papers.push(paper);
        self.paging.confirmed = papers.len();
        self.results = Results::Loaded {
            papers: papers.into(),
            announcements: false,
        };
        true
    }

    pub(super) fn begin_verification(&mut self) -> Option<usize> {
        self.paging.batches += 1;
        self.paging.added_in_batch = false;

        let capacity = self.hits.borrow().paper_capacity;
        if capacity == 0 {
            return None;
        }

        // Estimate the first batch only. Subsequent batches use the rendered list.
        if self.paging.batches == 1 && self.paging.confirmed == 0 {
            Some(capacity.min(MAX_INITIAL_PAPERS))
        } else {
            Some(SCROLL_BATCH)
        }
    }

    fn can_fill_verified(&self) -> bool {
        self.paging.verified
            && self.has_more()
            && self.paging.failure.is_none()
            && self.paging.batches < MAX_FILL_BATCHES
    }

    pub(in crate::workspace) fn fill_verified(&mut self) {
        if !self.can_fill_verified() || self.pending.is_some() || self.update.is_some() {
            return;
        }

        // Hit areas reflect the final width, wrapped titles, preview and footer.
        // A redraw after a resize or a streamed batch can expose the tail again.
        let panel = &self.hits.get_mut().papers;
        let needs_more = match &self.results {
            Results::Loading => true,
            Results::Loaded { .. } => panel
                .choices
                .last()
                .is_some_and(|last| last.index + 1 + VERIFIED_LOOKAHEAD >= self.paging.confirmed),
            _ => false,
        };

        if needs_more {
            self.prefetch();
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
            // Repeated events at the same edge must not renew a failed scan.
            if end <= self.paging.navigation_end || self.paging.failure.is_some() {
                return;
            }

            self.paging.navigation_end = end;
            self.paging.batches = 0;

            if end + VERIFIED_LOOKAHEAD >= self.paging.confirmed {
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
                Ok(FeedResults::Verified { next } | FeedResults::Skipped { next }) => {
                    self.finish_verification(next);
                }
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
    use crate::workspace::discovery::mouse::ChoiceHit;

    #[test]
    fn verified_results_stream_in_place_and_ignore_stale_completions() {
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
    fn an_empty_last_page_after_skips_leaves_loading_and_allows_retry() {
        let mut browse = Discovery::default();
        browse.open_recent_subject("dec.GDS");
        let first = browse.take_update().unwrap();

        browse.finish(Completion {
            generation: first.generation,
            result: Ok(FeedResults::Skipped { next: Some(25) }),
        });
        browse.fill_verified();
        let last = browse.take_update().unwrap();

        browse.finish(Completion {
            generation: last.generation,
            result: Ok(FeedResults::Verified { next: None }),
        });
        browse.fill_verified();
        assert!(browse.can_retry());
        assert!(!browse.has_more());
        assert!(browse.take_update().is_none());
    }

    #[test]
    fn duplicate_only_batches_leave_a_continuation_after_the_automatic_limit() {
        let mut browse = Discovery::default();
        browse.open_recent_subject("dec.GDS");
        let first = browse.take_update().unwrap();
        let paper = parse_feed(include_str!("../../../tests/fixtures/arxiv/papers.xml"))
            .unwrap()
            .remove(0);

        browse.finish(Completion {
            generation: first.generation,
            result: Ok(FeedResults::Readable(Box::new(paper.clone()))),
        });
        browse.finish(Completion {
            generation: first.generation,
            result: Ok(FeedResults::Verified { next: Some(1) }),
        });

        browse.hits.get_mut().papers.choices.push(ChoiceHit {
            area: ratatui::layout::Rect::new(0, 0, 20, 2),
            index: 0,
            first_line_visible: true,
        });
        browse.approach_end(1);

        for offset in 1..=MAX_FILL_BATCHES {
            let request = browse.take_update().unwrap();
            assert!(!browse.finish(Completion {
                generation: request.generation,
                result: Ok(FeedResults::Readable(Box::new(paper.clone()))),
            }));

            browse.finish(Completion {
                generation: request.generation,
                result: Ok(FeedResults::Verified {
                    next: Some(offset + 1),
                }),
            });
            browse.approach_end(1);
            browse.fill_verified();
        }

        assert!(browse.can_retry());
        assert!(browse.take_update().is_none());

        browse.retry_page();
        let retry = browse.take_update().unwrap();
        assert_eq!(retry.query.unwrap().start, MAX_FILL_BATCHES + 1);
    }

    #[test]
    fn dead_links_advance_and_quota_errors_keep_the_last_readable_selection() {
        let mut browse = Discovery::default();
        let query = Query::new(Route::OpenAlex(Some(OpenAlexFilter::Topic("T11958"))), "").unwrap();
        browse.active_query = Some(query.clone());
        browse.results = Results::Loading;
        browse.request(Some((Fetch::Initial, query.clone())));

        for offset in 1..=MAX_FILL_BATCHES {
            let request = browse.take_update().unwrap();
            assert_eq!(request.query.unwrap().start, offset - 1);

            browse.finish(Completion {
                generation: request.generation,
                result: Ok(FeedResults::Skipped { next: Some(offset) }),
            });
            browse.fill_verified();
        }

        let skipped = MAX_FILL_BATCHES;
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

        browse.fill_verified();
        assert!(browse.take_update().is_none());

        browse.approach_end(1);
        assert!(browse.take_update().is_none());

        browse.retry_page();
        let retry = browse.take_update().unwrap();
        assert_eq!(retry.query, Some(query.page(next)));

        // A repeated raw offset must not enqueue the same verification again.
        browse.finish(Completion {
            generation: retry.generation,
            result: Ok(FeedResults::Skipped { next: Some(next) }),
        });
        assert!(!browse.has_more());
        assert_eq!(browse.selected_paper(), Some(&paper));
    }
}
