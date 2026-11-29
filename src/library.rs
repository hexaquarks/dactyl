use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::paper::{Paper, PaperId};
use crate::paper_files;

const UNCATEGORIZED: &str = "Uncategorized";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReadingPosition {
    /// Physical PDF page number, starting at one.
    pub page: usize,
    /// Number of extracted text lines above the visible text.
    pub line: usize,
}

impl Default for ReadingPosition {
    fn default() -> Self {
        Self { page: 1, line: 0 }
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SavedPaper {
    pub paper: Paper,
    pub position: ReadingPosition,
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
}

pub struct Library {
    directory: PathBuf,
}

impl Library {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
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

        saved
            .entries
            .sort_by(|first, second| first.paper.title.cmp(&second.paper.title));
        Ok(saved)
    }

    pub fn save(&self, mut paper: Paper, position: ReadingPosition) -> io::Result<SavedPaper> {
        let path = self.path(&paper.id)?;

        if let Some(existing) = read_optional_record(&path)? {
            paper.categories.extend(existing.paper.categories);
        }

        let mut unique = HashSet::new();
        paper
            .categories
            .retain(|category| unique.insert(category.clone()));

        let record = SavedPaper { paper, position };
        self.write_record(&path, &record)?;

        Ok(record)
    }

    pub fn update_position(&self, id: &PaperId, position: ReadingPosition) -> io::Result<()> {
        let path = self.path(id)?;

        if let Some(mut record) = read_optional_record(&path)? {
            record.position = position;
            self.write_record(&path, &record)?;
        }

        Ok(())
    }

    fn path(&self, id: &PaperId) -> io::Result<PathBuf> {
        let filename = format!("{}.json", paper_files::file_stem(id)?);

        Ok(self.directory.join(filename))
    }

    fn write_record(&self, path: &Path, record: &SavedPaper) -> io::Result<()> {
        fs::create_dir_all(&self.directory)?;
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
    let record = serde_json::from_reader(BufReader::new(file))?;

    Ok(record)
}
