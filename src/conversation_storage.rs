use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::paper::PaperId;
use crate::paper_files;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompletedTurn {
    pub question: String,
    /// Final Markdown, including any Dactyl citation rows and evidence limits.
    pub answer: String,
    /// One-based physical PDF pages already checked against the request's evidence.
    pub cited_pages: Vec<usize>,
}

pub struct ConversationStorage {
    directory: PathBuf,
}

impl ConversationStorage {
    pub fn new(library_directory: &Path) -> Self {
        Self {
            directory: library_directory.join("conversations"),
        }
    }

    /// Load the exact version's completed turns. A paper without a checkpoint has no saved turns.
    pub fn load(&self, id: &PaperId) -> io::Result<Vec<CompletedTurn>> {
        read_turns(&self.path(id)?, id)
    }

    pub(crate) fn load_for_pdf(
        &self,
        id: &PaperId,
        page_count: usize,
    ) -> io::Result<Vec<CompletedTurn>> {
        let turns = self.load(id)?;
        let outside_pdf = turns
            .iter()
            .flat_map(|turn| &turn.cited_pages)
            .any(|&page| page > page_count);

        if outside_pdf {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "A saved citation is outside this PDF",
            ));
        }

        Ok(turns)
    }

    /// Checkpoint the full completed transcript after the library confirms the paper was saved.
    /// Identical or older snapshots are safe to retry. Reload after an AlreadyExists conflict.
    pub fn checkpoint(&self, id: &PaperId, turns: &[CompletedTurn]) -> io::Result<()> {
        self.checkpoint_with_lock(id, turns, fs::File::lock)
    }

    pub(crate) fn try_checkpoint(&self, id: &PaperId, turns: &[CompletedTurn]) -> io::Result<()> {
        self.checkpoint_with_lock(id, turns, |lock| lock.try_lock().map_err(Into::into))
    }

    fn checkpoint_with_lock(
        &self,
        id: &PaperId,
        turns: &[CompletedTurn],
        acquire: impl FnOnce(&fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        let path = self.path(id)?;
        validate_turns(turns, io::ErrorKind::InvalidInput)?;

        // Hold the lock across the comparison and replacement so a concurrent writer can't lose turns.
        let lock = self.open_lock()?;
        acquire(&lock)?;

        let saved_turns = read_turns(&path, id)?;

        if saved_turns.starts_with(turns) {
            return Ok(());
        }
        if !turns.starts_with(&saved_turns) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Saved conversation for {id} has different completed turns"),
            ));
        }

        self.write_transcript(&path, id, turns)
    }

    fn path(&self, id: &PaperId) -> io::Result<PathBuf> {
        let filename = format!("{}.json", paper_files::file_stem(id)?);

        Ok(self.directory.join(filename))
    }

    fn open_lock(&self) -> io::Result<fs::File> {
        fs::create_dir_all(&self.directory)?;
        let path = self.directory.join(".lock");
        check_regular_file(&path)?;

        fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    }

    fn write_transcript(
        &self,
        path: &Path,
        id: &PaperId,
        turns: &[CompletedTurn],
    ) -> io::Result<()> {
        let transcript = Transcript {
            paper_id: id.clone(),
            turns: turns.to_vec(),
        };
        let data = serde_json::to_vec(&transcript)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;

        staged.write_all(&data)?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;

        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Transcript {
    paper_id: PaperId,
    turns: Vec<CompletedTurn>,
}

fn read_turns(path: &Path, id: &PaperId) -> io::Result<Vec<CompletedTurn>> {
    check_regular_file(path)?;

    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let transcript: Transcript = serde_json::from_slice(&data)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

    if transcript.paper_id != *id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Saved conversation for {id} belongs to {}",
                transcript.paper_id
            ),
        ));
    }

    validate_turns(&transcript.turns, io::ErrorKind::InvalidData)?;
    Ok(transcript.turns)
}

fn check_regular_file(path: &Path) -> io::Result<()> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a regular conversation file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn validate_turns(turns: &[CompletedTurn], error_kind: io::ErrorKind) -> io::Result<()> {
    for turn in turns {
        if turn.question.trim().is_empty() || turn.answer.trim().is_empty() {
            return Err(io::Error::new(
                error_kind,
                "A completed turn must have a question and an answer",
            ));
        }

        let unsafe_question = turn
            .question
            .chars()
            .any(|character| !matches!(character, '\n' | '\t') && character.is_control());
        let unsafe_answer = turn
            .answer
            .chars()
            .any(|character| character != '\n' && character.is_control());
        if unsafe_question || unsafe_answer {
            return Err(io::Error::new(
                error_kind,
                "A completed turn contains terminal control characters",
            ));
        }

        if turn.cited_pages.contains(&0) {
            return Err(io::Error::new(
                error_kind,
                "Physical PDF page numbers start at one",
            ));
        }
    }

    Ok(())
}
