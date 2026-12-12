use std::collections::HashSet;

use super::{Discovery, FeedResults, Paper, Request, Results};
use crate::arxiv::MAX_RESULTS;

const APPEND_DISTANCE: usize = 5;

#[derive(Clone, Default)]
pub(super) struct Paging {
    // Count raw entries, including overlaps that are removed from the visible list.
    next: Option<usize>,
    buffered: Option<Vec<Paper>>,
    approaching: bool,
}

impl Discovery {
    pub(super) fn request(&mut self, query: Option<crate::arxiv::Query>) {
        self.generation += 1;
        self.pending = query.is_some();
        self.update = Some(Request {
            generation: self.generation,
            query,
        });
    }

    pub(super) fn load_first_page(&mut self, mut papers: Vec<Paper>, last: bool) {
        if self
            .active_query
            .as_ref()
            .is_some_and(|query| query.is_recent())
        {
            self.paging.next = next_offset(0, papers.len(), last);
            remove_duplicates(&[], &mut papers);
        }

        self.results = Results::Loaded {
            papers: papers.into(),
            announcements: false,
        };
        self.prefetch();
    }

    pub(super) fn prefetch(&mut self) {
        if self.pending || self.paging.buffered.is_some() {
            return;
        }

        if let (Some(start), Some(query)) = (self.paging.next, &self.active_query) {
            self.request(Some(query.page(start)));
        }
    }

    pub(super) fn approach_end(&mut self, end: usize) {
        let Results::Loaded { papers, .. } = &self.results else {
            return;
        };

        self.paging.approaching = end >= papers.len().saturating_sub(APPEND_DISTANCE);
        if self.paging.approaching {
            self.append_buffer();
            // A failed page leaves the offset intact. Retry only on another navigation.
            self.prefetch();
        }
    }

    pub(super) fn finish_page(&mut self, result: Result<FeedResults, String>) -> bool {
        let (Some(start), Results::Loaded { papers, .. }) = (self.paging.next, &self.results)
        else {
            return false;
        };
        let (mut incoming, last) = match result {
            Ok(FeedResults::Papers(page)) => (page, false),
            Ok(FeedResults::LastPage(page)) => (page, true),
            _ => return false,
        };

        let next = next_offset(start, incoming.len(), last);
        remove_duplicates(papers, &mut incoming);
        if incoming.is_empty() {
            self.paging.next = None;
            return false;
        }

        self.paging.next = next;
        self.paging.buffered = Some(incoming);
        self.paging.approaching && self.append_buffer()
    }

    fn append_buffer(&mut self) -> bool {
        let Results::Loaded { papers, .. } = &mut self.results else {
            return false;
        };
        let Some(incoming) = self.paging.buffered.take() else {
            return false;
        };

        let mut combined = papers.to_vec();
        combined.extend(incoming);
        *papers = combined.into();
        self.paging.approaching = false;
        self.prefetch();
        true
    }
}

fn next_offset(start: usize, count: usize, last: bool) -> Option<usize> {
    (!last && count == MAX_RESULTS).then_some(start + count)
}

fn remove_duplicates(existing: &[Paper], incoming: &mut Vec<Paper>) {
    let mut seen: HashSet<_> = existing.iter().map(|paper| paper.id.clone()).collect();
    incoming.retain(|paper| seen.insert(paper.id.clone()));
}
