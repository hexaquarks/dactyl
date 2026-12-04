use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    path::Path,
    sync::mpsc,
    thread::{self, JoinHandle},
};

use time::{Duration, OffsetDateTime, UtcOffset};

use crate::arxiv::{CoverageCompletion, CoverageRequest, CoverageResult};

use super::{EventId, InboxState, RefreshStatus, store::InboxStore, view::InboxView};

const STALE_AFTER: Duration = Duration::minutes(15);

#[derive(Default)]
pub(in crate::workspace) struct Inbox {
    pub state: InboxState,
    pub view: InboxView,
    worker: Option<Worker>,
    loading: bool,
    refresh_pending: bool,
    imported: bool,
    batch_total: usize,
    outgoing: VecDeque<CoverageRequest>,
    running: BTreeMap<String, CoverageRequest>,
    problems: BTreeMap<String, RefreshStatus>,
    storage_error: Option<String>,
    retriable_edits: VecDeque<Edit>,
}

#[derive(Clone)]
enum Edit {
    Follow {
        subject: String,
        following: bool,
        at: OffsetDateTime,
    },
    Mark {
        id: EventId,
        read: bool,
    },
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
        if self.refresh_pending || self.worker.is_none() {
            return;
        }

        if force {
            for edit in std::mem::take(&mut self.retriable_edits) {
                self.submit_edit(edit);
            }
        }

        let at = OffsetDateTime::now_utc();
        self.refresh_pending = self.submit(Work::Refresh { at, force });
    }

    pub fn following_changed(&mut self, subject: String, following: bool, at: OffsetDateTime) {
        self.submit_edit(Edit::Follow {
            subject,
            following,
            at,
        });
    }

    pub fn mark(&mut self, id: EventId, read: bool) {
        self.submit_edit(Edit::Mark { id, read });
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

    pub fn finish(&mut self, completion: CoverageCompletion) -> bool {
        if !self.is_running(&completion.request) {
            return false;
        }

        if matches!(completion.result, CoverageResult::Complete(_)) {
            let request = completion.request.clone();
            let observed_at = OffsetDateTime::now_utc();

            if !self.submit(Work::Apply(completion, observed_at)) {
                self.running.remove(request.subject());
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
                CoverageResult::Complete(_) => {
                    unreachable!("complete coverage is persisted in the worker")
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
                    Ok(state) => self.replace_state(state),
                    Err(error) => self.report_storage(error),
                }
            }
            Reply::Refreshed { at, force, data } => {
                self.refresh_pending = false;
                match data {
                    Ok((state, imported)) => {
                        self.imported |= imported;
                        self.replace_state(state);
                        self.queue_refresh(at, force);
                    }
                    Err(error) => self.report_storage(error),
                }
            }
            Reply::Edited { edit, data } => self.finish_edit(edit, data),
            Reply::Applied { request, data } => match data {
                Ok((state, status)) => {
                    self.complete_request(&request, status);
                    self.replace_state(state);
                }
                Err(error) => {
                    self.running.remove(request.subject());
                    self.report_storage(error);
                }
            },
        }
    }

    fn finish_edit(&mut self, edit: Edit, data: io::Result<(InboxState, ())>) {
        match data {
            Ok((state, ())) => {
                self.retriable_edits
                    .retain(|failed| !failed.same_record(&edit));
                if matches!(edit, Edit::Mark { .. }) {
                    self.view.after_read(&state);
                }
                self.replace_state(state);

                if let Edit::Follow {
                    subject,
                    following: true,
                    at,
                } = edit
                {
                    self.queue_subject(&subject, at);
                }
            }
            Err(error) => {
                self.remember_edit(edit);
                self.report_storage(error);
            }
        }
    }

    fn replace_state(&mut self, state: InboxState) {
        self.running.retain(|_, request| state.is_current(request));
        self.outgoing.retain(|request| state.is_current(request));
        self.problems
            .retain(|subject, _| state.follows.contains_key(subject));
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
            self.batch_total = 0;
        }

        self.batch_total += 1;
        self.running.insert(subject.to_owned(), request.clone());
        self.outgoing.push_back(request);
    }

    fn is_running(&self, request: &CoverageRequest) -> bool {
        self.running
            .get(request.subject())
            .is_some_and(|active| active.same_check(request))
    }

    fn complete_request(&mut self, request: &CoverageRequest, status: RefreshStatus) {
        if !self.is_running(request) {
            return;
        }

        self.running.remove(request.subject());
        match status {
            RefreshStatus::Complete | RefreshStatus::Stale => {
                self.problems.remove(request.subject());
            }
            failure => {
                self.problems.insert(request.subject().to_owned(), failure);
            }
        }
    }

    fn remember_edit(&mut self, edit: Edit) {
        self.retriable_edits
            .retain(|failed| !failed.same_record(&edit));
        self.retriable_edits.push_back(edit);
    }

    fn report_storage(&mut self, error: io::Error) {
        self.storage_error = Some(format!("Inbox storage: {error}"));
    }

    pub fn status(&self) -> Vec<String> {
        if self.loading {
            return vec!["Loading inbox…".into()];
        }

        let mut status = Vec::new();
        if let Some(error) = &self.storage_error {
            status.push(error.clone());
        }

        if !self.running.is_empty() {
            let checking = self.batch_total.saturating_sub(self.running.len()) + 1;
            status.push(format!(
                "Checking {checking} of {} subjects",
                self.batch_total
            ));
        }

        if let Some((subject, problem)) = self.problems.first_key_value() {
            let (kind, reason) = match problem {
                RefreshStatus::Limited(reason) => ("Limited coverage", reason),
                RefreshStatus::Failed(reason) => ("Check failed", reason),
                _ => unreachable!("only failures are kept as problems"),
            };
            status.push(format!("{kind} for {subject}. {reason}"));
        }

        let pending = self
            .state
            .follows
            .values()
            .any(|follow| follow.checkpoint.is_none());
        if pending && self.running.is_empty() {
            status.push("Waiting for first check".into());
        }
        if self.imported {
            status.push("Existing follows are tracked from this check".into());
        }

        if let Some(last) = self
            .state
            .follows
            .values()
            .filter_map(|follow| follow.checkpoint)
            .max()
        {
            let checked = date_and_minute(last);
            if status.is_empty()
                && let Some(since) = self
                    .state
                    .follows
                    .values()
                    .map(|follow| follow.followed_at)
                    .min()
            {
                status.push(format!(
                    "Following since {}. Browse current papers",
                    date_and_minute(since)
                ));
            }
            status.push(format!("Last success {checked}"));
        } else if self.state.follows.is_empty() && status.is_empty() {
            status.push("No followed subjects".into());
        }

        status
    }
}

fn date_and_minute(at: OffsetDateTime) -> String {
    let utc = at.to_offset(UtcOffset::UTC);
    let (hour, minute, _) = utc.time().as_hms();
    format!("{} {hour:02}:{minute:02} UTC", utc.date())
}

impl Edit {
    fn same_record(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Mark { id, .. }, Self::Mark { id: next, .. }) => id == next,
            (Self::Follow { subject, .. }, Self::Follow { subject: next, .. }) => subject == next,
            _ => false,
        }
    }

    fn apply(&self, state: &mut InboxState) {
        match self {
            Self::Follow {
                subject,
                following,
                at,
            } => {
                if *following {
                    state.follow(subject, *at);
                } else {
                    state.unfollow(subject);
                }
            }
            Self::Mark { id, read } => {
                state.set_read(id, *read);
            }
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
        Work::Load => Reply::Loaded(store.load()),
        Work::Refresh { at, force } => {
            let data = store
                .followed_subjects()
                .and_then(|codes| store.update(|state| sync_follows(state, &codes, at)));
            Reply::Refreshed { at, force, data }
        }
        Work::Edit(edit) => {
            let data = store.update(|state| edit.apply(state));
            Reply::Edited { edit, data }
        }
        Work::Apply(completion, observed_at) => {
            let request = completion.request.clone();
            let data = store.update(|state| state.apply(completion, observed_at));
            Reply::Applied { request, data }
        }
    }
}

fn sync_follows(state: &mut InboxState, codes: &BTreeSet<String>, at: OffsetDateTime) -> bool {
    state.follows.retain(|subject, _| codes.contains(subject));
    let mut imported = false;
    for code in codes {
        if !state.follows.contains_key(code) {
            state.follow(code, at);
            imported = true;
        }
    }
    imported
}
