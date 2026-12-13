use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use tempfile::NamedTempFile;

use super::{PaperNotes, editions, publish};
use crate::library::{Library, SavedPaper};
use crate::paper::PaperId;

const COMPLETE: &str = ".sidecars-transferred";
const CONFLICTS: &str = "conflicts";

impl PaperNotes {
    pub(super) fn pending_source(&self) -> io::Result<Option<&Path>> {
        if self.directory.join(COMPLETE).try_exists()? {
            return Ok(None);
        }

        Ok(self.source.as_deref())
    }

    /// Run only on Notes access. Publish the completion marker last so an interrupted
    /// transfer can be retried without replacing either version of a note.
    pub(super) fn transfer(&self) -> io::Result<Vec<(PaperId, io::Error)>> {
        let Some(source) = self.pending_source()? else {
            return Ok(Vec::new());
        };

        let sidecars = editions(source)?;
        fs::create_dir_all(&self.directory)?;
        let mut failures = Vec::new();
        if !sidecars.is_empty() {
            let saved = Library::new(self.library.clone()).load()?;
            for (id, path) in sidecars {
                let entry = saved.entries().iter().find(|entry| entry.paper.id == id);
                let result = self.copy_sidecar(&id, &path, entry);
                if let Err(error) = result {
                    failures.push((id, error));
                }
            }
        }

        if failures.is_empty() {
            let marker = NamedTempFile::new_in(&self.directory)?;
            publish(marker, &self.directory.join(COMPLETE))?;
        }

        Ok(failures)
    }

    fn copy_sidecar(
        &self,
        id: &PaperId,
        source: &Path,
        entry: Option<&SavedPaper>,
    ) -> io::Result<()> {
        if let Some(entry) = entry {
            self.remember(&entry.paper)?;
        }

        let mut file = fs::File::open(source)?;
        let modified = file.metadata()?.modified()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;

        let destination = self.path(id)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;
        staged.write_all(&bytes)?;
        staged.as_file().set_modified(modified)?;
        publish(staged, &destination)?;

        if fs::read(destination)? != bytes {
            let directory = self.directory.join(CONFLICTS);
            fs::create_dir_all(&directory)?;
            let conflict = directory.join(super::filename(id)?);
            let mut copy = NamedTempFile::new_in(directory)?;
            copy.write_all(&bytes)?;
            publish(copy, &conflict)?;
            if fs::read(&conflict)? != bytes {
                return Err(io::Error::other(format!(
                    "Conflicting notes for {id} at {}",
                    conflict.display()
                )));
            }
        }

        if fs::read(source)? != bytes {
            return Err(io::Error::other(format!(
                "Notes for {id} changed during transfer"
            )));
        }

        Ok(())
    }

    pub fn conflicts(&self) -> io::Result<Vec<PaperId>> {
        let entries = editions(&self.directory.join(CONFLICTS))?;
        Ok(entries.into_iter().map(|(id, _)| id).collect())
    }

    pub(crate) fn conflict(&self, id: &PaperId) -> io::Result<bool> {
        self.directory
            .join(CONFLICTS)
            .join(super::filename(id)?)
            .try_exists()
    }
}
