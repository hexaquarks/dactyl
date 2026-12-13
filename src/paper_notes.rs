mod transfer;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;
use time::OffsetDateTime;

use crate::paper::{Paper, PaperId};
use crate::paper_files;

const MAX_EXCERPT_CHARS: usize = 160;
const SUFFIX: &str = ".notes.md";

#[derive(Clone, Debug)]
pub struct PaperNote {
    pub paper: Paper,
    pub modified_at: OffsetDateTime,
    pub markdown: String,
}

#[derive(Clone)]
pub struct PaperNotes {
    library: PathBuf,
    directory: PathBuf,
    source: Option<PathBuf>,
}

impl PaperNotes {
    pub fn new(library: &Path) -> Self {
        Self {
            library: library.to_owned(),
            directory: library.join("notes"),
            source: None,
        }
    }

    pub fn with_profile(library: &Path, pdf: &Path) -> Self {
        let mut store = Self::new(library);
        store.set_transfer_source(pdf);
        store
    }

    pub(crate) fn set_transfer_source(&mut self, pdf: &Path) {
        self.source = Some(pdf.to_owned());
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn path(&self, id: &PaperId) -> io::Result<PathBuf> {
        Ok(self.directory.join(filename(id)?))
    }

    pub fn read(&self, id: &PaperId) -> io::Result<Option<String>> {
        for (failed_id, error) in self.transfer()? {
            if failed_id == *id {
                return Err(error);
            }
        }

        read_markdown(&self.path(id)?)
    }

    /// The queue can show an excerpt before Notes has been opened.
    pub(crate) fn excerpt_path(&self, id: &PaperId) -> io::Result<PathBuf> {
        let path = self.path(id)?;
        if !path.try_exists()?
            && let Some(source) = self.pending_source()?
        {
            return Ok(source.join(filename(id)?));
        }

        Ok(path)
    }

    /// Indicators must not trigger a transfer or load the full text of every note.
    pub fn ids(&self) -> io::Result<HashSet<PaperId>> {
        Ok(self.excerpts()?.into_keys().collect())
    }

    /// Reuse the indicator scan, which already reads through the first nonblank line.
    pub(crate) fn excerpts(&self) -> io::Result<HashMap<PaperId, String>> {
        let mut paths: HashMap<_, _> = editions(&self.directory)?.into_iter().collect();
        if let Some(source) = self.pending_source()? {
            // A blank library note also takes precedence over an older cached copy.
            for (id, path) in editions(source)? {
                paths.entry(id).or_insert(path);
            }
        }

        let mut excerpts = HashMap::new();
        for (id, path) in paths {
            if let Ok(Some(line)) = first_excerpt(&path) {
                excerpts.insert(id, line);
            }
        }

        Ok(excerpts)
    }

    pub fn list(&self) -> io::Result<Vec<PaperNote>> {
        self.list_with_warnings().map(|(notes, _)| notes)
    }

    pub fn list_with_warnings(&self) -> io::Result<(Vec<PaperNote>, Vec<String>)> {
        let mut warnings = Vec::new();
        for (id, error) in self.transfer()? {
            warnings.push(format!("Could not transfer {id}. {error}"));
        }
        for id in self.conflicts()? {
            warnings.push(format!("Conflicting copy of {id} kept in notes/conflicts"));
        }

        let mut notes = Vec::new();
        for (id, path) in editions(&self.directory)? {
            let (markdown, modified_at) = match read_entry(&path) {
                Ok(entry) => entry,
                Err(error) => {
                    warnings.push(format!("Could not read notes for {id}. {error}"));
                    continue;
                }
            };
            if markdown.trim().is_empty() {
                continue;
            }

            let paper = match self.metadata(&id) {
                Ok(Some(paper)) => paper,
                Ok(None) => unidentified_paper(id),
                Err(error) => {
                    warnings.push(format!("Could not read metadata for {id}. {error}"));
                    unidentified_paper(id)
                }
            };
            notes.push(PaperNote {
                paper,
                modified_at,
                markdown,
            });
        }

        Ok((notes, warnings))
    }

    fn metadata(&self, id: &PaperId) -> io::Result<Option<Paper>> {
        let path = self.path(id)?.with_extension("json");
        if !path.try_exists()? {
            return Ok(None);
        }

        let paper: Paper = serde_json::from_reader(fs::File::open(path)?)?;
        if paper.id != *id {
            return Err(io::Error::other("Edition does not match the file name"));
        }

        Ok(Some(paper))
    }

    pub(crate) fn remember(&self, paper: &Paper) -> io::Result<()> {
        let path = self.path(&paper.id)?.with_extension("json");
        if path.try_exists()? {
            return Ok(());
        }

        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(&mut staged, paper)?;
        publish(staged, &path)
    }
}

fn read_entry(path: &Path) -> io::Result<(String, OffsetDateTime)> {
    let mut file = fs::File::open(path)?;
    let mut markdown = String::new();
    file.read_to_string(&mut markdown)?;
    let modified = file.metadata()?.modified()?;

    Ok((markdown, modified.into()))
}

// An unbookmarked sidecar may be the only surviving record of this edition.
fn unidentified_paper(id: PaperId) -> Paper {
    Paper {
        title: id.to_string(),
        pdf_url: format!("https://arxiv.org{}", id.pdf_path()),
        id,
        authors: Vec::new(),
        categories: Vec::new(),
        summary: String::new(),
        published_at: None,
    }
}

pub(crate) fn read_markdown(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn filename(id: &PaperId) -> io::Result<String> {
    Ok(format!("{}{SUFFIX}", paper_files::file_stem(id)?))
}

fn edition(name: &str) -> Option<PaperId> {
    let stem = name.strip_suffix(SUFFIX)?;
    let (archive, version) = stem.rsplit_once('v')?;
    let id = PaperId::new(archive.replace('_', "/"), version.parse().ok()?);

    // Only accept a reversible filename produced by Dactyl, including archive IDs.
    (filename(&id).ok()? == name).then_some(id)
}

fn editions(directory: &Path) -> io::Result<Vec<(PaperId, PathBuf)>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };

    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(id) = entry.file_name().to_str().and_then(edition)
            && entry.file_type()?.is_file()
        {
            files.push((id, entry.path()));
        }
    }

    Ok(files)
}

fn first_excerpt(path: &Path) -> io::Result<Option<String>> {
    use std::io::{BufRead, BufReader};

    for line in BufReader::new(fs::File::open(path)?).lines() {
        let line = line?;
        let text = line.trim();
        if text.is_empty() {
            continue;
        }

        let mut chars = text.chars().filter(|ch| !ch.is_control());
        let mut excerpt: String = chars.by_ref().take(MAX_EXCERPT_CHARS).collect();
        if chars.next().is_some() {
            excerpt.push('…');
        }

        return Ok(Some(excerpt));
    }

    Ok(None)
}

fn publish(staged: NamedTempFile, path: &Path) -> io::Result<()> {
    staged.as_file().sync_all()?;
    match staged.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}
