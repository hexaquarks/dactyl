use std::fs::{self, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use pulldown_cmark::{Event, Parser, Tag};
use tempfile::{Builder, NamedTempFile};
use uuid::Uuid;

use crate::markdown;
use crate::projects::ProjectId;

const NOTEBOOK_FILE: &str = "notebook.md";
const WRITE_LOCK_FILE: &str = ".notebook.lock";
const RECOVERY_FILE_PREFIX: &str = ".dactyl-notebook-";
const TRANSFER_MARKER_PREFIX: &str = "<!-- dactyl-transfer:";
const TRANSFER_MARKER_SUFFIX: &str = " -->";

pub(super) fn path(library_dir: &Path, project: ProjectId) -> PathBuf {
    library_dir
        .join("workspace")
        .join("projects")
        .join(project.to_string())
        .join(NOTEBOOK_FILE)
}

pub(super) fn load(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn save(path: &Path, baseline: Option<&str>, text: &str) -> io::Result<()> {
    with_write_lock(path, || replace_if_unchanged(path, baseline, text))
}

pub(super) fn append(path: &Path, transfer: Uuid, markdown: &str) -> io::Result<String> {
    with_write_lock(path, || {
        let current = load(path)?;
        let text = append_to_text(current.as_deref().unwrap_or_default(), transfer, markdown)?;

        if current.as_deref() != Some(text.as_str()) {
            replace_if_unchanged(path, current.as_deref(), &text)?;
        }

        Ok(text)
    })
}

pub(super) fn append_to_text(text: &str, transfer: Uuid, markdown: &str) -> io::Result<String> {
    // Store the marker with the capture so retries still recognize it after restarting.
    let marker = format!("{TRANSFER_MARKER_PREFIX}{transfer}{TRANSFER_MARKER_SUFFIX}");
    if text.lines().any(|line| line == marker) {
        return Ok(text.to_owned());
    }

    let separator = if text.is_empty() || text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };

    let mut combined = text.to_owned();
    combined.push_str(separator);

    let marker_start = combined.len();
    combined.push_str(&marker);
    combined.push('\n');
    let marker_range = marker_start..combined.len();

    combined.push('\n');
    combined.push_str(markdown);
    if !combined.ends_with('\n') {
        combined.push('\n');
    }

    // A marker inside an earlier HTML block can still produce its own HTML line event.
    let standalone_marker = Parser::new_ext(&combined, markdown::parser_options())
        .into_offset_iter()
        .any(|(event, range)| {
            matches!(event, Event::Start(Tag::HtmlBlock)) && range == marker_range
        });

    if !standalone_marker {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Close the open Markdown code fence or HTML block before retrying",
        ));
    }

    Ok(combined)
}

pub(super) fn is_transfer_marker(line: &str) -> bool {
    let Some(transfer) = line
        .strip_prefix(TRANSFER_MARKER_PREFIX)
        .and_then(|marker| marker.strip_suffix(TRANSFER_MARKER_SUFFIX))
    else {
        return false;
    };

    Uuid::try_parse(transfer).is_ok()
}

pub(super) fn recover(path: &Path, text: &str) -> io::Result<PathBuf> {
    let mut builder = Builder::new();
    builder.prefix(RECOVERY_FILE_PREFIX).suffix(".md");

    let write_copy = |directory: &Path| -> io::Result<PathBuf> {
        let mut recovery = builder.tempfile_in(directory)?;

        recovery.write_all(text.as_bytes())?;
        recovery.as_file().sync_all()?;

        let (_, copy) = recovery.keep().map_err(|error| error.error)?;
        Ok(copy)
    };

    write_copy(project_directory(path)).or_else(|_| write_copy(&std::env::temp_dir()))
}

fn with_write_lock<T>(path: &Path, write: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    fs::create_dir_all(project_directory(path))?;

    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_file_name(WRITE_LOCK_FILE))?;

    // Return a retryable error while another process is writing this notebook.
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "notebook is locked by another process",
        ),
        TryLockError::Error(error) => error,
    })?;

    let result = write();

    // Release the lock even if a child process briefly inherited the file descriptor.
    let unlocked = lock.unlock();
    let value = result?;
    unlocked?;

    Ok(value)
}

fn replace_if_unchanged(path: &Path, baseline: Option<&str>, text: &str) -> io::Result<()> {
    let mut staged = NamedTempFile::new_in(project_directory(path))?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;

    // Check right before replacing the file in case an external editor wrote while we staged it.
    let current = load(path)?;
    if current.as_deref() == Some(text) {
        return Ok(());
    }

    if current.as_deref() != baseline {
        return Err(io::Error::other("notebook changed on disk"));
    }

    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn project_directory(path: &Path) -> &Path {
    path.parent()
        .expect("the notebook path has a project directory")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use crate::projects::{ProjectCommand, Projects};

    use super::*;

    #[test]
    fn opens_and_saves_markdown_under_the_project_id() {
        let library = TempDir::new().unwrap();
        let project = Projects::default()
            .apply(ProjectCommand::Create {
                name: "Notebook fixture".into(),
                papers: Vec::new(),
            })
            .unwrap();
        let notebook = path(library.path(), project);

        let expected = library
            .path()
            .join(format!("workspace/projects/{project}/notebook.md"));
        assert_eq!(notebook, expected);
        assert_eq!(load(&notebook).unwrap(), None);

        let markdown = "# Arguments\n\nβ evaluation\n\n";
        save(&notebook, None, markdown).unwrap();
        assert_eq!(load(&notebook).unwrap().as_deref(), Some(markdown));
    }

    #[test]
    fn rejects_conflicting_save_without_changing_the_external_copy() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("notebook.md");
        fs::write(&notebook, "Common baseline\n").unwrap();
        let baseline = load(&notebook).unwrap();

        let external = "External edits\r\n";
        fs::write(&notebook, external).unwrap();

        let draft = "Draft edits\n";
        let result = save(&notebook, baseline.as_deref(), draft);
        assert!(result.is_err());
        assert_eq!(fs::read(&notebook).unwrap(), external.as_bytes());

        save(&notebook, Some(external), draft).unwrap();
        assert_eq!(load(&notebook).unwrap().as_deref(), Some(draft));
    }

    #[test]
    fn operations_return_would_block_while_the_project_lock_is_held() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("notebook.md");
        let baseline = "Current content\n";
        fs::write(&notebook, baseline).unwrap();
        let lock = fs::File::create(notebook.with_file_name(".notebook.lock")).unwrap();
        lock.try_lock().unwrap();

        let draft = "Pending content\n";
        let transfer = Uuid::new_v4();
        let save_result = save(&notebook, Some(baseline), draft);
        let append_result = append(&notebook, transfer, "New excerpt");

        assert_eq!(save_result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(append_result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read_to_string(&notebook).unwrap(), baseline);

        lock.unlock().unwrap();
        save(&notebook, Some(baseline), draft).unwrap();
        assert_eq!(load(&notebook).unwrap().as_deref(), Some(draft));
    }

    #[test]
    fn retries_only_append_a_transfer_once_across_notebook_reloads() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("notebook.md");
        let baseline = "External notebook text\r\n";
        fs::write(&notebook, baseline).unwrap();

        let transfer = Uuid::new_v4();
        let excerpt = "## Evidence\n\nAn excerpt.";
        let first = append(&notebook, transfer, excerpt).unwrap();
        assert!(first.starts_with(baseline));
        assert_eq!(first.matches(excerpt).count(), 1);
        assert_eq!(load(&notebook).unwrap().as_deref(), Some(first.as_str()));

        let retry = append(&notebook, transfer, excerpt).unwrap();
        assert_eq!(retry, first);

        let second = append(&notebook, Uuid::new_v4(), excerpt).unwrap();
        assert!(second.starts_with(&first));
        assert_eq!(second.matches(excerpt).count(), 2);
        assert_eq!(load(&notebook).unwrap().as_deref(), Some(second.as_str()));
    }

    #[test]
    fn rejects_append_when_an_unclosed_code_fence_would_swallow_the_citation() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("notebook.md");
        let open_fence = "# Findings\n\n~~~text\nExperimental observations\n";
        fs::write(&notebook, open_fence).unwrap();

        let transfer = Uuid::new_v4();
        let destination = "dactyl://arxiv/2611.34934/v1?p=7";
        let excerpt = format!("## Evidence\n\n[Paper, p. 7]({destination})");
        let error = append(&notebook, transfer, &excerpt).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&notebook).unwrap(), open_fence.as_bytes());

        let closed_fence = format!("{open_fence}~~~\n");
        fs::write(&notebook, &closed_fence).unwrap();
        let appended = append(&notebook, transfer, &excerpt).unwrap();

        assert!(appended.starts_with(&closed_fence));
        assert!(appended.contains(&excerpt));

        let has_citation = Parser::new_ext(&appended, markdown::parser_options()).any(|event| {
            matches!(event, Event::Start(Tag::Link { dest_url, .. }) if dest_url.as_ref() == destination)
        });
        assert!(has_citation);
    }

    #[test]
    fn rejects_append_when_the_marker_would_close_an_earlier_html_comment() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("notebook.md");
        let open_comment = "# β Findings\r\n\r\n<!-- Unfinished comment\r\n";
        fs::write(&notebook, open_comment).unwrap();

        let excerpt = "## Evidence\n\n[Paper, p. 2](dactyl://arxiv/2611.34934/v1?p=2)";
        let error = append(&notebook, Uuid::new_v4(), excerpt).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&notebook).unwrap(), open_comment.as_bytes());
    }

    #[test]
    fn appends_to_a_pending_draft_without_replacing_existing_bytes() {
        let transfer = Uuid::new_v4();
        let draft = "Uncommitted paragraph";
        let excerpt = "## Finding\n\nExcerpt\n";

        let combined = append_to_text(draft, transfer, excerpt).unwrap();
        assert!(combined.starts_with("Uncommitted paragraph\n\n"));
        assert!(combined.ends_with(excerpt));
        assert_eq!(
            append_to_text(&combined, transfer, excerpt).unwrap(),
            combined
        );
    }

    #[test]
    fn recognizes_only_standalone_transfer_comments_as_markers() {
        let transfer = Uuid::new_v4();
        let marker = format!("<!-- dactyl-transfer:{transfer} -->");

        assert!(is_transfer_marker(&marker));
        assert!(!is_transfer_marker("<!-- dactyl-transfer:example -->"));
        assert!(!is_transfer_marker(&format!("Note about {marker}")));
    }

    #[test]
    fn keeps_draft_recovery_separate_from_the_notebook() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("notebook.md");
        let external = "External notebook text\n";
        fs::write(&notebook, external).unwrap();

        let draft = "Uncommitted edits\n";
        let copy = recover(&notebook, draft).unwrap();

        assert_eq!(copy.parent(), notebook.parent());
        assert_ne!(copy, notebook);
        assert_eq!(fs::read_to_string(copy).unwrap(), draft);
        assert_eq!(fs::read_to_string(notebook).unwrap(), external);
    }

    #[test]
    fn keeps_recovery_in_the_temp_directory_when_the_project_directory_is_missing() {
        let library = TempDir::new().unwrap();
        let notebook = library.path().join("unknown").join("notebook.md");
        let draft = "Recovery copy\n";

        let copy = recover(&notebook, draft).unwrap();
        let parent = copy.parent().map(Path::to_path_buf);
        let contents = fs::read_to_string(&copy);
        fs::remove_file(copy).unwrap();

        assert_eq!(parent, Some(std::env::temp_dir()));
        assert_eq!(contents.unwrap(), draft);
    }
}
