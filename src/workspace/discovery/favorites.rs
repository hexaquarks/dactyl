use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
};

use tempfile::NamedTempFile;

const SAVE_ERROR: &str = "Cannot save favorites";
pub(in crate::workspace) const FAVORITES_FILE: &str = "discover-favorites.json";

#[derive(Default)]
pub(super) struct Favorites {
    codes: BTreeSet<String>,
    path: Option<PathBuf>,
    writer: Option<Writer>,
    pub(super) error: Option<&'static str>,
}

struct Writer {
    requests: Sender<Request>,
    results: Receiver<io::Result<BTreeSet<String>>>,
    thread: Option<JoinHandle<()>>,
}

enum Request {
    Toggle(&'static str),
    Stop,
}

impl Favorites {
    pub(super) fn with_profile(library: &Path) -> Self {
        // Keep settings outside the directory scanned for saved paper records.
        let path = library.join("workspace").join(FAVORITES_FILE);

        match read_codes(&path) {
            Ok(codes) => Self {
                codes,
                path: Some(path),
                ..Self::default()
            },
            Err(_) => Self {
                path: Some(path),
                error: Some("Cannot load favorites"),
                ..Self::default()
            },
        }
    }

    pub(super) fn contains(&self, code: &str) -> bool {
        self.codes.contains(code)
    }

    pub(super) fn toggle(&mut self, code: &'static str) {
        let Some(path) = &self.path else {
            let followed = !self.contains(code);
            set_membership(&mut self.codes, code, followed);
            return;
        };

        let writer = match &self.writer {
            Some(writer) => writer,
            None => {
                let Ok(writer) = Writer::start(path.clone(), self.codes.clone()) else {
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

    pub(super) fn take_result(&mut self) -> Option<io::Result<BTreeSet<String>>> {
        match self.writer.as_ref()?.results.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.writer = None;
                Some(Err(io::ErrorKind::BrokenPipe.into()))
            }
        }
    }

    pub(super) fn apply_result(&mut self, result: io::Result<BTreeSet<String>>) {
        match result {
            Ok(codes) => {
                self.codes = codes;
                self.error = None;
            }
            Err(_) => self.error = Some(SAVE_ERROR),
        }
    }
}

impl Writer {
    fn start(path: PathBuf, mut codes: BTreeSet<String>) -> io::Result<Self> {
        let (requests, work) = mpsc::channel();
        let (completed, results) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("followed-subjects".into())
            .spawn(move || {
                while let Ok(Request::Toggle(code)) = work.recv() {
                    // A failed write leaves membership unchanged for the next queued press.
                    let followed = !codes.contains(code);
                    let result = save_membership(&path, code, followed);
                    if let Ok(saved) = &result {
                        codes.clone_from(saved);
                    }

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

fn set_membership(codes: &mut BTreeSet<String>, code: &str, starred: bool) {
    if starred {
        codes.insert(code.to_owned());
    } else {
        codes.remove(code);
    }
}

pub(in crate::workspace) fn read_codes(path: &Path) -> io::Result<BTreeSet<String>> {
    match File::open(path) {
        Ok(file) => Ok(serde_json::from_reader(file)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(error),
    }
}

fn save_membership(path: &Path, code: &str, starred: bool) -> io::Result<BTreeSet<String>> {
    let directory = path.parent().expect("favorites have a profile directory");
    fs::create_dir_all(directory)?;

    // Serialize the read and edit across workspaces so toggles on other subjects survive.
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("discover-favorites.lock"))?;
    lock.try_lock()?;

    let mut codes = read_codes(path)?;
    set_membership(&mut codes, code, starred);

    let mut staged = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(staged.as_file_mut(), &codes)?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;

    Ok(codes)
}
