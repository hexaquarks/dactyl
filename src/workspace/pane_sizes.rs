use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

const SAVE_DELAY: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct PaneSizes {
    pub(super) sidebar: Option<u16>,
    pub(super) chat: Option<u16>,
    pub(super) upper: Option<u16>,
}

impl PaneSizes {
    pub(super) fn path(library: &Path) -> PathBuf {
        // The library treats JSON files at its root as saved papers.
        library.join("workspace").join("pane-sizes.json")
    }

    pub(super) fn load(path: &Path) -> Self {
        File::open(path)
            .ok()
            .and_then(|file| serde_json::from_reader(file).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(self, path: &Path) -> io::Result<()> {
        let directory = path.parent().expect("pane sizes have a profile directory");
        fs::create_dir_all(directory)?;

        let mut file = NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file_mut(), &self)?;
        file.persist(path)?;

        Ok(())
    }
}

/// Keep repeated input in memory until the divider settles or the workspace closes.
pub(super) struct PaneSizeSave {
    submitted: PaneSizes,
    pending: Option<(PaneSizes, Instant)>,
}

impl PaneSizeSave {
    pub(super) fn new(loaded: PaneSizes) -> Self {
        Self {
            submitted: loaded,
            pending: None,
        }
    }

    pub(super) fn remember(&mut self, sizes: PaneSizes, now: Instant) {
        if sizes == self.submitted {
            self.pending = None;
        } else if self.pending.is_none_or(|(pending, _)| pending != sizes) {
            self.pending = Some((sizes, now + SAVE_DELAY));
        }
    }

    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.pending.is_some_and(|(_, deadline)| now >= deadline)
    }

    pub(super) fn take(&mut self) -> Option<PaneSizes> {
        let (sizes, _) = self.pending.take()?;
        self.submitted = sizes;
        Some(sizes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_changed_size_in_a_burst_becomes_due() {
        let initial = PaneSizes::default();
        let first = PaneSizes {
            sidebar: Some(34),
            ..initial
        };
        let last = PaneSizes {
            sidebar: Some(44),
            ..initial
        };
        let mut save = PaneSizeSave::new(initial);
        let start = Instant::now();
        let later = start + SAVE_DELAY / 2;

        save.remember(first, start);
        save.remember(last, later);
        assert!(!save.is_due(start + SAVE_DELAY));

        // Hitting a limit again does not postpone a real change.
        save.remember(last, later + SAVE_DELAY);
        assert!(save.is_due(later + SAVE_DELAY));
        assert_eq!(save.take(), Some(last));
        assert_eq!(save.take(), None);

        save.remember(first, later);
        save.remember(last, later);
        assert_eq!(save.take(), None);
    }
}
