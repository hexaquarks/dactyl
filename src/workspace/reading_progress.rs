use std::time::{Duration, Instant};

use super::{Focus, ReaderOrigin, Workspace};

const PAGE_DWELL: Duration = Duration::from_secs(6);
// A suspended event loop cannot tell whether the reader remained in the foreground.
const MAX_POLL_GAP: Duration = Duration::from_secs(1);

pub(super) struct PageVisit {
    page: usize,
    started: Instant,
    last_seen: Instant,
    counted: bool,
}

impl Workspace {
    pub fn set_terminal_focus(&mut self, focused: bool) {
        self.terminal_focused = focused;
        if !focused {
            self.page_visit = None;
        }
    }

    fn active_page(&self) -> Option<usize> {
        let reader = self.reader.as_ref()?;
        if !self.terminal_focused
            || self.focus.get() != Focus::Content
            || self.browse.is_some()
            || self.overlay_open()
            || !reader.tracks_reading_position()
            || self
                .reader_origin
                .as_ref()
                .and_then(ReaderOrigin::notebook_source)
                .is_some()
        {
            return None;
        }

        self.graphics.borrow().visible_page_for(reader.position)
    }

    pub(super) fn poll_reading_progress(&mut self, now: Instant) {
        let Some(page) = self.active_page() else {
            self.page_visit = None;
            return;
        };

        let Some(visit) = self.page_visit.as_mut().filter(|visit| {
            visit.page == page && now.duration_since(visit.last_seen) <= MAX_POLL_GAP
        }) else {
            self.page_visit = Some(PageVisit {
                page,
                started: now,
                last_seen: now,
                counted: false,
            });
            return;
        };

        visit.last_seen = now;
        if visit.counted || now.duration_since(visit.started) < PAGE_DWELL {
            return;
        }

        let Some(reader) = &self.reader else {
            return;
        };
        let Some(document) = reader.document() else {
            return;
        };

        // A paper opened from Browse can be saved while this page stays on screen.
        if self.dashboard.saved().position(&reader.paper.id).is_none() {
            self.page_visit = None;
            return;
        }

        visit.counted = true;
        self.dashboard
            .record_page(&reader.paper.id, page, document.page_count());
    }
}
