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

use crate::catalog::Catalog;
use crate::taxonomy::{Kind, Taxonomy};
use crate::workspace::inbox::store::with_inbox_write_lock;

const FAVORITES_FILE: &str = "discover-favorites.json";
const FAVORITES_LOCK: &str = "discover-favorites.lock";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(in crate::workspace) struct FollowStamp {
    pub id: Uuid,
    pub at: OffsetDateTime,
}

pub(in crate::workspace) type Membership = BTreeMap<String, Option<FollowStamp>>;

#[derive(Default, Deserialize, Serialize)]
struct Preferences {
    // Key by stable Browse ID. A saved native key keeps cross-lists such as
    // stat.ML on their original route even after the reader unfollows them.
    stars: BTreeMap<String, Option<String>>,
    following: Membership,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedPreferences {
    Separate(Preferences),
    Stamped(Membership),
    Legacy(BTreeSet<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Star {
        id: &'static str,
        native_key: Option<&'static str>,
    },
    Follow(&'static str),
}

impl Change {
    fn same_control(self, other: Self) -> bool {
        match (self, other) {
            (Self::Star { id, .. }, Self::Star { id: other_id, .. }) => id == other_id,
            _ => self == other,
        }
    }

    fn save_error(self) -> &'static str {
        match self {
            Self::Star { .. } => "Cannot save favorites",
            Self::Follow(_) => "Cannot save subscription",
        }
    }
}

impl Preferences {
    // Before stars and subscriptions were separate, a native category meant both.
    // Two subscriptions can share a single Browse shortcut.
    fn from_membership(following: Membership) -> Self {
        let mut stars = BTreeMap::new();
        for node in Taxonomy::bundled().nodes() {
            if node.kind != Kind::Subject || !following.contains_key(node.code) {
                continue;
            }

            // The first subscription in the sidebar was the original startup scope.
            if let Some(subject) = Catalog::bundled().by_code(node.code) {
                stars
                    .entry(subject.id.to_owned())
                    .or_insert_with(|| Some(node.code.to_owned()));
            }
        }

        Self { stars, following }
    }

    fn contains(&self, change: Change) -> bool {
        match change {
            Change::Star { id, .. } => self.stars.contains_key(id),
            Change::Follow(code) => self.following.contains_key(code),
        }
    }

    fn set(&mut self, change: Change, enabled: bool) {
        match change {
            Change::Star { id, native_key } if enabled => {
                self.stars
                    .entry(id.to_owned())
                    .or_insert_with(|| native_key.map(str::to_owned));
            }
            Change::Star { id, .. } => {
                self.stars.remove(id);
            }
            Change::Follow(code) if enabled => {
                self.following.entry(code.to_owned()).or_insert_with(|| {
                    Some(FollowStamp {
                        id: Uuid::new_v4(),
                        at: OffsetDateTime::now_utc(),
                    })
                });
            }
            Change::Follow(code) => {
                self.following.remove(code);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Favorites {
    preferences: Preferences,
    directory: Option<PathBuf>,
    pub(super) error: Option<&'static str>,
    writer: Option<Writer>,
    pub(super) changes: VecDeque<Change>,
}

pub(super) struct SaveResult {
    change: Change,
    preferences: io::Result<Preferences>,
}

#[derive(Clone, Copy)]
struct Edit {
    change: Change,
    enabled: bool,
}

struct Writer {
    pending: VecDeque<Edit>,
    requests: Sender<Request>,
    results: Receiver<SaveResult>,
    thread: Option<JoinHandle<()>>,
}

enum Request {
    Save(Edit),
    Stop,
}

impl Favorites {
    pub(super) fn with_profile(library: &Path) -> Self {
        let directory = library.join("workspace");
        match read_preferences(&directory) {
            Ok(preferences) => Self {
                preferences,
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

    pub(super) fn starred(&self, id: &str) -> bool {
        self.preferences.stars.contains_key(id)
    }

    pub(super) fn starred_ids(&self) -> impl Iterator<Item = &str> {
        self.preferences.stars.keys().map(String::as_str)
    }

    pub(super) fn starred_route_key(&self, id: &str) -> Option<&str> {
        self.preferences.stars.get(id)?.as_deref()
    }

    pub(super) fn follows(&self, code: &str) -> bool {
        self.preferences.following.contains_key(code)
    }

    pub(super) fn toggle(&mut self, change: Change) {
        let Some(directory) = &self.directory else {
            let enabled = !self.preferences.contains(change);
            self.preferences.set(change, enabled);
            self.changes.push_back(change);
            return;
        };

        let writer = match &mut self.writer {
            Some(writer) => writer,
            None => {
                let Ok(writer) = Writer::start(directory.clone()) else {
                    self.error = Some(change.save_error());
                    return;
                };
                self.writer.insert(writer)
            }
        };

        // Another window may have changed the file. Honor the action shown here,
        // including earlier presses on this same control that have not yet rendered.
        let current = writer
            .pending
            .iter()
            .rev()
            .find(|edit| edit.change.same_control(change))
            .map_or_else(|| self.preferences.contains(change), |edit| edit.enabled);
        let edit = Edit {
            change,
            enabled: !current,
        };

        if writer.requests.send(Request::Save(edit)).is_ok() {
            writer.pending.push_back(edit);
        } else {
            self.writer = None;
            self.error = Some(change.save_error());
        }
    }

    pub(super) fn take_result(&mut self) -> Option<SaveResult> {
        let writer = self.writer.as_mut()?;
        match writer.results.try_recv() {
            Ok(result) => {
                writer.pending.pop_front();
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.writer = None;
                self.error = Some("Cannot save subject changes");
                None
            }
        }
    }

    pub(super) fn apply_result(&mut self, result: SaveResult) {
        match result.preferences {
            Ok(preferences) => {
                self.preferences = preferences;
                self.changes.push_back(result.change);
                self.error = None;
            }
            Err(_) => self.error = Some(result.change.save_error()),
        }
    }
}

impl Writer {
    fn start(directory: PathBuf) -> io::Result<Self> {
        let (requests, work) = mpsc::channel();
        let (completed, results) = mpsc::channel();

        let thread = thread::Builder::new()
            .name("subject-preferences".into())
            .spawn(move || {
                while let Ok(Request::Save(edit)) = work.recv() {
                    let preferences = save_preferences(&directory, edit.change, edit.enabled);
                    let _ = completed.send(SaveResult {
                        change: edit.change,
                        preferences,
                    });
                }
            })?;

        Ok(Self {
            pending: VecDeque::new(),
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

pub(in crate::workspace) fn read_membership(directory: &Path) -> io::Result<Membership> {
    let mut following = read_preferences(directory)?.following;
    // Preserve unknown keys on disk, but never send them to the announcements worker.
    let catalog = Catalog::bundled();
    following.retain(|code, _| {
        catalog
            .by_code(code)
            .is_some_and(|subject| subject.arxiv.contains(&code.as_str()))
    });

    Ok(following)
}

fn read_preferences(directory: &Path) -> io::Result<Preferences> {
    let file = match File::open(directory.join(FAVORITES_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Preferences::default()),
        Err(error) => return Err(error),
    };

    let preferences = match serde_json::from_reader(file)? {
        SavedPreferences::Separate(preferences) => preferences,
        SavedPreferences::Stamped(membership) => Preferences::from_membership(membership),
        SavedPreferences::Legacy(codes) => {
            let membership = codes.into_iter().map(|code| (code, None)).collect();
            Preferences::from_membership(membership)
        }
    };

    Ok(preferences)
}

fn save_preferences(directory: &Path, change: Change, enabled: bool) -> io::Result<Preferences> {
    with_inbox_write_lock(directory, || {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(FAVORITES_LOCK))?;
        lock.try_lock()?;

        let result = write_preferences(directory, change, enabled);
        // A child can briefly hold the descriptor after this operation finishes.
        let _ = lock.unlock();
        result
    })
}

fn write_preferences(directory: &Path, change: Change, enabled: bool) -> io::Result<Preferences> {
    let mut preferences = read_preferences(directory)?;
    preferences.set(change, enabled);

    let mut staged = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(staged.as_file_mut(), &preferences)?;
    staged.as_file().sync_all()?;
    staged.persist(directory.join(FAVORITES_FILE))?;

    Ok(preferences)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn star(id: &'static str) -> Change {
        Change::Star {
            id,
            native_key: None,
        }
    }

    #[test]
    fn existing_subscriptions_share_a_star_but_keep_their_own_timestamps() {
        let library = tempfile::tempdir().unwrap();
        let directory = library.path().join("workspace");
        fs::create_dir(&directory).unwrap();

        let stamp = FollowStamp {
            id: Uuid::new_v4(),
            at: OffsetDateTime::UNIX_EPOCH,
        };
        let other_stamp = FollowStamp {
            id: Uuid::new_v4(),
            at: OffsetDateTime::now_utc(),
        };
        let existing = Membership::from([
            ("stat.ML".into(), Some(stamp)),
            ("cs.LG".into(), Some(other_stamp)),
            ("physics.acc-ph".into(), None),
        ]);
        let file = directory.join(FAVORITES_FILE);
        fs::write(&file, serde_json::to_vec(&existing).unwrap()).unwrap();

        let mut favorites = Favorites::with_profile(library.path());
        assert_eq!(favorites.preferences.stars.len(), 2);
        assert!(favorites.starred("d004"));
        assert!(favorites.starred("d377"));

        favorites.toggle(star("d004"));
        favorites.toggle(star("d001"));
        favorites.toggle(star("d1416"));
        drop(favorites);

        let mut restarted = Favorites::with_profile(library.path());
        assert_eq!(read_membership(&directory).unwrap(), existing);
        assert!(!restarted.starred("d004"));
        assert!(restarted.starred("d001"));
        assert!(restarted.starred("d1416"));
        assert!(restarted.starred("d377"));

        restarted.toggle(Change::Follow("cs.LG"));
        drop(restarted);

        let following = read_membership(&directory).unwrap();
        assert_eq!(following.len(), 2);
        assert!(following["physics.acc-ph"].is_none());

        let restored = following["stat.ML"].unwrap();
        assert_eq!(restored.id, stamp.id);
        assert_eq!(restored.at, stamp.at);
    }

    #[test]
    fn old_lists_import_once_and_independent_windows_merge_changes() {
        let library = tempfile::tempdir().unwrap();
        let directory = library.path().join("workspace");
        fs::create_dir(&directory).unwrap();

        let file = directory.join(FAVORITES_FILE);
        fs::write(file, r#"["cs.AI", "unknown", "phys.ACC"]"#).unwrap();

        let mut first = Favorites::with_profile(library.path());
        let mut second = Favorites::with_profile(library.path());
        assert!(first.starred("d003"));
        assert!(first.follows("cs.AI"));

        first.toggle(star("d003"));
        drop(first);

        second.toggle(Change::Follow("cs.LG"));
        second.toggle(star("d1416"));
        second.toggle(star("d1416"));
        drop(second);

        let restarted = Favorites::with_profile(library.path());
        assert!(!restarted.starred("d003"));
        assert!(!restarted.starred("d004"));
        assert!(!restarted.starred("d1416"));
        assert!(restarted.preferences.following.contains_key("unknown"));

        let following = read_membership(&directory).unwrap();
        assert_eq!(following.len(), 2);
        assert!(following["cs.AI"].is_none());
        assert!(following["cs.LG"].is_some());
    }

    #[test]
    fn an_unpolled_star_save_cannot_turn_follow_into_unfollow() {
        let library = tempfile::tempdir().unwrap();
        let directory = library.path().join("workspace");
        let mut first = Favorites::with_profile(library.path());
        let mut second = Favorites::with_profile(library.path());

        second.toggle(Change::Follow("cs.AI"));
        drop(second);
        let existing = read_membership(&directory).unwrap();
        assert!(existing["cs.AI"].is_some());

        first.toggle(star("d001"));
        first.toggle(Change::Follow("cs.AI"));
        drop(first);

        assert_eq!(read_membership(&directory).unwrap(), existing);
        assert!(Favorites::with_profile(library.path()).starred("d001"));
    }

    #[test]
    fn a_secondary_category_remains_the_star_destination_after_unfollowing() {
        let library = tempfile::tempdir().unwrap();
        let directory = library.path().join("workspace");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join(FAVORITES_FILE), r#"["stat.ML"]"#).unwrap();

        let mut favorites = Favorites::with_profile(library.path());
        favorites.toggle(Change::Follow("stat.ML"));
        drop(favorites);

        let restarted = Favorites::with_profile(library.path());
        assert_eq!(restarted.starred_route_key("d004"), Some("stat.ML"));
        assert!(read_membership(&directory).unwrap().is_empty());
    }

    #[test]
    fn damaged_preferences_are_never_replaced_with_partial_state() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(FAVORITES_FILE);
        let damaged = r#"{"stars":["d001"],"following":"invalid"}"#;
        fs::write(&file, damaged).unwrap();

        for change in [star("d003"), Change::Follow("cs.AI")] {
            assert!(save_preferences(directory.path(), change, true).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
    }
}
