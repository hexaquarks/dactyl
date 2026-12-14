use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::paper::{Paper, PaperId};
use crate::paper_files;

pub(crate) const UNCATEGORIZED: &str = "Uncategorized";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReadingPosition {
    /// Physical PDF page number, starting at one.
    pub page: usize,
    /// Terminal rows skipped from the top of the rendered PDF page.
    #[serde(default)]
    pub pdf_scroll_row: u32,
    /// Total rows at the width where the position was last saved.
    #[serde(default)]
    pub pdf_scroll_page_rows: u32,
}

impl Default for ReadingPosition {
    fn default() -> Self {
        Self {
            page: 1,
            pdf_scroll_row: 0,
            pdf_scroll_page_rows: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SavedPaper {
    pub paper: Paper,
    pub position: ReadingPosition,
    #[serde(default)]
    pub(crate) progress: ReadingProgress,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ReadingProgress {
    pub page_count: usize,
    pub viewed: BTreeSet<usize>,
}

#[derive(Default)]
pub struct SavedPapers {
    entries: Vec<SavedPaper>,
    unreadable_records: usize,
}

impl SavedPapers {
    pub fn entries(&self) -> &[SavedPaper] {
        &self.entries
    }

    pub fn unreadable_records(&self) -> usize {
        self.unreadable_records
    }

    pub fn by_subject(&self) -> BTreeMap<&str, Vec<&SavedPaper>> {
        let mut subjects = BTreeMap::<_, Vec<_>>::new();

        for entry in &self.entries {
            if entry.paper.categories.is_empty() {
                subjects.entry(UNCATEGORIZED).or_default().push(entry);
            }

            for category in &entry.paper.categories {
                subjects.entry(category.as_str()).or_default().push(entry);
            }
        }

        subjects
    }

    pub fn position(&self, id: &PaperId) -> Option<ReadingPosition> {
        self.entries
            .iter()
            .find(|entry| entry.paper.id == *id)
            .map(|entry| entry.position)
    }

    pub(crate) fn progress_mut(&mut self, id: &PaperId) -> Option<&mut ReadingProgress> {
        self.entries
            .iter_mut()
            .find(|entry| entry.paper.id == *id)
            .map(|entry| &mut entry.progress)
    }

    pub(crate) fn insert(&mut self, record: SavedPaper) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.paper.id == record.paper.id)
        {
            *entry = record;
        } else {
            self.entries.push(record);
        }

        self.sort_by_title();
    }

    pub(crate) fn remove(&mut self, id: &PaperId) {
        self.entries.retain(|entry| entry.paper.id != *id);
    }

    fn sort_by_title(&mut self) {
        self.entries.sort_by(|first, second| {
            first
                .paper
                .title
                .cmp(&second.paper.title)
                .then_with(|| first.paper.id.arxiv_id().cmp(second.paper.id.arxiv_id()))
                .then_with(|| first.paper.id.version().cmp(&second.paper.id.version()))
        });
    }
}

pub struct Library {
    directory: PathBuf,
}

pub(crate) struct LibraryWriteLock {
    file: fs::File,
}

impl Drop for LibraryWriteLock {
    fn drop(&mut self) {
        // A child starting concurrently can retain the descriptor until exec.
        // Release the lock when the transaction ends even if that copy is still open.
        let _ = self.file.unlock();
    }
}

pub(crate) struct SaveOutcome {
    pub record: SavedPaper,
    /// Whether this write created the versioned record under the library lock.
    pub created: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveMode {
    Update,
    Ensure,
}

impl Library {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn load(&self) -> io::Result<SavedPapers> {
        let mut saved = SavedPapers::default();
        let files = match fs::read_dir(&self.directory) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(saved),
            Err(error) => return Err(error),
        };

        for file in files {
            let path = file?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                match read_record(&path) {
                    Ok(entry) => saved.entries.push(entry),
                    Err(_) => saved.unreadable_records += 1,
                }
            }
        }

        saved.sort_by_title();
        Ok(saved)
    }

    pub fn save(&self, paper: Paper, position: ReadingPosition) -> io::Result<SavedPaper> {
        self.save_with_status(paper, position)
            .map(|outcome| outcome.record)
    }

    pub(crate) fn save_with_status(
        &self,
        paper: Paper,
        position: ReadingPosition,
    ) -> io::Result<SaveOutcome> {
        self.save_record(paper, position, SaveMode::Update)
    }

    /// Save a missing edition at page one, or return the existing record as stored on disk.
    pub fn ensure_saved(&self, paper: Paper) -> io::Result<SavedPaper> {
        self.ensure_saved_at(paper, ReadingPosition::default())
            .map(|outcome| outcome.record)
    }

    pub(crate) fn ensure_saved_at(
        &self,
        paper: Paper,
        initial_position: ReadingPosition,
    ) -> io::Result<SaveOutcome> {
        self.save_record(paper, initial_position, SaveMode::Ensure)
    }

    fn save_record(
        &self,
        paper: Paper,
        position: ReadingPosition,
        mode: SaveMode,
    ) -> io::Result<SaveOutcome> {
        let _lock = self.lock_writes()?;
        self.save_record_locked(paper, position, mode)
    }

    /// Use this when a research-state transaction already holds the library write lock.
    pub(crate) fn ensure_saved_locked(
        &self,
        paper: Paper,
        position: ReadingPosition,
    ) -> io::Result<SaveOutcome> {
        self.save_record_locked(paper, position, SaveMode::Ensure)
    }

    fn save_record_locked(
        &self,
        mut paper: Paper,
        position: ReadingPosition,
        mode: SaveMode,
    ) -> io::Result<SaveOutcome> {
        let path = self.path(&paper.id)?;
        let existing = read_optional_record(&path)?;
        let created = existing.is_none();

        let mut progress = ReadingProgress::default();
        if let Some(existing) = existing {
            if mode == SaveMode::Ensure {
                return Ok(SaveOutcome {
                    record: existing,
                    created,
                });
            }

            progress = existing.progress;
            paper.categories.extend(existing.paper.categories);
            paper.published_at = paper.published_at.or(existing.paper.published_at);
        }

        let mut unique = HashSet::new();
        paper
            .categories
            .retain(|category| unique.insert(category.clone()));

        let record = SavedPaper {
            paper,
            position,
            progress,
        };
        self.write_record(&path, &record)?;

        Ok(SaveOutcome { record, created })
    }

    pub fn remove(&self, id: &PaperId) -> io::Result<()> {
        let path = self.path(id)?;
        let _lock = self.lock_writes()?;

        // Another session may have removed this version since the list was loaded.
        if read_optional_record(&path)?.is_none() {
            return Ok(());
        }

        fs::remove_file(path)
    }

    /// Move the saved record into the unlink journal while holding the library write lock.
    pub(crate) fn stage_unlink(&self, id: &PaperId, journal: &Path) -> io::Result<bool> {
        let path = self.path(id)?;
        if read_optional_record(&path)?.is_none() {
            return Ok(false);
        }

        fs::rename(path, journal)?;
        Ok(true)
    }

    /// Merge with any pages read in another session without changing its resume position.
    pub(crate) fn record_page(
        &self,
        id: &PaperId,
        page: usize,
        page_count: usize,
    ) -> io::Result<Option<ReadingProgress>> {
        let path = self.path(id)?;
        let _lock = self.lock_writes()?;
        let Some(mut record) = read_optional_record(&path)? else {
            return Ok(None);
        };

        if record.progress.viewed.insert(page) {
            record.progress.page_count = page_count;
            self.write_record(&path, &record)?;
        }

        Ok(Some(record.progress))
    }

    pub fn update_position(&self, id: &PaperId, position: ReadingPosition) -> io::Result<()> {
        self.update_position_if_saved(id, position).map(|_| ())
    }

    /// Returns false when the version was absent under the write lock.
    pub(crate) fn update_position_if_saved(
        &self,
        id: &PaperId,
        position: ReadingPosition,
    ) -> io::Result<bool> {
        self.update_position_record(id, position, None)
            .map(|record| record.is_some())
    }

    /// Advance a just-created record only if it still matches, and return the current record.
    pub(crate) fn advance_position_from(
        &self,
        expected: &SavedPaper,
        position: ReadingPosition,
    ) -> io::Result<Option<SavedPaper>> {
        self.update_position_record(&expected.paper.id, position, Some(expected))
    }

    fn update_position_record(
        &self,
        id: &PaperId,
        position: ReadingPosition,
        expected: Option<&SavedPaper>,
    ) -> io::Result<Option<SavedPaper>> {
        let path = self.path(id)?;
        let _lock = self.lock_writes()?;
        let Some(mut record) = read_optional_record(&path)? else {
            return Ok(None);
        };

        // Progress writes are independent of the initial save and its pending resume update.
        if let Some(expected) = expected
            && (expected.paper != record.paper || expected.position != record.position)
        {
            return Ok(Some(record));
        }

        record.position = position;
        self.write_record(&path, &record)?;
        Ok(Some(record))
    }

    pub(crate) fn is_saved(&self, id: &PaperId) -> io::Result<bool> {
        Ok(read_optional_record(&self.path(id)?)?.is_some())
    }

    fn path(&self, id: &PaperId) -> io::Result<PathBuf> {
        let filename = format!("{}.json", paper_files::file_stem(id)?);

        Ok(self.directory.join(filename))
    }

    pub(crate) fn lock_writes(&self) -> io::Result<LibraryWriteLock> {
        let lock = self.open_write_lock()?;

        // Atomic replacements keep readers safe. This lock also protects a writer's read and merge.
        lock.lock()?;

        Ok(LibraryWriteLock { file: lock })
    }

    pub(crate) fn try_lock_writes(&self) -> io::Result<LibraryWriteLock> {
        let lock = self.open_write_lock()?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => {
                io::Error::new(io::ErrorKind::WouldBlock, "Library is busy. Try again.")
            }
            fs::TryLockError::Error(error) => error,
        })?;

        Ok(LibraryWriteLock { file: lock })
    }

    fn open_write_lock(&self) -> io::Result<fs::File> {
        fs::create_dir_all(&self.directory)?;
        fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.directory.join(".lock"))
    }

    fn write_record(&self, path: &Path, record: &SavedPaper) -> io::Result<()> {
        let data = serde_json::to_vec(record)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;

        staged.write_all(&data)?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;

        Ok(())
    }
}

fn read_optional_record(path: &Path) -> io::Result<Option<SavedPaper>> {
    match read_record(path) {
        Ok(record) => Ok(Some(record)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_record(path: &Path) -> io::Result<SavedPaper> {
    let file = fs::File::open(path)?;
    let record: SavedPaper = serde_json::from_reader(BufReader::new(file))?;

    // A misplaced record cannot represent membership for the version named by its file.
    let expected_stem = paper_files::file_stem(&record.paper.id)?;
    if path.file_stem() != Some(expected_stem.as_ref()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Saved record belongs to a different paper version",
        ));
    }

    Ok(record)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn blocking_write_lock_releases_with_an_inherited_descriptor_open() {
        assert_write_lock_releases(Library::lock_writes);
    }

    #[test]
    fn nonblocking_write_lock_releases_with_an_inherited_descriptor_open() {
        assert_write_lock_releases(Library::try_lock_writes);
    }

    fn assert_write_lock_releases(acquire: fn(&Library) -> io::Result<LibraryWriteLock>) {
        let profile = tempfile::tempdir().unwrap();
        let library_path = profile.path().join("library");
        let owner = Library::new(library_path.clone());
        let contender = Library::new(library_path);

        let lock = acquire(&owner).unwrap();
        // A child paused before exec shares the same open file description.
        let inherited_descriptor = lock.file.try_clone().unwrap();

        let busy = contender
            .try_lock_writes()
            .err()
            .expect("owner holds the lock");
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(busy.to_string(), "Library is busy. Try again.");

        drop(lock);
        let _next_lock = contender
            .try_lock_writes()
            .expect("the owner finished while the inherited descriptor is still open");
        drop(inherited_descriptor);
    }
}
