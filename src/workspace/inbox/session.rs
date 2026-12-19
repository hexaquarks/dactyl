use std::{
    collections::{BTreeMap, VecDeque},
    io,
    path::Path,
    sync::mpsc,
    thread::{self, JoinHandle},
};

use time::{Duration, OffsetDateTime, UtcOffset};

use crate::{
    arxiv::{CoverageCompletion, CoverageRequest, CoverageResult},
    discovery::{ArrivalBatch, ArrivalCompletion, DiscoveryError, OpenAlexQuota},
    pdf::PdfCache,
    taxonomy::subscription_label,
    workspace::discovery::favorites::Membership,
};

use super::{
    EventId, Follow, InboxState, RefreshStatus,
    arrivals::{CHECKS_PER_VISIT, Check, Checks},
    store::InboxStore,
    view::{BROWSE_CURRENT, InboxView, Status},
};

const STALE_AFTER: Duration = Duration::minutes(15);

#[derive(Default)]
pub(in crate::workspace) struct Inbox {
    pub state: InboxState,
    pub view: InboxView,
    pub(super) arrivals: Checks,
    quota: Option<OpenAlexQuota>,
    worker: Option<Worker>,
    loading: bool,
    acknowledge_after_load: bool,
    refresh_pending: Option<bool>,
    refresh_after_pending: bool,
    imported: bool,
    // Last queued or completed activity for each subject in the current batch.
    batch: BTreeMap<String, OffsetDateTime>,
    outgoing: VecDeque<CoverageRequest>,
    canceled: VecDeque<CoverageRequest>,
    running: BTreeMap<String, CoverageRequest>,
    problems: BTreeMap<String, RefreshStatus>,
    write_failures: BTreeMap<String, String>,
    storage_error: Option<String>,
    retriable_edits: VecDeque<Edit>,
}

#[derive(Clone)]
enum Edit {
    Follow(String),
    Toggle(EventId),
    Remember(String),
    AcknowledgeArrivals(OffsetDateTime),
}

enum Work {
    Load,
    Refresh {
        at: OffsetDateTime,
        force: bool,
    },
    Edit(Edit),
    Arrivals(
        Check,
        Box<Result<ArrivalBatch, RefreshStatus>>,
        OffsetDateTime,
    ),
    Apply(CoverageCompletion, OffsetDateTime),
}

enum Reply {
    Loaded(io::Result<InboxState>),
    Refreshed {
        at: OffsetDateTime,
        force: bool,
        data: io::Result<(InboxState, bool)>,
    },
    Edited {
        edit: Edit,
        data: io::Result<(InboxState, ())>,
    },
    Progress {
        check: Check,
        data: io::Result<(InboxState, RefreshStatus)>,
    },
    Arrivals(io::Result<(InboxState, RefreshStatus)>),
    Applied {
        request: CoverageRequest,
        data: io::Result<(InboxState, RefreshStatus)>,
    },
}

impl Follow {
    fn new_publication_day(&self, subject: &str, at: OffsetDateTime) -> bool {
        self.failed_at.is_none()
            && self.checkpoint.is_some_and(|last| last.date() < at.date())
            && matches!(
                crate::taxonomy::subscription_route(subject),
                Some(crate::discovery::Route::OpenAlex(_))
            )
    }
}

impl Inbox {
    pub fn with_profile(library: &Path, cache: PdfCache) -> io::Result<Self> {
        let mut inbox = Self::default();
        let worker = Worker::start(InboxStore::new(library), cache)?;
        worker.submit(Work::Load)?;

        inbox.worker = Some(worker);
        inbox.loading = true;
        Ok(inbox)
    }

    pub fn refresh(&mut self, force: bool) {
        if let Some(pending_force) = self.refresh_pending {
            self.refresh_after_pending |= force && !pending_force;
            return;
        }
        if self.worker.is_none() {
            return;
        }

        if force {
            for edit in std::mem::take(&mut self.retriable_edits) {
                self.submit_edit(edit);
            }
        }

        let at = OffsetDateTime::now_utc();
        self.refresh_pending = self.submit(Work::Refresh { at, force }).then_some(force);
    }

    pub fn following_changed(&mut self, subject: String) {
        self.submit_edit(Edit::Follow(subject));
    }

    pub fn toggle_read(&mut self, id: EventId) {
        self.submit_edit(Edit::Toggle(id));
    }

    pub fn acknowledge_visible_arrivals(&mut self) {
        if self.loading {
            self.acknowledge_after_load = true;
            return;
        }

        // Capture the displayed snapshot before a queued refresh can replace it.
        if let Some(through) = self.state.latest_unseen_arrival() {
            self.submit_edit(Edit::AcknowledgeArrivals(through));
        }
    }

    fn submit_edit(&mut self, edit: Edit) {
        if !self.submit(Work::Edit(edit.clone())) {
            self.remember_edit(edit);
        }
    }

    fn submit(&mut self, work: Work) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };

        if let Err(error) = worker.submit(work) {
            self.storage_error = Some(error.to_string());
            return false;
        }

        true
    }

    pub fn take_request(&mut self) -> Option<CoverageRequest> {
        self.outgoing.pop_front()
    }

    pub fn take_cancellation(&mut self) -> Option<CoverageRequest> {
        self.canceled.pop_front()
    }

    pub fn finish(&mut self, completion: CoverageCompletion) -> bool {
        if !self.is_running(&completion.request) {
            return false;
        }

        if matches!(
            completion.result,
            CoverageResult::Complete(_) | CoverageResult::Announcements(_)
        ) {
            let request = completion.request.clone();
            let observed_at = OffsetDateTime::now_utc();

            if !self.submit(Work::Apply(completion, observed_at)) {
                self.fail_write(
                    &request,
                    "Inbox worker stopped before saving coverage".into(),
                );
            }
        } else {
            let CoverageCompletion { request, result } = completion;
            match result {
                CoverageResult::Limited { reason } => {
                    self.complete_request(&request, RefreshStatus::Limited(reason))
                }
                CoverageResult::Failed(reason) => {
                    self.complete_request(&request, RefreshStatus::Failed(reason))
                }
                CoverageResult::Offline(reason) => {
                    self.complete_request(&request, RefreshStatus::Offline(reason))
                }
                CoverageResult::Complete(_) | CoverageResult::Announcements(_) => {
                    unreachable!("coverage with papers is persisted in the worker")
                }
            }
        }

        true
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = self.view.roll_day(&self.state);
        while let Some(reply) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.replies.try_recv().ok())
        {
            self.apply_reply(reply);
            changed = true;
        }

        changed
    }

    fn apply_reply(&mut self, reply: Reply) {
        match reply {
            Reply::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(state) => self.start_with_state(state),
                    Err(error) => self.report_storage(error),
                }
            }
            Reply::Refreshed { at, force, data } => {
                self.refresh_pending = None;
                match data {
                    Ok((state, imported)) => {
                        self.imported |= imported;
                        self.replace_state(state);
                        self.queue_refresh(at, force);
                    }
                    Err(error) => self.report_storage(error),
                }
                if std::mem::take(&mut self.refresh_after_pending) {
                    self.refresh(true);
                }
            }
            Reply::Progress { check, data } => {
                self.apply_arrival_reply(check, data);
            }
            Reply::Arrivals(data) => {
                let check = self
                    .arrivals
                    .saving
                    .take()
                    .expect("one pending arrival commit");
                self.apply_arrival_reply(check, data);
            }
            Reply::Edited { edit, data } => self.finish_edit(edit, data),
            Reply::Applied { request, data } => match data {
                Ok((state, status)) => {
                    self.complete_request(&request, status);
                    self.replace_state(state);
                }
                Err(error) => {
                    self.fail_write(&request, format!("Could not save coverage. {error}"));
                }
            },
        }
    }

    fn apply_arrival_reply(&mut self, check: Check, data: io::Result<(InboxState, RefreshStatus)>) {
        match data {
            Ok((state, status)) => {
                if check.requested_more && status == RefreshStatus::Complete {
                    self.view.reveal_arrivals(&state, &self.state);
                }
                self.replace_state(state);
                if status != RefreshStatus::Stale {
                    self.record_result(&check.subject, status);
                }
            }
            Err(error) => {
                self.write_failures.insert(check.subject, error.to_string());
            }
        }
    }

    fn start_with_state(&mut self, state: InboxState) {
        self.replace_state(state);
        if std::mem::take(&mut self.acknowledge_after_load) {
            self.acknowledge_visible_arrivals();
        }

        let pending: Vec<_> = self
            .state
            .follows
            .iter()
            .filter(|(_, follow)| follow.checkpoint.is_none())
            .map(|(subject, _)| subject.clone())
            .collect();
        let now = OffsetDateTime::now_utc();
        for subject in pending {
            self.queue_subject(&subject, now);
        }
    }

    fn finish_edit(&mut self, edit: Edit, data: io::Result<(InboxState, ())>) {
        match data {
            Ok((state, ())) => {
                self.retriable_edits
                    .retain(|failed| !failed.is_superseded_by(&edit));
                if matches!(edit, Edit::Toggle(_)) {
                    self.view.after_read(&state);
                }
                self.replace_state(state);

                if let Edit::Follow(subject) = edit {
                    let now = OffsetDateTime::now_utc();
                    if let Some(check) = Check::new(&self.state, &subject, now, false) {
                        self.queue_arrival(check);
                    } else {
                        self.queue_subject(&subject, now);
                    }
                }
            }
            Err(error) => {
                self.remember_edit(edit);
                self.report_storage(error);
            }
        }
    }

    fn replace_state(&mut self, state: InboxState) {
        self.running.retain(|_, request| {
            let current = state.is_current(request);
            if !current {
                self.canceled.push_back(request.clone());
            }
            current
        });
        self.outgoing.retain(|request| state.is_current(request));

        // A replacement follow starts fresh even if it uses the same subject code.
        let previous = &self.state.follows;
        let same_follow = |subject: &str| {
            previous
                .get(subject)
                .zip(state.follows.get(subject))
                .is_some_and(|(old, new)| old.id == new.id)
        };
        self.batch.retain(|subject, _| same_follow(subject));
        self.problems.retain(|subject, _| same_follow(subject));
        self.write_failures
            .retain(|subject, _| same_follow(subject));

        for (subject, follow) in &state.follows {
            if follow.failed_at.is_none()
                && previous
                    .get(subject)
                    .is_some_and(|old| old.failed_at.is_some())
            {
                self.problems.remove(subject);
            }
            if follow.failed_at.is_some() {
                self.problems.entry(subject.clone()).or_insert_with(|| {
                    RefreshStatus::Failed("Previous OpenAlex check failed".into())
                });
            }
        }

        self.arrivals.retain_current(&state);
        self.view.checking = self
            .arrivals
            .running()
            .map(|job| job.subject.clone())
            .collect();
        self.state = state;
        self.view.update(&self.state);
        if self.retriable_edits.is_empty() {
            self.storage_error = None;
        }
    }

    fn queue_refresh(&mut self, at: OffsetDateTime, force: bool) {
        let subjects: Vec<_> = self
            .state
            .follows
            .iter()
            // A check can finish while the worker reloads settings for this refresh.
            .filter(|(subject, _)| self.batch.get(*subject).is_none_or(|last| *last < at))
            .filter(|(subject, follow)| {
                force
                    || follow.new_publication_day(subject, at)
                    || follow
                        .checkpoint
                        .max(follow.failed_at)
                        .is_none_or(|last| at - last >= STALE_AFTER)
            })
            .map(|(subject, _)| subject.clone())
            .collect();

        let mut arrivals = Vec::new();
        for subject in subjects {
            if let Some(check) = Check::new(&self.state, &subject, at, false) {
                if !self.arrivals.running().any(|job| job.subject == subject) {
                    arrivals.push(check);
                }
            } else {
                self.queue_subject(&subject, at);
            }
        }

        // Prefer unattempted subjects, even if every request in the last visit failed.
        arrivals.sort_by_key(|check| {
            let follow = &self.state.follows[&check.subject];
            follow.checkpoint.max(follow.failed_at)
        });
        let available = CHECKS_PER_VISIT.saturating_sub(self.arrivals.running().count());
        self.view.deferred.clear();
        for (index, check) in arrivals.into_iter().enumerate() {
            if index < available {
                self.queue_arrival(check);
            } else {
                self.view.deferred.insert(check.subject);
            }
        }
        self.view.update(&self.state);
    }

    fn queue_arrival(&mut self, check: Check) {
        if self
            .arrivals
            .running()
            .any(|job| job.subject == check.subject)
        {
            return;
        }

        if !self.checking() {
            self.batch.clear();
        }
        self.batch
            .insert(check.subject.clone(), OffsetDateTime::now_utc());
        self.view.checking.insert(check.subject.clone());
        self.arrivals.pending.push_back(check);
    }

    fn checking(&self) -> bool {
        !self.running.is_empty() || self.arrivals.running().next().is_some()
    }

    pub(super) fn load_more(&mut self, day: Option<time::Date>) {
        let paused = self.quota.is_some_and(|quota| quota.retry_in.is_some());
        if paused || self.arrivals.running().next().is_some() {
            return;
        }

        let target = self.view.fetch_target(&self.state, day);
        let Some((subject, date)) = target else {
            return;
        };

        let now = OffsetDateTime::now_utc();
        let check = if let Some(date) = date {
            Check::for_day(&self.state, &subject, now, date)
        } else {
            let more = !self.view.deferred.remove(&subject);
            Check::new(&self.state, &subject, now, more)
        };
        if let Some(mut check) = check {
            check.requested_more = true;
            self.queue_arrival(check);
            self.view.begin_fetch(&self.state, day);
        }
    }

    pub(super) fn finish_arrivals(&mut self, completion: ArrivalCompletion) -> bool {
        let partial = completion.result.as_ref().is_ok_and(|batch| batch.partial);
        let Some(check) = self.arrivals.finish(completion.generation, partial) else {
            return false;
        };

        let result = completion.result.map_err(|error| match error {
            DiscoveryError::Unavailable(reason) => RefreshStatus::Offline(reason),
            DiscoveryError::Failed(reason) => RefreshStatus::Failed(reason),
        });
        let work = Work::Arrivals(check.clone(), Box::new(result), OffsetDateTime::now_utc());
        if self.submit(work) && !partial {
            self.arrivals.saving = Some(check);
        }

        true
    }

    fn queue_subject(&mut self, subject: &str, at: OffsetDateTime) {
        if self.running.contains_key(subject) {
            return;
        }

        let Some(request) = self.state.refresh_request(subject, at) else {
            return;
        };

        if !self.checking() {
            self.batch.clear();
        }

        self.batch.insert(subject.to_owned(), at);
        self.running.insert(subject.to_owned(), request.clone());
        self.outgoing.push_back(request);
    }

    fn is_running(&self, request: &CoverageRequest) -> bool {
        self.running
            .get(request.subject())
            .is_some_and(|active| active.same_check(request))
    }

    fn finish_request(&mut self, request: &CoverageRequest) -> bool {
        if !self.is_running(request) {
            return false;
        }

        self.running.remove(request.subject());
        self.batch
            .insert(request.subject().to_owned(), OffsetDateTime::now_utc());
        true
    }

    fn fail_write(&mut self, request: &CoverageRequest, reason: String) {
        if self.finish_request(request) {
            self.write_failures
                .insert(request.subject().to_owned(), reason);
        }
    }

    fn complete_request(&mut self, request: &CoverageRequest, status: RefreshStatus) {
        if !self.finish_request(request) {
            return;
        }

        self.record_result(request.subject(), status);
    }

    fn record_result(&mut self, subject: &str, status: RefreshStatus) {
        match status {
            RefreshStatus::Complete | RefreshStatus::Stale => {
                self.problems.remove(subject);
                self.write_failures.remove(subject);
            }
            failure => {
                self.problems.insert(subject.to_owned(), failure);
            }
        }
    }

    fn remember_edit(&mut self, edit: Edit) {
        self.retriable_edits
            .retain(|failed| !failed.is_superseded_by(&edit));
        self.retriable_edits.push_back(edit);
    }

    fn report_storage(&mut self, error: io::Error) {
        self.storage_error = Some(format!("Inbox storage: {error}"));
    }

    pub(super) fn update_quota(&mut self, quota: OpenAlexQuota) -> bool {
        let previous = self.quota.replace(quota);
        let changed = previous.is_none_or(|old| {
            old.remaining != quota.remaining
                || old.estimated != quota.estimated
                || old.retry_in.map(retry_minutes) != quota.retry_in.map(retry_minutes)
        });

        let paused = quota.retry_in.is_some();
        if self.view.quota_paused != paused {
            self.view.quota_paused = paused;
            self.view.update(&self.state);
        }
        if paused && !self.arrivals.pending.is_empty() {
            for check in self.arrivals.pending.drain(..) {
                self.view.checking.remove(&check.subject);
                if !check.continuation {
                    self.view.deferred.insert(check.subject);
                }
            }
            self.view.update(&self.state);
            return true;
        }

        changed
    }

    pub fn status(&self) -> Status {
        if self.loading {
            return Status {
                lines: vec!["Loading inbox…".into()],
                ..Status::default()
            };
        }

        let mut status = Vec::new();
        let mut errors = Vec::new();
        if let Some(error) = &self.storage_error {
            errors.push(error.clone());
        }

        let checking_subjects = self.checking();
        let checking = if checking_subjects {
            let batch_total = self.batch.len();
            let running = self.running.len() + self.arrivals.running().count();
            let checking = batch_total.saturating_sub(running) + 1;
            Some(format!("Checking {checking} of {batch_total} subjects"))
        } else {
            self.refresh_pending.map(|_| "Preparing check".into())
        };

        let pending = self
            .state
            .follows
            .values()
            .any(|follow| follow.checkpoint.is_none());
        if pending {
            let message = if !self.checking() {
                "Waiting for first check"
            } else {
                "First check pending"
            };
            status.push(message.into());
        }

        let mut limited = false;
        let mut failed = !self.write_failures.is_empty();
        let mut offline = None;
        let mut problems: Vec<_> = self
            .write_failures
            .iter()
            .map(|(subject, reason)| {
                format!("Check failed for {}. {reason}", subscription_label(subject))
            })
            .collect();
        for (subject, problem) in &self.problems {
            let (kind, reason) = match problem {
                RefreshStatus::Limited(reason) => {
                    limited = true;
                    ("Limited coverage", reason)
                }
                RefreshStatus::Failed(reason) => {
                    failed = true;
                    ("Check failed", reason)
                }
                RefreshStatus::Offline(reason) if self.state.events().is_empty() => {
                    offline = Some("Offline");
                    ("Offline", reason)
                }
                RefreshStatus::Offline(reason) => {
                    offline = Some("Offline. Cached papers");
                    ("Offline", reason)
                }
                _ => unreachable!("only failures are kept as problems"),
            };
            problems.push(format!(
                "{kind} for {}. {reason}",
                subscription_label(subject)
            ));
        }

        let has_openalex = self.state.follows.keys().any(|subject| {
            matches!(
                crate::taxonomy::subscription_route(subject),
                Some(crate::discovery::Route::OpenAlex(_))
            )
        });
        let mut quota_warning = None;
        if has_openalex && let Some(quota) = self.quota {
            let estimate = if quota.estimated { "~" } else { "" };
            status.insert(
                0,
                format!(
                    "OpenAlex {estimate}{}/{} credits left",
                    quota.remaining, quota.limit
                ),
            );
            if let Some(wait) = quota.retry_in {
                quota_warning = Some(format!(
                    "OpenAlex limit. Retry in {} min",
                    retry_minutes(wait)
                ));
            }
        }

        if self.imported && !self.state.follows.is_empty() {
            status.push("Existing stars are tracked from this check".into());
        }

        let mut last_success = if let Some(last) = self
            .state
            .follows
            .values()
            .filter_map(|follow| follow.checkpoint)
            .max()
        {
            if let Some(since) = self
                .state
                .follows
                .values()
                .filter(|follow| follow.checkpoint.is_some())
                .map(|follow| follow.followed_at)
                .min()
            {
                status.push(format!(
                    "Following since {}. {BROWSE_CURRENT}",
                    date_and_minute(since)
                ));
            }
            let utc = last.to_offset(UtcOffset::UTC);
            let (hour, minute, _) = utc.time().as_hms();
            if utc.date() == OffsetDateTime::now_utc().date() {
                Some(format!("✓ Checked {hour:02}:{minute:02} UTC"))
            } else {
                Some(format!("✓ Checked {}", date_and_minute(last)))
            }
        } else {
            if self.state.follows.is_empty() && status.is_empty() {
                status.push("No starred subjects".into());
            }
            None
        };

        if has_openalex && let Some(coverage) = self.view.coverage(&self.state) {
            last_success = Some(coverage.into());
        }
        let quota_paused = quota_warning.is_some();
        if let Some(warning) = quota_warning {
            problems.insert(0, warning);
            limited = true;
        }

        // Only dispatched checks animate. Queued work and storage writes stay still.
        let active_window = self
            .arrivals
            .active
            .as_ref()
            .filter(|check| self.view.matches_subject(&check.subject))
            .map(|check| check.page);

        Status {
            active_window,
            quota_paused,
            lines: status,
            errors,
            problems,
            failed,
            limited,
            offline,
            checking,
            checking_subjects,
            last_success,
            retry: limited
                || self.storage_error.is_some()
                || !self.problems.is_empty()
                || !self.write_failures.is_empty(),
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        // Queue one write on graceful exit, never one per scroll event.
        let Some(id) = self.view.selected() else {
            return;
        };
        if let Some(event) = self.state.event(id).filter(|event| event.openalex()) {
            let key = event.paper.id.work_id();
            if self.state.selected_work.as_deref() != Some(key) {
                self.submit_edit(Edit::Remember(key.to_owned()));
            }
        }
    }
}

fn retry_minutes(wait: std::time::Duration) -> u64 {
    const SECONDS_PER_MINUTE: u64 = 60;
    wait.as_secs().div_ceil(SECONDS_PER_MINUTE).max(1)
}

fn date_and_minute(at: OffsetDateTime) -> String {
    let utc = at.to_offset(UtcOffset::UTC);
    let (hour, minute, _) = utc.time().as_hms();
    format!("{} {hour:02}:{minute:02} UTC", utc.date())
}

impl Edit {
    fn is_superseded_by(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Follow(subject), Self::Follow(next)) => subject == next,
            (Self::AcknowledgeArrivals(through), Self::AcknowledgeArrivals(next)) => {
                through <= next
            }
            _ => false,
        }
    }
}

struct Worker {
    requests: Option<mpsc::Sender<Work>>,
    replies: mpsc::Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(store: InboxStore, cache: PdfCache) -> io::Result<Self> {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("paper-inbox".into())
            .spawn(move || {
                for work in incoming {
                    if outgoing.send(handle_work(&store, &cache, work)).is_err() {
                        return;
                    }
                }
            })?;

        Ok(Self {
            requests: Some(requests),
            replies,
            thread: Some(thread),
        })
    }

    fn submit(&self, work: Work) -> io::Result<()> {
        let sender = self
            .requests
            .as_ref()
            .expect("worker sender exists until drop");
        sender
            .send(work)
            .map_err(|_| io::Error::other("Inbox worker stopped"))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

fn handle_work(store: &InboxStore, cache: &PdfCache, work: Work) -> Reply {
    match work {
        Work::Load => Reply::Loaded(store.load_with_following(|state, membership| {
            sync_follows(state, membership, None);
        })),
        Work::Refresh { at, force } => {
            let data = store.update_with_following(|state, membership| {
                sync_follows(state, membership, Some(at))
            });
            Reply::Refreshed { at, force, data }
        }
        Work::Edit(edit) => {
            let data = match &edit {
                Edit::Follow(_) => store.update_with_following(|state, membership| {
                    sync_follows(state, membership, None);
                }),
                Edit::AcknowledgeArrivals(through) => {
                    store.update(|state| state.acknowledge_arrivals(*through))
                }
                Edit::Remember(key) => store.update(|state| {
                    if state.events.contains_key(key) {
                        state.selected_work = Some(key.clone());
                    }
                }),
                Edit::Toggle(id) => store.update(|state| {
                    if let Some(event) = state.event(id) {
                        let read = !event.is_read();
                        state.set_read(id, read);
                    }
                }),
            };
            Reply::Edited { edit, data }
        }
        Work::Arrivals(check, result, observed_at) => {
            let result = *result;
            let partial = result.as_ref().is_ok_and(|batch| batch.partial);
            let data = store.update_with_following(|state, membership| {
                sync_follows(state, membership, None);
                let mut cache_error = None;
                if check.current(state)
                    && let Ok(batch) = &result
                {
                    for paper in &batch.papers {
                        if let Err(error) = cache.keep_inbox_pdf(&paper.id) {
                            cache_error = Some(error);
                        }
                    }
                }

                let status = state.apply_arrivals(&check, result, observed_at);
                if let Some(error) = cache_error {
                    return RefreshStatus::Limited(format!("PDF cache unavailable. {error}"));
                }
                status
            });
            if partial {
                Reply::Progress { check, data }
            } else {
                Reply::Arrivals(data)
            }
        }
        Work::Apply(completion, observed_at) => {
            let request = completion.request.clone();
            let data = store.update_with_following(|state, membership| {
                sync_follows(state, membership, None);
                state.apply(completion, observed_at)
            });
            Reply::Applied { request, data }
        }
    }
}

fn sync_follows(
    state: &mut InboxState,
    membership: &Membership,
    track_legacy_at: Option<OffsetDateTime>,
) -> bool {
    state
        .follows
        .retain(|subject, _| membership.contains_key(subject));
    let mut imported = false;
    for (code, stamp) in membership {
        if let Some(stamp) = stamp {
            let stamp_changed = state
                .follows
                .get(code)
                .is_none_or(|follow| follow.id != stamp.id);
            if stamp_changed {
                state.follows.insert(
                    code.clone(),
                    Follow {
                        id: stamp.id,
                        followed_at: stamp.at,
                        checkpoint: None,
                        cursor: None,
                        sample: None,
                        pending_unread: Default::default(),
                        failed_at: None,
                    },
                );
            }
        } else if let Some(at) = track_legacy_at
            && !state.follows.contains_key(code)
        {
            state.follow(code, at);
            imported = true;
        }
    }
    imported
}
