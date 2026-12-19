use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::mpsc,
};

use futures_util::future::{Either, join, join_all, select};
use time::{Date, Duration};
use tokio::sync::{Semaphore, watch};

use super::{DiscoveryError, MAX_PARALLEL_PDFS, Page, Paper, SEARCH_LIMIT, Shared, Worker, works};
use crate::discovery::OpenAlexFilter;

pub(crate) const PAGE_SIZE: usize = 100;
pub(crate) const HISTORY_DAYS: i64 = 7;
pub(crate) const RECENT_DAYS: usize = 3;
pub(crate) const PER_DAY: usize = 5;
pub const LOAD_LIMIT: usize = 6;

#[derive(Clone, Debug)]
pub struct ArrivalRequest {
    pub generation: u64,
    pub filter: OpenAlexFilter,
    pub from: Date,
    pub through: Date,
    pub start: usize,
    pub known: HashSet<String>,
    pub continuation: bool,
    pub previous_sample: Sample,
    pub checkpoint: Option<Date>,
}

#[derive(Debug)]
pub struct ArrivalCompletion {
    pub generation: u64,
    pub result: Result<ArrivalBatch, DiscoveryError>,
}

#[derive(Debug, Default)]
pub struct ArrivalBatch {
    pub papers: Vec<Paper>,
    pub matched_known: Vec<String>,
    /// Raw work offset in the same inclusive date window, independent of the page cache.
    pub next: Option<usize>,
    pub remaining_through: Option<Date>,
    pub capped_day: Option<Date>,
    pub sample: Option<Sample>,
    pub failed: BTreeMap<String, Date>,
    pub arrivals: BTreeMap<String, Date>,
    pub partial: bool,
}

impl ArrivalRequest {
    fn cached_range(&self, pages: &lru::LruCache<reqwest::Url, Page>) -> Option<reqwest::Url> {
        if !self.continuation || self.from != self.through || self.start >= PAGE_SIZE {
            return None;
        }

        let from = self.previous_sample.from?;
        let through = self.checkpoint?;
        let range = self.window_url(from, through, 0);
        let page = pages.peek(&range)?;
        (page.meta.count <= PAGE_SIZE && (from..=through).contains(&self.from)).then_some(range)
    }

    fn url(&self) -> reqwest::Url {
        self.range_url(self.through, self.start)
    }

    fn range_url(&self, through: Date, start: usize) -> reqwest::Url {
        self.window_url(self.from, through, start)
    }

    fn window_url(&self, from: Date, through: Date, start: usize) -> reqwest::Url {
        let mut url = works::page_url(Some(self.filter), Some(from), through, start, PAGE_SIZE);
        url.query_pairs_mut()
            .append_pair("sort", "publication_date:desc");
        url
    }
}

impl Worker {
    pub(super) async fn run_arrivals(
        &mut self,
        mut incoming: watch::Receiver<Option<ArrivalRequest>>,
        outgoing: mpsc::Sender<ArrivalCompletion>,
    ) {
        while incoming.changed().await.is_ok() {
            loop {
                let Some(request) = incoming.borrow_and_update().clone() else {
                    break;
                };

                let generation = request.generation;
                let changed = std::pin::pin!(incoming.changed());
                let pending = std::pin::pin!(self.arrivals(request, &outgoing));

                match select(changed, pending).await {
                    Either::Left((Ok(()), _)) => continue,
                    Either::Left((Err(_), _)) => return,
                    Either::Right((result, _)) => {
                        if outgoing
                            .send(ArrivalCompletion { generation, result })
                            .is_err()
                        {
                            return;
                        }
                        break;
                    }
                }
            }
        }
    }

    // A shifted range head also invalidates narrower single-day pages.
    fn invalidate_subject(&mut self, filter: OpenAlexFilter) {
        let subject = works::subject_filter(filter);
        let stale: Vec<_> = self
            .pages
            .iter()
            .filter(|(url, _)| {
                url.query_pairs().any(|(key, value)| {
                    key == "filter" && value.split(',').any(|clause| clause == subject)
                })
            })
            .map(|(url, _)| url.clone())
            .collect();
        for url in stale {
            self.pages.pop(&url);
        }
    }

    async fn arrivals(
        &mut self,
        request: ArrivalRequest,
        outgoing: &mpsc::Sender<ArrivalCompletion>,
    ) -> Result<ArrivalBatch, DiscoveryError> {
        if request.from > request.through || request.start >= SEARCH_LIMIT {
            return Err("Invalid OpenAlex date window or offset.".into());
        }

        let url = request
            .cached_range(&self.pages)
            .unwrap_or_else(|| request.url());
        // Refresh the head on every check. Explicit continuations can reuse its metadata.
        if !request.continuation || !self.pages.contains(&url) {
            let page = self.shared.load_page(url.clone()).await?;
            if !request.continuation {
                self.invalidate_subject(request.filter);
            }
            self.pages.put(url.clone(), page);
        }

        let scan = Scan {
            request: &request,
            shared: &self.shared,
            outgoing,
            slots: Semaphore::new(MAX_PARALLEL_PDFS),
        };
        let page = self.pages.get(&url).expect("loaded arrivals");
        let result = scan.inspect(page, request.through, request.start).await;
        if result.is_err() {
            self.pages.pop(&url);
        }
        result
    }
}

struct Scan<'a> {
    request: &'a ArrivalRequest,
    shared: &'a Shared,
    outgoing: &'a mpsc::Sender<ArrivalCompletion>,
    slots: Semaphore,
}

/// Only metadata identities and coverage survive a refresh. Full work records
/// stay in the bounded page cache and never become feed rows without a PDF.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Sample {
    pub ids: BTreeSet<String>,
    // Complete metadata supports arrival detection. A readable count also
    // requires exhausting the PDF candidates for that particular day.
    pub complete_days: BTreeSet<Date>,
    pub exhausted_days: BTreeSet<Date>,
    pub failed: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unavailable_days: BTreeSet<Date>,
    // Each offset belongs to a single-date query, never to the shared range.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub day_offsets: Vec<(Date, usize)>,
    pub from: Option<Date>,
    pub count: usize,
    pub daily_counts: Vec<(Date, usize)>,
    // IDs streamed while a narrower metadata request was still pending.
    pub unconfirmed: BTreeMap<String, time::OffsetDateTime>,
    pub capped_day: Option<Date>,
}

type Candidates<'a> = Vec<(usize, &'a works::Work)>;

struct Plan<'a> {
    groups: BTreeMap<Date, Candidates<'a>>,
    targets: BTreeMap<Date, usize>,
    supplement: Option<Date>,
    batch: ArrivalBatch,
}

impl ArrivalRequest {
    fn plan<'a>(&self, page: &'a Page, through: Date, start: usize) -> Plan<'a> {
        let page_start = start - start % PAGE_SIZE;
        let end = page_start + PAGE_SIZE;
        let another_page = end < page.meta.count.min(SEARCH_LIMIT);
        let recent = self
            .through
            .saturating_sub(Duration::days(RECENT_DAYS as i64 - 1));
        let mut batch = ArrivalBatch::default();
        let mut sample = Sample {
            from: Some(self.from),
            count: page.meta.count,
            ..Sample::default()
        };
        let mut groups = BTreeMap::new();
        let mut oldest = through;
        let mut deferred_days = BTreeSet::new();

        let mut known_per_day = BTreeMap::<Date, usize>::new();
        let mut seen_candidates = BTreeMap::<Date, Candidates>::new();
        let rows = page
            .results
            .iter()
            .take(PAGE_SIZE)
            .filter(|work| self.from != through || work.publication_date() == Some(through))
            .enumerate()
            .skip(start - page_start);
        for (index, work) in rows {
            let (Some(date), Some(key)) = (work.publication_date(), work.key()) else {
                continue;
            };
            if !(self.from..=through).contains(&date) {
                continue;
            }

            oldest = oldest.min(date);
            if work.copies().is_empty() || !sample.ids.insert(key.to_owned()) {
                continue;
            }
            if self.known.contains(key) {
                *known_per_day.entry(date).or_default() += 1;
                batch.matched_known.push(key.to_owned());
                continue;
            }

            let offset = page_start + index;
            if !self.continuation {
                let seen = self.previous_sample.ids.contains(key);
                if !seen
                    && self.checkpoint.is_some_and(|last| {
                        date > last || self.previous_sample.complete_days.contains(&date)
                    })
                {
                    batch.arrivals.insert(key.to_owned(), date);
                }

                let retry = self.previous_sample.failed.contains(key);
                if date >= recent && seen && !retry {
                    seen_candidates
                        .entry(date)
                        .or_default()
                        .push((offset, work));
                    continue;
                }
                if date < recent {
                    deferred_days.insert(date);
                    batch.defer(offset, date);
                    continue;
                }
            }

            // Explicit paging follows the provider's order across day boundaries.
            let group = if self.continuation { through } else { date };
            groups
                .entry(group)
                .or_insert_with(Vec::new)
                .push((offset, work));
        }

        // Top up profiles sampled with fewer rows, but never page through
        // an unchanged baseline automatically on every refresh.
        let mut targets = BTreeMap::new();
        for (date, candidates) in seen_candidates {
            let known = known_per_day.get(&date).copied().unwrap_or_default();
            let fresh = groups.get(&date).map_or(0, Vec::len);
            let missing = PER_DAY.saturating_sub(known);
            if missing == 0 {
                deferred_days.insert(date);
                batch.defer(candidates[0].0, date);
                continue;
            }

            // Failed retries consume attempts, not readable slots. Keep
            // reserve candidates available within the same transfer budget.
            targets.insert(date, missing.max(fresh).min(PER_DAY));
            groups.entry(date).or_default().extend(candidates);
        }

        // Once the provider's offset limit is reached, continue in a
        // narrower date range instead of stranding all earlier dates.
        if end >= SEARCH_LIMIT && page.meta.count > SEARCH_LIMIT {
            batch.capped_day = Some(oldest);
        }

        let mut supplement = None;
        if another_page {
            batch.defer(end, oldest);
            if !self.continuation && oldest >= recent && oldest > self.from {
                supplement = oldest.previous_day().filter(|day| *day >= recent);
            }
            // Leave enough candidates for the full retry budget even if
            // every copy at the page boundary fails.
            if !self.continuation
                && oldest < through
                && oldest >= recent
                && groups
                    .get(&oldest)
                    .is_none_or(|group| group.len() < PER_DAY + super::MAX_EXTRA_ATTEMPTS)
            {
                if let Some(group) = groups.remove(&oldest) {
                    batch.defer(group[0].0, oldest);
                }
                supplement = Some(oldest);
            }
        }

        if !self.continuation {
            let covered = (0..HISTORY_DAYS)
                .map(|days| through.saturating_sub(Duration::days(days)))
                .filter(|date| *date >= self.from && (!another_page || *date > oldest));
            sample.complete_days.extend(covered);
            sample.exhausted_days = sample
                .complete_days
                .difference(&deferred_days)
                .copied()
                .collect();
            if another_page {
                deferred_days.insert(oldest);
            }
            sample
                .day_offsets
                .extend(deferred_days.into_iter().map(|day| (day, 0)));
            batch.sample = Some(sample);
        }

        Plan {
            groups,
            targets,
            supplement,
            batch,
        }
    }

    fn confirm_dense_arrivals(
        &self,
        page: &Page,
        day: Date,
        older_count: usize,
        batch: &mut ArrivalBatch,
    ) {
        let Some(sample) = &mut batch.sample else {
            return;
        };

        // Subtract adjacent inclusive ranges only after both requests
        // succeeded. Growth elsewhere in the week says nothing about this day.
        let Some(count) = page.meta.count.checked_sub(older_count) else {
            return;
        };
        sample.daily_counts.push((day, count));

        let Some((_, old)) = self
            .previous_sample
            .daily_counts
            .iter()
            .find(|(date, _)| *date == day)
        else {
            return;
        };
        if count <= *old || self.checkpoint.is_none() {
            return;
        }

        // A date-only sort can expose old works at the tail. Require a
        // previously sampled work below an insertion and limit it to the growth.
        let previous = &self.previous_sample;
        let Some(anchor) = page.results.iter().rposition(|work| {
            work.publication_date() == Some(day)
                && work.key().is_some_and(|key| previous.ids.contains(key))
        }) else {
            return;
        };

        let mut additions: Vec<_> = page.results[..anchor]
            .iter()
            .filter_map(|work| {
                let key = work.key()?;
                if work.publication_date() != Some(day) || !sample.ids.contains(key) {
                    return None;
                }

                let already_verified =
                    self.known.contains(key) && !previous.unconfirmed.contains_key(key);
                if previous.ids.contains(key) || already_verified {
                    return None;
                }

                Some((key.to_owned(), day))
            })
            .collect();

        // Prefer identities first seen on this retry to earlier provisional
        // results. Within one observation the provider's order proves nothing.
        // Never divide a tied group to make its size fit the net increase.
        let observation = |(key, _): &(String, Date)| {
            previous
                .unconfirmed
                .get(key)
                .copied()
                .map(std::cmp::Reverse)
        };
        additions.sort_by_key(observation);
        let mut remaining = count - old;
        for group in additions.chunk_by(|left, right| observation(left) == observation(right)) {
            if group.len() > remaining {
                break;
            }

            batch.arrivals.extend(group.iter().cloned());
            remaining -= group.len();
        }
    }
}

impl Scan<'_> {
    async fn inspect(
        &self,
        page: &Page,
        through: Date,
        start: usize,
    ) -> Result<ArrivalBatch, DiscoveryError> {
        let Plan {
            groups,
            targets,
            supplement,
            mut batch,
        } = self.request.plan(page, through, start);

        // Narrow the range only when a busy day hides another recent date.
        // Keep opening available PDFs while the shared metadata budget waits.
        let missing = async {
            let Some(before) = supplement else {
                return Ok(None);
            };
            let page = self
                .shared
                .load_page(self.request.range_url(before, 0))
                .await?;
            let older = Box::pin(self.inspect(&page, before, 0)).await?;
            Ok::<_, DiscoveryError>(Some(older))
        };

        let checks = groups.into_iter().rev().map(|(day, works)| {
            let target = if self.request.continuation {
                LOAD_LIMIT
            } else {
                targets.get(&day).copied().unwrap_or(PER_DAY)
            };
            self.check_group(works, target, &batch.arrivals)
        });
        let (results, older) = join(join_all(checks), missing).await;
        for result in results {
            if let Some((offset, date)) = result.remaining {
                batch.defer(offset, date);
                if let Some(sample) = &mut batch.sample {
                    sample.exhausted_days.remove(&date);
                    if !sample.day_offsets.iter().any(|(day, _)| *day == date) {
                        sample.day_offsets.push((date, 0));
                    }
                }
            }
            batch.papers.extend(result.papers);
            batch.failed.extend(result.failed);
        }

        let older = older?;
        if through == self.request.from {
            self.request
                .confirm_dense_arrivals(page, through, 0, &mut batch);
        } else if supplement == through.previous_day()
            && let Some(extra) = older.as_ref().and_then(|batch| batch.sample.as_ref())
        {
            self.request
                .confirm_dense_arrivals(page, through, extra.count, &mut batch);
        }

        if let Some(older) = older {
            batch.papers.extend(older.papers);
            batch.failed.extend(older.failed);
            batch.matched_known.extend(older.matched_known);
            batch.arrivals.extend(older.arrivals);
            if let (Some(sample), Some(extra)) = (&mut batch.sample, older.sample) {
                // A narrowed response replaces the cut-off boundary day.
                sample
                    .day_offsets
                    .retain(|(day, _)| Some(*day) > supplement);
                sample.day_offsets.extend(extra.day_offsets);
                sample.daily_counts.extend(extra.daily_counts);
                sample.ids.extend(extra.ids);
                sample.complete_days.extend(extra.complete_days);
                sample.exhausted_days.extend(extra.exhausted_days);
            }
        }

        let available = page.meta.count.saturating_sub(start - start % PAGE_SIZE);
        if page.results.len() < available.min(PAGE_SIZE) {
            return Err("Incomplete OpenAlex page.".into());
        }
        Ok(batch)
    }

    async fn check_group(
        &self,
        works: Candidates<'_>,
        target: usize,
        arrivals: &BTreeMap<String, Date>,
    ) -> Verified {
        let candidates = works.iter().map(|(_, work)| *work);
        let mut result = Verified::default();
        let checked = self
            .shared
            .verify_batch(candidates, target, Some(&self.slots), |paper| {
                // Repeat successes in the final transaction so a failed interim
                // write cannot advance the cursor past a missing paper.
                let key = paper.id.work_id();
                let mut progress = ArrivalBatch {
                    papers: vec![paper.clone()],
                    partial: true,
                    ..ArrivalBatch::default()
                };
                if let Some(date) = arrivals.get(key) {
                    progress.arrivals.insert(key.to_owned(), *date);
                }
                result.papers.push(paper);
                let _ = self.outgoing.send(ArrivalCompletion {
                    generation: self.request.generation,
                    result: Ok(progress),
                });
            })
            .await;

        for (_, work) in &works[..checked] {
            let key = work.key().expect("planned work");
            if !result.papers.iter().any(|paper| paper.id.work_id() == key) {
                result.failed.insert(
                    key.to_owned(),
                    work.publication_date().expect("planned date"),
                );
            }
        }
        if let Some((offset, work)) = works.get(checked) {
            result.remaining = Some((*offset, work.publication_date().expect("planned date")));
        }

        result
    }
}

#[derive(Default)]
struct Verified {
    papers: Vec<Paper>,
    failed: BTreeMap<String, Date>,
    remaining: Option<(usize, Date)>,
}

impl ArrivalBatch {
    fn defer(&mut self, offset: usize, date: Date) {
        self.next = Some(self.next.map_or(offset, |previous| previous.min(offset)));
        self.remaining_through = self.remaining_through.max(Some(date));
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, rc::Rc};

    use serde_json::json;
    use time::Month;

    use super::*;
    use crate::{
        openalex::{Quota, Shared},
        paper::PaperId,
        pdf::PdfCache,
    };

    fn request() -> ArrivalRequest {
        ArrivalRequest {
            generation: 17,
            continuation: false,
            previous_sample: Sample::default(),
            checkpoint: None,
            filter: OpenAlexFilter::Field("17"),
            from: Date::from_calendar_date(2026, Month::December, 10).unwrap(),
            through: Date::from_calendar_date(2026, Month::December, 17).unwrap(),
            start: 0,
            known: HashSet::from(["W1".into()]),
        }
    }

    fn page(rows: &[(&str, Date)], count: usize) -> Page {
        let results: Vec<_> = rows
            .iter()
            .map(|(key, date)| {
                json!({
                    "id": format!("https://openalex.org/{key}"),
                    "language": "en",
                    "publication_date": date.to_string(),
                    "has_content": {"pdf": true},
                    "locations": [{
                        "is_oa": true,
                        "pdf_url": "https://example.org/paper.pdf"
                    }]
                })
            })
            .collect();

        serde_json::from_value(json!({
            "meta": {"count": count},
            "results": results
        }))
        .unwrap()
    }

    #[test]
    fn refreshing_a_range_invalidates_its_scoped_pages_only() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().to_owned());
        let shared = Rc::new(Shared::new(cache, reqwest::Client::new(), Quota::default()));
        let mut worker = Worker::new(shared);
        let mut check = request();
        let today = check.through;
        let first = check.window_url(today, today, 0);
        let second = check.window_url(today, today, PAGE_SIZE);
        let subject = check.filter;
        check.filter = OpenAlexFilter::Field("27");
        let other = check.url();

        for url in [&first, &second, &other] {
            worker.pages.put(url.clone(), page(&[], PAGE_SIZE + 1));
        }
        worker.invalidate_subject(subject);
        assert!(!worker.pages.contains(&first));
        assert!(!worker.pages.contains(&second));
        assert!(worker.pages.contains(&other));
    }

    #[test]
    fn topping_up_an_older_sample_keeps_reserves_for_failed_retries() {
        let mut check = request();
        let today = check.through;
        let keys: Vec<_> = (1..=10).map(|index| format!("W{index}")).collect();
        let rows: Vec<_> = keys.iter().map(|key| (key.as_str(), today)).collect();
        let data = page(&rows, rows.len());
        check.known.insert("W2".into());
        check.previous_sample.ids.extend(keys.iter().cloned());
        check
            .previous_sample
            .failed
            .extend(keys[2..5].iter().cloned());

        let plan = check.plan(&data, today, 0);
        assert_eq!(plan.targets[&today], PER_DAY - check.known.len());
        assert_eq!(plan.groups[&today].len(), rows.len() - check.known.len());
        assert!(plan.batch.arrivals.is_empty());
    }

    #[test]
    fn truncated_day_reordering_and_pre_sample_profiles_do_not_create_unread() {
        let mut check = request();
        let today = check.through;
        check.checkpoint = Some(today);
        let rows = [("W101", today), ("W1", today), ("W9", today)];
        let dense = page(&rows, 500);

        let legacy = check.plan(&dense, today, 0);
        assert!(legacy.batch.arrivals.is_empty());

        check.previous_sample = Sample {
            ids: ["W1".into(), "W9".into()].into(),
            from: Some(check.from),
            count: 500,
            daily_counts: vec![(today, 420)],
            ..Sample::default()
        };
        let reordered = check.plan(&dense, today, 0);
        assert!(reordered.batch.arrivals.is_empty());
        assert_eq!(reordered.groups[&today].len(), 2);
        assert_eq!(reordered.batch.next, Some(PAGE_SIZE));

        let changed = page(&rows, 501);
        let mut unrelated = check.plan(&changed, today, 0).batch;
        assert!(unrelated.arrivals.is_empty());
        check.confirm_dense_arrivals(&changed, today, 81, &mut unrelated);
        assert!(unrelated.arrivals.is_empty());

        let mut increased = check.plan(&changed, today, 0).batch;
        check.confirm_dense_arrivals(&changed, today, 80, &mut increased);
        assert_eq!(increased.arrivals.get("W101"), Some(&today));
        assert!(!increased.arrivals.contains_key("W9"));
    }

    #[test]
    fn equally_novel_works_are_not_marked_unread_by_provider_order() {
        let mut check = request();
        let today = check.through;
        check.checkpoint = Some(today);
        check.previous_sample = Sample {
            ids: ["W1".into()].into(),
            daily_counts: vec![(today, 420)],
            ..Sample::default()
        };

        for (first, second) in [("W110", "W7777"), ("W7777", "W110")] {
            let rows = [(first, today), (second, today), ("W1", today)];
            let changed = page(&rows, 501);
            let mut batch = check.plan(&changed, today, 0).batch;
            check.confirm_dense_arrivals(&changed, today, 80, &mut batch);
            assert!(batch.arrivals.is_empty());
        }
    }

    #[test]
    fn a_new_insertion_on_retry_precedes_a_reordered_work_from_the_failed_attempt() {
        let mut check = request();
        let today = check.through;
        check.checkpoint = Some(today);
        check.previous_sample = Sample {
            ids: ["W1".into()].into(),
            unconfirmed: [("W102".into(), time::OffsetDateTime::UNIX_EPOCH)].into(),
            daily_counts: vec![(today, 420)],
            ..Sample::default()
        };
        check.known.insert("W102".into());

        let rows = [("W102", today), ("W9998", today), ("W1", today)];
        let retry = page(&rows, 502);
        let mut batch = check.plan(&retry, today, 0).batch;
        check.confirm_dense_arrivals(&retry, today, 81, &mut batch);

        assert_eq!(batch.arrivals, [("W9998".into(), today)].into());
    }

    #[test]
    fn complete_older_days_detect_late_additions_and_failed_pdfs_can_recover() {
        let mut check = request();
        let today = check.through;
        let oldest = today - Duration::days(HISTORY_DAYS - 1);
        check.from = oldest;

        let first = page(&[("W2", today), ("W3", oldest)], 2);
        let plan = check.plan(&first, today, 0);
        let mut previous = plan.batch.sample.unwrap();
        assert!(previous.complete_days.contains(&oldest));

        previous.failed.insert("W2".into());
        check.previous_sample = previous;
        check.checkpoint = Some(today);

        let changed = page(&[("W2", today), ("W3", oldest), ("W4", oldest)], 3);
        let retry = check.plan(&changed, today, 0);
        assert_eq!(retry.groups[&today][0].1.key(), Some("W2"));
        assert_eq!(retry.batch.arrivals, [("W4".into(), oldest)].into());
        assert_eq!(retry.batch.next, Some(1));
    }

    #[test]
    fn a_busy_head_leaves_a_full_sample_for_the_boundary_day() {
        let check = request();
        let today = check.through;
        let yesterday = today.previous_day().unwrap();
        let dense = page(&[("W2", today), ("W3", yesterday), ("W4", yesterday)], 500);
        let plan = check.plan(&dense, today, 0);

        assert_eq!(plan.supplement, Some(yesterday));
        assert!(!plan.groups.contains_key(&yesterday));
        assert_eq!(plan.batch.next, Some(1));
        assert_eq!(plan.groups[&today].len(), 1);
    }

    #[test]
    fn cancelling_either_queue_preserves_the_other_completion() {
        use crate::{
            discovery::{Query, Request, Route},
            openalex::{API_TIMEOUT, Client, RATE_LIMIT},
        };

        let directory = tempfile::tempdir().unwrap();
        let client = Client::start(PdfCache::new(directory.path().to_owned())).unwrap();
        client.quota.observe(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            &Default::default(),
            0,
        );

        client.submit_arrivals(request()).unwrap();
        client.cancel();
        let batch = client.batches.recv_timeout(API_TIMEOUT).unwrap();
        assert_eq!(batch.generation, request().generation);
        assert_eq!(
            batch.result.unwrap_err(),
            DiscoveryError::Failed(RATE_LIMIT.into())
        );

        let browse = Request {
            generation: 21,
            query: Query::new(Route::OpenAlex(None), "botany"),
        };
        client.submit(browse).unwrap();
        client.cancel_arrivals();
        let result = client.completions.recv_timeout(API_TIMEOUT).unwrap();
        assert_eq!(result.generation, 21);
        assert_eq!(
            result.result.unwrap_err(),
            DiscoveryError::Failed(RATE_LIMIT.into())
        );
    }

    #[test]
    fn resume_uses_only_public_date_filters_and_a_numbered_page() {
        let mut request = request();
        request.start = PAGE_SIZE + 1;
        let url = request.url();
        let params: HashMap<_, _> = url.query_pairs().collect();

        assert_eq!(params["page"], "2");
        assert_eq!(params["per_page"], PAGE_SIZE.to_string());
        assert_eq!(params["sort"], "publication_date:desc");
        assert_eq!(
            params["filter"],
            concat!(
                "language:en,has_pdf_url:true,has_content.pdf:true,",
                "to_publication_date:2026-12-17,from_publication_date:2026-12-10,",
                "primary_topic.field.id:17"
            )
        );
        assert!(!params.contains_key("search"));
        assert!(!params.contains_key("api_key"));
    }

    #[test]
    fn overlap_reuses_exact_editions_and_resumes_without_metadata_or_publisher_requests() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().to_owned());
        let shared = Rc::new(Shared::new(cache, reqwest::Client::new(), Quota::default()));
        let mut worker = Worker::new(shared.clone());
        let mut request = request();
        request.start = 1;
        request.continuation = true;

        let url = "https://example.org/paper.pdf";
        let bytes = include_bytes!("../../tests/fixtures/pixel-smoke.pdf");
        let digest = blake3::hash(bytes).to_hex();
        let mut results = Vec::new();
        for key in [
            "W1", "W1", "W1", "W2", "W2", "W3", "W4", "W5", "W6", "W7", "W8", "W9",
        ] {
            results.push(json!({
                "id": format!("https://openalex.org/{key}"),
                "language": "en",
                "publication_date": "2026-12-10",
                "has_content": {"pdf": true},
                "locations": [{"is_oa": true, "pdf_url": url}]
            }));

            let id = PaperId::openalex(key, &digest).unwrap();
            std::fs::write(shared.cache.cached_path(&id).unwrap(), bytes).unwrap();
            *shared.edition(key).blocking_lock() = Some((id, url.parse().unwrap()));
        }

        results.last_mut().unwrap()["publication_date"] = json!("2026-12-18");
        let page = serde_json::from_value(json!({
            "meta": {"count": results.len()},
            "results": results
        }))
        .unwrap();
        worker.pages.put(request.url(), page);

        // No I/O or timer driver. Any attempted transfer fails this test.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (send, receive) = mpsc::channel();
        let batch = runtime
            .block_on(worker.arrivals(request.clone(), &send))
            .unwrap();
        let streamed: Vec<_> = receive
            .try_iter()
            .map(|item| item.result.unwrap())
            .collect();
        assert_eq!(streamed.len(), LOAD_LIMIT);
        assert!(
            streamed
                .iter()
                .all(|item| item.partial && item.papers.len() == 1)
        );
        assert_eq!(batch.matched_known, ["W1"]);
        assert_eq!(batch.papers.len(), LOAD_LIMIT);
        let works: HashSet<_> = batch
            .papers
            .iter()
            .map(|paper| paper.id.work_id())
            .collect();
        assert_eq!(works, HashSet::from(["W2", "W3", "W4", "W5", "W6", "W7"]));

        request.start = batch.next.unwrap();
        let last = runtime.block_on(worker.arrivals(request, &send)).unwrap();
        assert_eq!(receive.try_iter().count(), 1);
        assert_eq!(last.papers.len(), 1);
        assert_eq!(last.papers[0].id.work_id(), "W8");
        assert_eq!(last.next, None);
    }
}
