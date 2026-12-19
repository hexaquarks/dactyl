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

use crate::discovery::Feed;
use crate::taxonomy::{BrowseTree, Kind, Taxonomy, subscription_route};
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
pub(super) struct Preferences {
    // One Browse shortcut can represent several exact native subscriptions.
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
pub(super) struct Star {
    pub id: &'static str,
    pub native_key: Option<&'static str>,
}

fn subscription_key(id: &str, native_key: Option<&str>) -> Option<&'static str> {
    let node = BrowseTree::bundled().lookup(id)?;
    if node.id != id {
        return None;
    }

    let route = match native_key {
        Some(key) => node.native_route(key)?,
        None => node.route(Feed::Recent)?,
    };
    node.subscription_key(route)
}

fn followed_codes(membership: &Membership) -> impl Iterator<Item = &'static str> + '_ {
    Taxonomy::bundled()
        .nodes()
        .iter()
        .filter(|node| node.kind == Kind::Subject)
        .map(|node| node.code)
        .chain(BrowseTree::bundled().openalex_subscriptions())
        .filter(|key| membership.contains_key(*key))
}

impl Preferences {
    fn unify(&mut self) {
        // Unstamped subscriptions start at the next normal refresh. Importing
        // shortcuts must neither schedule checks nor reset existing history.
        for (id, native_key) in &self.stars {
            if let Some(key) = subscription_key(id, native_key.as_deref()) {
                self.following.entry(key.to_owned()).or_default();
            }
        }

        self.restore_shortcuts();
    }

    fn restore_shortcuts(&mut self) {
        // Prefer the original sidebar order when several routes share a row.
        let tree = BrowseTree::bundled();
        for key in followed_codes(&self.following) {
            if let Some(node) = tree.lookup(key) {
                self.stars
                    .entry(node.id.to_owned())
                    .or_insert_with(|| Some(key.to_owned()));
            }
        }
    }

    fn contains(&self, star: Star) -> bool {
        match subscription_key(star.id, star.native_key) {
            Some(key) => self.following.contains_key(key),
            None => self.stars.contains_key(star.id),
        }
    }

    fn remove_star(&mut self, star: Star) -> Vec<String> {
        let Some(key) = subscription_key(star.id, star.native_key) else {
            self.stars.remove(star.id);
            return Vec::new();
        };

        self.following.remove(key);

        // The shared shortcut must never restore a removed subscription on
        // restart. Redirect it only when its own destination was removed.
        let saved = self.stars.get(star.id).and_then(Option::as_deref);
        if subscription_key(star.id, saved) == Some(key) {
            self.stars.remove(star.id);
            self.restore_shortcuts();
        }

        vec![key.to_owned()]
    }

    fn set(&mut self, star: Star, enabled: bool) -> Vec<String> {
        // A concurrent window may already have made this exact change.
        if self.contains(star) == enabled {
            return Vec::new();
        }

        if !enabled {
            return self.remove_star(star);
        }

        self.stars
            .entry(star.id.to_owned())
            .or_insert_with(|| star.native_key.map(str::to_owned));
        let Some(key) = subscription_key(star.id, star.native_key) else {
            return Vec::new();
        };

        let stamp = FollowStamp {
            id: Uuid::new_v4(),
            at: OffsetDateTime::now_utc(),
        };
        self.following.insert(key.to_owned(), Some(stamp));
        vec![key.to_owned()]
    }
}

#[derive(Default)]
pub(super) struct Favorites {
    preferences: Preferences,
    directory: Option<PathBuf>,
    pub(super) error: Option<&'static str>,
    writer: Option<Writer>,
    pub(super) changes: VecDeque<String>,
}

pub(super) type SaveResult = io::Result<(Preferences, Vec<String>)>;

#[derive(Clone, Copy)]
struct Edit {
    star: Star,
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

    pub(super) fn starred(&self, star: Star) -> bool {
        self.preferences.contains(star)
    }

    pub(super) fn starred_ids(&self) -> impl Iterator<Item = &str> {
        self.preferences.stars.keys().map(String::as_str)
    }

    pub(super) fn starred_route_key(&self, id: &str) -> Option<&str> {
        self.preferences.stars.get(id)?.as_deref()
    }

    pub(super) fn followed_codes(&self) -> impl Iterator<Item = &'static str> + '_ {
        followed_codes(&self.preferences.following)
    }

    pub(super) fn follows(&self, code: &str) -> bool {
        self.preferences.following.contains_key(code)
    }

    pub(super) fn toggle(&mut self, star: Star) {
        let Some(directory) = &self.directory else {
            let enabled = !self.starred(star);
            self.changes.extend(self.preferences.set(star, enabled));
            return;
        };

        let writer = match &mut self.writer {
            Some(writer) => writer,
            None => {
                let Ok(writer) = Writer::start(directory.clone()) else {
                    self.error = Some("Cannot save favorites");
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
            .find(|edit| edit.star == star)
            .map_or_else(|| self.preferences.contains(star), |edit| edit.enabled);
        let edit = Edit {
            star,
            enabled: !current,
        };

        if writer.requests.send(Request::Save(edit)).is_ok() {
            writer.pending.push_back(edit);
        } else {
            self.writer = None;
            self.error = Some("Cannot save favorites");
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
        match result {
            Ok((preferences, changes)) => {
                self.preferences = preferences;
                self.changes.extend(changes);
                self.error = None;
            }
            Err(_) => self.error = Some("Cannot save favorites"),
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
                    let result = save_preferences(&directory, edit.star, edit.enabled);
                    let _ = completed.send(result);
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

    // Preserve unknown keys on disk without scheduling a provider check.
    following.retain(|code, _| subscription_route(code).is_some());

    Ok(following)
}

fn read_preferences(directory: &Path) -> io::Result<Preferences> {
    let file = match File::open(directory.join(FAVORITES_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Preferences::default()),
        Err(error) => return Err(error),
    };

    let mut preferences = match serde_json::from_reader(file)? {
        SavedPreferences::Separate(preferences) => preferences,
        SavedPreferences::Stamped(following) => Preferences {
            following,
            ..Preferences::default()
        },
        SavedPreferences::Legacy(codes) => Preferences {
            following: codes.into_iter().map(|code| (code, None)).collect(),
            ..Preferences::default()
        },
    };

    preferences.unify();
    Ok(preferences)
}

fn save_preferences(directory: &Path, star: Star, enabled: bool) -> SaveResult {
    with_inbox_write_lock(directory, || {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(FAVORITES_LOCK))?;
        lock.try_lock()?;

        let result = write_preferences(directory, star, enabled);
        // A child can briefly hold the descriptor after this operation finishes.
        let _ = lock.unlock();
        result
    })
}

fn write_preferences(directory: &Path, star: Star, enabled: bool) -> SaveResult {
    let mut preferences = read_preferences(directory)?;
    let changes = preferences.set(star, enabled);

    let mut staged = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(staged.as_file_mut(), &preferences)?;
    staged.as_file().sync_all()?;
    staged.persist(directory.join(FAVORITES_FILE))?;

    Ok((preferences, changes))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn star(id: &'static str) -> Star {
        Star {
            id,
            native_key: None,
        }
    }

    #[test]
    fn existing_subscriptions_share_a_shortcut_but_keep_their_own_timestamps() {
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
        assert!(favorites.starred(star("d004")));
        assert!(favorites.starred(star("d377")));

        assert_eq!(read_membership(&directory).unwrap(), existing);
        favorites.toggle(star("d004"));
        drop(favorites);

        let restarted = Favorites::with_profile(library.path());
        assert!(!restarted.starred(star("d004")));
        assert_eq!(restarted.starred_route_key("d004"), Some("stat.ML"));
        assert!(restarted.starred(star("d377")));

        let following = read_membership(&directory).unwrap();
        assert_eq!(
            following,
            Membership::from([
                ("physics.acc-ph".into(), None),
                ("stat.ML".into(), Some(stamp)),
            ])
        );
    }

    #[test]
    fn mixed_choices_keep_the_other_provider_when_one_route_is_removed() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(FAVORITES_FILE);
        let original = serde_json::json!({
            "stars": {
                "d003": "subfield:1702",
                "d004": null,
                "d089": null,
                "d001": null,
                "d1416": null
            },
            "following": {
                "cs.AI": null,
                "cs.LG": null,
                "stat.ML": null,
                "field:17": null
            }
        });
        fs::write(&file, original.to_string()).unwrap();

        let preferences = read_preferences(directory.path()).unwrap();
        assert_eq!(preferences.stars.len(), 6);
        assert_eq!(preferences.stars["d003"].as_deref(), Some("subfield:1702"));
        assert_eq!(preferences.stars["d004"], None);
        assert_eq!(fs::read_to_string(&file).unwrap(), original.to_string());

        let membership = read_membership(directory.path()).unwrap();
        let keys: Vec<_> = membership.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "cs.AI",
                "cs.LG",
                "field:17",
                "stat.ML",
                "subfield:1110",
                "subfield:1702"
            ]
        );
        assert!(membership.values().all(Option::is_none));

        let (_, removed) = save_preferences(directory.path(), star("d003"), false).unwrap();
        assert_eq!(removed, ["cs.AI"]);

        let restarted = read_preferences(directory.path()).unwrap();
        assert_eq!(restarted.stars["d003"].as_deref(), Some("subfield:1702"));
        assert_eq!(restarted.following.len(), 5);
        assert!(!restarted.following.contains_key("cs.AI"));

        save_preferences(directory.path(), star("d003"), true).unwrap();
        let restored = read_membership(directory.path()).unwrap();
        assert!(restored["cs.AI"].is_some());
        assert!(restored["subfield:1702"].is_none());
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
        assert!(first.starred(star("d003")));
        assert!(first.follows("cs.AI"));

        first.toggle(star("d003"));
        drop(first);

        second.toggle(star("d004"));
        second.toggle(star("d1416"));
        second.toggle(star("d1416"));
        drop(second);

        let restarted = Favorites::with_profile(library.path());
        assert!(!restarted.starred(star("d003")));
        assert!(restarted.starred(star("d004")));
        assert!(!restarted.starred(star("d1416")));
        assert!(restarted.preferences.following.contains_key("unknown"));

        let following = read_membership(&directory).unwrap();
        assert_eq!(following.len(), 1);
        assert!(!following.contains_key("cs.AI"));
        assert!(following["cs.LG"].is_some());
    }

    #[test]
    fn concurrent_stars_keep_the_original_subscription_stamp() {
        let library = tempfile::tempdir().unwrap();
        let directory = library.path().join("workspace");
        let mut first = Favorites::with_profile(library.path());
        let mut second = Favorites::with_profile(library.path());

        second.toggle(star("d003"));
        drop(second);
        let existing = read_membership(&directory).unwrap();
        assert!(existing["cs.AI"].is_some());

        first.toggle(star("d001"));
        first.toggle(star("d003"));
        drop(first);

        assert_eq!(read_membership(&directory).unwrap(), existing);
        assert!(Favorites::with_profile(library.path()).starred(star("d001")));
    }

    #[test]
    fn damaged_preferences_are_never_replaced_with_partial_state() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(FAVORITES_FILE);
        let damaged = r#"{"stars":["d001"],"following":"invalid"}"#;
        fs::write(&file, damaged).unwrap();

        assert!(save_preferences(directory.path(), star("d003"), true).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
    }
}
