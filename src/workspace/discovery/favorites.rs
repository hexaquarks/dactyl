use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::workspace::inbox::store::with_inbox_write_lock;

const FAVORITES_FILE: &str = "discover-favorites.json";
const SAVE_ERROR: &str = "Cannot save favorites";
const FAVORITES_LOCK: &str = "discover-favorites.lock";

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(in crate::workspace) struct FollowStamp {
    pub id: Uuid,
    pub at: OffsetDateTime,
}

pub(in crate::workspace) type Membership = BTreeMap<String, Option<FollowStamp>>;

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedMembership {
    Stamped(Membership),
    Legacy(BTreeSet<String>),
}

#[derive(Default)]
pub(super) struct Favorites {
    membership: Membership,
    directory: Option<PathBuf>,
    pub(super) error: Option<&'static str>,
    writer: Option<Writer>,
    pub(super) changes: VecDeque<String>,
}

pub(super) struct SavedFollow {
    subject: &'static str,
    membership: Membership,
}

struct Writer {
    requests: Sender<Request>,
    results: Receiver<io::Result<SavedFollow>>,
    thread: Option<JoinHandle<()>>,
}

enum Request {
    Toggle(&'static str),
    Stop,
}

impl Favorites {
    pub(super) fn with_profile(library: &Path) -> Self {
        let directory = library.join("workspace");
        match read_membership(&directory) {
            Ok(membership) => Self {
                membership,
                directory: Some(directory),
                ..Self::default()
            },
            Err(_) => Self {
                directory: Some(directory),
                error: Some("Cannot load favorites"),
                ..Self::default()
            },
        }
    }

    pub(super) fn contains(&self, code: &str) -> bool {
        self.membership.contains_key(code)
    }

    pub(super) fn toggle(&mut self, code: &'static str) {
        let Some(directory) = &self.directory else {
            let following = !self.contains(code);
            set_membership(&mut self.membership, code, following);
            self.changes.push_back(code.to_owned());
            return;
        };

        let writer = match &self.writer {
            Some(writer) => writer,
            None => {
                let Ok(writer) = Writer::start(directory.clone(), self.membership.clone()) else {
                    self.error = Some(SAVE_ERROR);
                    return;
                };
                self.writer.insert(writer)
            }
        };

        if writer.requests.send(Request::Toggle(code)).is_err() {
            self.writer = None;
            self.error = Some(SAVE_ERROR);
        }
    }

    pub(super) fn take_result(&mut self) -> Option<io::Result<SavedFollow>> {
        match self.writer.as_ref()?.results.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.writer = None;
                Some(Err(io::ErrorKind::BrokenPipe.into()))
            }
        }
    }

    pub(super) fn apply_result(&mut self, result: io::Result<SavedFollow>) {
        match result {
            Ok(saved) => {
                self.membership = saved.membership;
                self.changes.push_back(saved.subject.to_owned());
                self.error = None;
            }
            Err(_) => self.error = Some(SAVE_ERROR),
        }
    }
}

impl Writer {
    fn start(directory: PathBuf, mut membership: Membership) -> io::Result<Self> {
        let (requests, work) = mpsc::channel();
        let (completed, results) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("followed-subjects".into())
            .spawn(move || {
                while let Ok(Request::Toggle(code)) = work.recv() {
                    // Each press acts on the last successful membership seen by this window.
                    let followed = !membership.contains_key(code);
                    let result = save_membership(&directory, code, followed).map(|saved| {
                        membership.clone_from(&saved);
                        SavedFollow {
                            subject: code,
                            membership: saved,
                        }
                    });
                    let _ = completed.send(result);
                }
            })?;

        Ok(Self {
            requests,
            results,
            thread: Some(thread),
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Finish queued writes even when quitting before their next poll.
        let _ = self.requests.send(Request::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn set_membership(membership: &mut Membership, code: &str, following: bool) {
    if following {
        membership.entry(code.to_owned()).or_insert_with(|| {
            Some(FollowStamp {
                id: Uuid::new_v4(),
                at: OffsetDateTime::now_utc(),
            })
        });
    } else {
        membership.remove(code);
    }
}

pub(in crate::workspace) fn read_membership(directory: &Path) -> io::Result<Membership> {
    let file = match File::open(directory.join(FAVORITES_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Membership::new()),
        Err(error) => return Err(error),
    };

    let membership = match serde_json::from_reader(file)? {
        SavedMembership::Stamped(membership) => membership,
        SavedMembership::Legacy(codes) => codes.into_iter().map(|code| (code, None)).collect(),
    };
    Ok(membership)
}

fn save_membership(directory: &Path, code: &str, following: bool) -> io::Result<Membership> {
    with_inbox_write_lock(directory, || {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(FAVORITES_LOCK))?;
        lock.try_lock()?;

        let result = write_membership(directory, code, following);
        // A child can briefly hold the descriptor after this operation finishes.
        let _ = lock.unlock();
        result
    })
}

fn write_membership(directory: &Path, code: &str, following: bool) -> io::Result<Membership> {
    let mut membership = read_membership(directory)?;
    set_membership(&mut membership, code, following);

    let mut staged = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(staged.as_file_mut(), &membership)?;
    staged.as_file().sync_all()?;
    staged.persist(directory.join(FAVORITES_FILE))?;

    Ok(membership)
}
