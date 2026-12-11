use std::{collections::HashSet, fs, path::Path, sync::mpsc::Sender};

use ratatui::{Terminal, backend::TestBackend};

use super::*;
use crate::workspace::{
    discovery::view::draw_preview_thumbnail,
    pdf_loading::{PdfLoading, Surface},
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/pixel-smoke.pdf"
);
const FIXTURE_ROWS: usize = 24;
const FIXTURE_WORK_TIME: Duration = Duration::from_millis(150);
const CLOCK_STEP: Duration = Duration::from_millis(5);
const BASELINE_SETTLE: Duration = Duration::from_millis(220);
const DEFAULT_LIST: ResultList = ResultList::Browse(1);

fn paper(row: usize) -> Paper {
    Paper {
        id: PaperId::new(format!("2501.{row:05}"), NonZeroU32::MIN),
        title: format!("Fixture paper {row}"),
        authors: Vec::new(),
        summary: String::new(),
        categories: Vec::new(),
        pdf_url: "offline fixture".into(),
        published_at: None,
    }
}

struct Attempt {
    paper: PaperId,
    download: bool,
    speculative: bool,
}

struct Worker {
    key: Key,
    sender: Sender<io::Result<Outcome>>,
    cancelled: Arc<AtomicBool>,
    access: Access,
    finishes: Instant,
}

struct Fixture {
    preview: Preview,
    papers: Vec<Paper>,
    now: Instant,
    workers: Vec<Worker>,
    attempts: Vec<Attempt>,
    remote: bool,
    reject_downloads: bool,
}

impl Fixture {
    fn new(remote: bool) -> Self {
        Self {
            preview: Preview::default(),
            papers: (0..FIXTURE_ROWS).map(paper).collect(),
            now: Instant::now(),
            workers: Vec::new(),
            attempts: Vec::new(),
            remote,
            reject_downloads: false,
        }
    }

    fn select(&mut self, row: usize, list: ResultList, ahead: Option<usize>) -> bool {
        self.preview.requests.clear();
        let key = self
            .preview
            .select(&self.papers[row], DETAILS_THUMBNAIL_BOUNDS, self.now);
        if let Some(ahead) = ahead {
            self.preview.plan_neighbors(
                list,
                row,
                self.papers[..row].iter().rev(),
                self.papers[row + 1..].iter(),
                ahead,
            );
        }

        let cached = self.preview.cached_key(&key).cloned();
        if let Some(cached) = cached {
            self.preview.cached.get(&cached);
            return true;
        }

        false
    }

    fn schedule(&mut self) {
        let demand = self
            .preview
            .selected
            .as_ref()
            .map(|selection| &selection.key.paper)
            .cloned();
        self.preview.schedule(self.now, |request, access| {
            let key = request.key.clone();
            let (sender, result) = mpsc::channel();
            let cancelled = Arc::new(AtomicBool::new(false));
            let download = matches!(access, Access::Download);
            let work_time = if self.remote && !download {
                CLOCK_STEP
            } else {
                FIXTURE_WORK_TIME
            };

            self.attempts.push(Attempt {
                paper: key.paper.clone(),
                download,
                speculative: demand.as_ref() != Some(&key.paper),
            });
            self.workers.push(Worker {
                key: key.clone(),
                sender,
                cancelled: Arc::clone(&cancelled),
                access,
                finishes: self.now + work_time,
            });

            Ok(Job {
                key,
                result,
                cancelled,
                worker: None,
            })
        });
    }

    fn advance(&mut self, duration: Duration, settle: Duration) {
        let until = self.now + duration;
        while self.now < until {
            if self
                .preview
                .selected
                .as_ref()
                .is_none_or(|selection| self.now - selection.since >= settle)
            {
                self.schedule();
            } else {
                for job in &self.preview.jobs {
                    let selected = self.preview.selected.as_ref().unwrap();
                    if job.key.paper != selected.key.paper {
                        job.cancel();
                    }
                }
            }

            self.now += CLOCK_STEP;
            self.finish_workers();
            self.preview.poll(self.now);
        }
    }

    fn finish_workers(&mut self) {
        self.workers.retain(|worker| {
            if worker.cancelled.load(Ordering::Relaxed) {
                return false;
            }
            if worker.finishes > self.now {
                return true;
            }

            let output = if !self.remote {
                Ok(Outcome::Ready(render_fixture(worker.key.bounds)))
            } else if matches!(worker.access, Access::LocalOnly) {
                Ok(Outcome::NeedsDownload)
            } else if self.reject_downloads {
                Err(io::Error::other("fixture request failed"))
            } else {
                Ok(Outcome::Ready(render_fixture(worker.key.bounds)))
            };

            worker.sender.send(output).unwrap();
            false
        });
    }

    fn downloads(&self) -> impl Iterator<Item = &Attempt> {
        self.attempts.iter().filter(|attempt| attempt.download)
    }
}

fn render_fixture(bounds: Size) -> Vec<Thumbnail> {
    ThumbnailRenderer::default()
        .render_sizes(
            Path::new(FIXTURE),
            None,
            [bounds, COMPACT_THUMBNAIL_BOUNDS, DETAILS_THUMBNAIL_BOUNDS],
            &AtomicBool::new(false),
        )
        .unwrap()
}

#[test]
fn selection_promotes_a_running_preload_and_reversing_prefers_the_new_direction() {
    let mut fixture = Fixture::new(false);
    fixture.select(5, DEFAULT_LIST, Some(LOOKAHEAD));
    fixture.schedule();

    let into_view = fixture.papers[6].id.clone();
    fixture.select(6, DEFAULT_LIST, Some(LOOKAHEAD));
    fixture.schedule();
    let promoted = fixture
        .preview
        .jobs
        .iter()
        .find(|job| job.key.paper == into_view)
        .unwrap();
    assert!(!promoted.is_cancelled());
    assert_eq!(
        fixture
            .attempts
            .iter()
            .filter(|attempt| attempt.paper == into_view)
            .count(),
        1
    );

    fixture.select(5, DEFAULT_LIST, Some(LOOKAHEAD));
    let request_order: Vec<_> = fixture
        .preview
        .requests
        .iter()
        .map(|request| &request.key.paper)
        .collect();
    assert_eq!(
        request_order,
        [5, 4, 3, 6].map(|row| &fixture.papers[row].id)
    );

    fixture.select(4, ResultList::Inbox(1), Some(LOOKAHEAD));
    let first_neighbor = &fixture.preview.requests[1].key.paper;
    assert_eq!(first_neighbor, &fixture.papers[5].id);
}

#[test]
fn changing_scope_cancels_old_work_and_hidden_frames_start_nothing() {
    let mut fixture = Fixture::new(false);
    fixture.select(0, DEFAULT_LIST, Some(LOOKAHEAD));
    fixture.schedule();
    assert_eq!(fixture.workers.len(), MAX_JOBS);

    fixture.select(10, ResultList::Browse(2), Some(LOOKAHEAD));
    fixture.schedule();
    assert!(fixture.preview.jobs.iter().all(Job::is_cancelled));
    assert_eq!(fixture.workers.len(), MAX_JOBS);

    let stale = &fixture.workers[0];
    stale
        .sender
        .send(Ok(Outcome::Ready(render_fixture(stale.key.bounds))))
        .unwrap();
    let stale_key = stale.key.clone();
    fixture.preview.poll(fixture.now);
    assert!(fixture.preview.cached_key(&stale_key).is_none());

    fixture.advance(CLOCK_STEP, Duration::ZERO);
    assert_eq!(fixture.attempts[MAX_JOBS].paper, fixture.papers[10].id);
    assert!(!fixture.attempts[MAX_JOBS].speculative);

    fixture.preview.requests.clear();
    let started = fixture.attempts.len();
    fixture.advance(FIXTURE_WORK_TIME, Duration::ZERO);
    assert_eq!(fixture.attempts.len(), started);
    assert!(fixture.preview.jobs.is_empty());

    fixture.select(10, ResultList::Inbox(1), None);
    fixture.advance(FIXTURE_WORK_TIME, Duration::ZERO);
    assert_eq!(fixture.attempts.len(), started + 1);
    assert!(fixture.select(10, ResultList::Inbox(1), None));
}

#[test]
fn shutdown_cancels_all_workers_and_waits_for_their_temporary_files_to_close() {
    const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
    const CLEANUP_TIME: Duration = Duration::from_millis(50);

    let directory = tempfile::tempdir().unwrap();
    let mut preview = Preview::default();
    let first = Arc::new(AtomicBool::new(false));
    let second = Arc::new(AtomicBool::new(false));
    let cleanup_completed = Arc::new(AtomicBool::new(true));
    let mut paths = Vec::new();

    for (row, cancelled) in [&first, &second].into_iter().enumerate() {
        let file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        paths.push(file.path().to_owned());

        let first = Arc::clone(&first);
        let second = Arc::clone(&second);
        let cleanup_completed = Arc::clone(&cleanup_completed);
        let (sender, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + CLEANUP_TIMEOUT;
            while !first.load(Ordering::Relaxed) || !second.load(Ordering::Relaxed) {
                if Instant::now() >= deadline {
                    cleanup_completed.store(false, Ordering::Relaxed);
                    break;
                }
                thread::park_timeout(CLOCK_STEP);
            }

            thread::park_timeout(CLEANUP_TIME);
            drop(file);
            drop(sender);
        });

        preview.jobs.push(Job {
            key: Request::new(&paper(row), DETAILS_THUMBNAIL_BOUNDS).key,
            result,
            cancelled: Arc::clone(cancelled),
            worker: Some(worker),
        });
    }

    preview.shutdown(&mut io::sink()).unwrap();

    assert!(cleanup_completed.load(Ordering::Relaxed));
    assert!(paths.iter().all(|path| !path.exists()));
}

#[test]
fn a_fast_remote_skim_starts_no_downloads_until_selection_settles() {
    let mut fixture = Fixture::new(true);
    for row in (0..12).chain((3..=10).rev()) {
        fixture.select(row, DEFAULT_LIST, Some(LOOKAHEAD));
        fixture.advance(Duration::from_millis(45), Duration::ZERO);
    }

    assert_eq!(fixture.downloads().count(), 0);
    fixture.advance(REMOTE_DEMAND_DELAY, Duration::ZERO);
    let demand: Vec<_> = fixture.downloads().collect();
    assert_eq!(demand.len(), 1);
    assert_eq!(demand[0].paper, fixture.papers[3].id);
    assert!(!demand[0].speculative);

    fixture.advance(REMOTE_PRELOAD_DELAY, Duration::ZERO);
    let speculative: Vec<_> = fixture
        .downloads()
        .filter(|attempt| attempt.speculative)
        .collect();
    assert_eq!(speculative.len(), SPECULATIVE_JOBS);
    assert_eq!(speculative[0].paper, fixture.papers[2].id);
    assert_eq!(speculative[1].paper, fixture.papers[1].id);

    let mut fixture = Fixture::new(true);
    for row in 0..12 {
        fixture.select(row, DEFAULT_LIST, Some(LOOKAHEAD));
        fixture.advance(Duration::from_millis(100), Duration::ZERO);
    }

    assert!(fixture.downloads().next().is_some());
    assert!(fixture.downloads().all(|attempt| !attempt.speculative));
}

#[test]
fn failed_preloads_back_off_across_lists_and_allow_a_demand_retry() {
    let mut fixture = Fixture::new(true);
    fixture.reject_downloads = true;
    let dwell = REMOTE_PRELOAD_DELAY + FIXTURE_WORK_TIME + CLOCK_STEP;
    fixture.select(0, DEFAULT_LIST, Some(LOOKAHEAD));
    fixture.advance(dwell, Duration::ZERO);

    fixture.preview.requests.clear();
    fixture.advance(CLOCK_STEP, Duration::ZERO);
    fixture.select(0, ResultList::Inbox(1), Some(LOOKAHEAD));
    fixture.advance(dwell, Duration::ZERO);
    let neighbor = fixture.papers[1].id.clone();
    assert_eq!(
        fixture
            .downloads()
            .filter(|attempt| attempt.paper == neighbor)
            .count(),
        1
    );

    fixture.reject_downloads = false;
    fixture.select(1, ResultList::Inbox(1), Some(LOOKAHEAD));
    fixture.advance(dwell, Duration::ZERO);
    assert!(fixture.select(1, ResultList::Inbox(1), Some(LOOKAHEAD)));
    assert_eq!(
        fixture
            .downloads()
            .filter(|attempt| attempt.paper == neighbor)
            .count(),
        2
    );
}

#[test]
fn local_workers_render_both_sizes_for_the_exact_edition() {
    let directory = tempfile::tempdir().unwrap();
    let cache = PdfCache::new(directory.path().to_owned());
    let original = paper(1);
    let mut revision = original.clone();
    let second_edition = NonZeroU32::MIN.saturating_add(1);
    revision.id = PaperId::new(original.id.arxiv_id(), second_edition);

    fs::copy(FIXTURE, cache.cached_path(&original.id).unwrap()).unwrap();
    let renderer = ThumbnailRenderer::default();
    let cancelled = AtomicBool::new(false);
    let load = |paper: &Paper| {
        load_thumbnail(
            &cache,
            &renderer,
            Request::new(paper, COMPACT_THUMBNAIL_BOUNDS).key,
            &paper.pdf_url,
            Access::LocalOnly,
            &cancelled,
        )
        .unwrap()
    };

    assert!(matches!(load(&revision), Outcome::NeedsDownload));
    let Outcome::Ready(thumbnails) = load(&original) else {
        panic!("the local fixture must produce a rendered cover");
    };
    let mut preview = Preview::default();
    preview.cache(
        Request::new(&original, COMPACT_THUMBNAIL_BOUNDS).key,
        thumbnails,
    );
    assert!(
        preview
            .cached_key(&Request::new(&original, DETAILS_THUMBNAIL_BOUNDS).key)
            .is_some()
    );
    assert!(
        preview
            .cached_key(&Request::new(&revision, DETAILS_THUMBNAIL_BOUNDS).key)
            .is_none()
    );

    let smaller = Size::new(2, 2);
    assert!(
        preview
            .cached_key(&Request::new(&original, smaller).key)
            .is_none()
    );
}

#[test]
fn a_warm_cover_draws_immediately_and_a_miss_clears_it_before_showing_feedback() {
    let directory = tempfile::tempdir().unwrap();
    let mut preview = Preview::with_cache(PdfCache::new(directory.path().to_owned()));
    let warm = paper(0);
    let cold = paper(1);
    let loading = PdfLoading::default();
    let bounds = Size::new(24, 14);
    let mut terminal = Terminal::new(TestBackend::new(bounds.width, bounds.height + 1)).unwrap();
    preview.cache(Request::new(&warm, bounds).key, render_fixture(bounds));

    let mut render = |paper, now| {
        preview.begin_frame();
        loading.begin_frame(now);
        terminal
            .draw(|frame| {
                let image = Rect::new(0, 0, bounds.width, bounds.height);
                let caption = Rect::new(0, bounds.height, bounds.width, 1);
                draw_preview_thumbnail(
                    frame,
                    [image, caption],
                    paper,
                    &mut preview,
                    &loading,
                    Surface::Discover,
                );
            })
            .unwrap();
        loading.end_frame();
        terminal.backend().to_string()
    };

    let now = Instant::now();
    let ready = render(&warm, now);
    assert!(ready.contains("PDF page 1"));
    assert!(ready.contains(['▀', '▄']));

    let pending = render(&cold, now);
    assert!(!pending.contains("Loading preview"));
    assert!(!pending.contains("PDF page 1"));
    assert!(!pending.contains(['▀', '▄']));

    let after_feedback_delay = now + Duration::from_millis(250);
    let slow = render(&cold, after_feedback_delay);
    assert!(slow.contains("Loading preview"));
    assert!(!slow.contains(['▀', '▄']));
}

fn skim_fixture(ahead: Option<usize>) -> (usize, usize, usize) {
    // A pause to read, quick j/k bursts, a jump to a different result and a return.
    let trace = [
        (0, 500),
        (1, 110),
        (2, 110),
        (3, 110),
        (4, 110),
        (5, 320),
        (4, 90),
        (3, 90),
        (4, 90),
        (5, 460),
        (6, 100),
        (7, 100),
        (16, 450),
        (17, 90),
        (18, 90),
        (17, 90),
        (2, 480),
        (3, 100),
        (4, 100),
        (5, 100),
    ];
    let mut fixture = Fixture::new(false);
    let mut ready = 0;
    let mut selected = HashSet::new();
    let settle = if ahead.is_some() {
        Duration::ZERO
    } else {
        BASELINE_SETTLE
    };

    for (row, milliseconds) in trace {
        ready += usize::from(fixture.select(row, DEFAULT_LIST, ahead));
        fixture.advance(Duration::from_millis(milliseconds), settle);
        selected.insert(fixture.papers[row].id.clone());
    }

    let wasted = fixture
        .attempts
        .iter()
        .filter(|attempt| !selected.contains(&attempt.paper))
        .count();
    (ready, wasted, fixture.attempts.len())
}

#[test]
fn directional_lookahead_improves_ready_on_selection_on_a_local_fixture() {
    let baseline = skim_fixture(None);
    let one = skim_fixture(Some(1));
    let tuned = skim_fixture(Some(LOOKAHEAD));
    let three = skim_fixture(Some(3));
    eprintln!("local fixture (ready / 20, unused attempts, total attempts)");
    eprintln!(
        "baseline {baseline:?}; ahead 1 {one:?}; ahead {LOOKAHEAD} {tuned:?}; ahead 3 {three:?}"
    );

    assert!(tuned.0 > baseline.0);
    assert!(tuned.0 > one.0);
    assert_eq!(tuned.0, three.0);
    assert!(tuned.1 < three.1);
}
