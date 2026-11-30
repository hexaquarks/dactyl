use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

#[derive(Default)]
pub(super) struct Favorites {
    codes: BTreeSet<String>,
    path: Option<PathBuf>,
    pub(super) error: Option<&'static str>,
}

impl Favorites {
    pub(super) fn with_profile(library: &Path) -> Self {
        // Keep settings outside the directory scanned for saved paper records.
        let path = library.join("workspace/discover-favorites.json");

        match read_codes(&path) {
            Ok(codes) => Self {
                codes,
                path: Some(path),
                error: None,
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

    pub(super) fn toggle(&mut self, code: &str) {
        let starred = !self.contains(code);
        let Some(path) = &self.path else {
            set_membership(&mut self.codes, code, starred);
            return;
        };

        match save_membership(path, code, starred) {
            Ok(codes) => {
                self.codes = codes;
                self.error = None;
            }
            Err(_) => self.error = Some("Cannot save favorites"),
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

fn read_codes(path: &Path) -> io::Result<BTreeSet<String>> {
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
