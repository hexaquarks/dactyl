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
    workspace::discovery::favorites::Membership,
};

use super::{
    EventId, Follow, InboxState, RefreshStatus,
    store::InboxStore,
    view::{BROWSE_CURRENT, InboxView, Status},
};

const STALE_AFTER: Duration = Duration::minutes(15);

#[derive(Default)]
pub(in crate::workspace) struct Inbox {
    pub state: InboxState,
    pub view: InboxView,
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
    AcknowledgeArrivals(OffsetDateTime),
}

enum Work {
    Load,
    Refresh { at: OffsetDateTime, force: bool },
    Edit(Edit),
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
    Applied {
        request: CoverageRequest,
        data: io::Result<(InboxState, RefreshStatus)>,
    },
}

impl Inbox {
    pub fn with_profile(library: &Path) -> io::Result<Self> {
        let worker = Worker::start(InboxStore::new(library))?;
        worker.submit(Work::Load)?;

        Ok(Self {
            worker: Some(worker),
            loading: true,
            ..Self::default()
        })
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
        let mut changed = false;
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
                    self.queue_subject(&subject, OffsetDateTime::now_utc());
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
            .filter(|(_, follow)| {
                force
                    || follow
                        .checkpoint
                        .is_none_or(|last| at - last >= STALE_AFTER)
            })
            .map(|(subject, _)| subject.clone())
            .collect();

        for subject in subjects {
            self.queue_subject(&subject, at);
        }
    }

    fn queue_subject(&mut self, subject: &str, at: OffsetDateTime) {
        if self.running.contains_key(subject) {
            return;
        }

        let Some(request) = self.state.refresh_request(subject, at) else {
            return;
        };

        if self.running.is_empty() {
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

        match status {
            RefreshStatus::Complete | RefreshStatus::Stale => {
                self.problems.remove(request.subject());
                self.write_failures.remove(request.subject());
            }
            failure => {
                self.problems.insert(request.subject().to_owned(), failure);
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

        let checking_subjects = !self.running.is_empty();
        let checking = if checking_subjects {
            let batch_total = self.batch.len();
            let checking = batch_total.saturating_sub(self.running.len()) + 1;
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
            let message = if self.running.is_empty() {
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
            .map(|(subject, reason)| format!("Check failed for {subject}. {reason}"))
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
            problems.push(format!("{kind} for {subject}. {reason}"));
        }

        if self.imported {
            status.push("Existing follows are tracked from this check".into());
        }

        let last_success = if let Some(last) = self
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
                status.push("No followed subjects".into());
            }
            None
        };

        Status {
            lines: status,
            errors,
            problems,
            failed,
            limited,
            offline,
            checking,
            checking_subjects,
            last_success,
            retry: self.storage_error.is_some()
                || !self.problems.is_empty()
                || !self.write_failures.is_empty(),
        }
    }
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
    fn start(store: InboxStore) -> io::Result<Self> {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("paper-inbox".into())
            .spawn(move || {
                for work in incoming {
                    if outgoing.send(handle_work(&store, work)).is_err() {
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

fn handle_work(store: &InboxStore, work: Work) -> Reply {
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
                Edit::Toggle(id) => store.update(|state| {
                    if let Some(event) = state.event(id) {
                        let read = !event.is_read();
                        state.set_read(id, read);
                    }
                }),
            };
            Reply::Edited { edit, data }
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
