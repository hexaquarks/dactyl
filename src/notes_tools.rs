use std::fs::{self, OpenOptions, TryLockError};
use std::io::{self, Seek, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::{Builder, NamedTempFile};

use crate::workspace::{NotesRequest, NotesTool};

const EDITOR: &str = "nvim";
const PREVIEWER: &str = "glow";
const PAGER: &str = "less";
const WRITE_LOCK_FILE: &str = ".notes.lock";
const DRAFT_FILENAME: &str = "draft.notes.md";
const SNAPSHOT_FILENAME: &str = "autosave.md";
const AUTOSAVE_POLL_INTERVAL: Duration = Duration::from_millis(75);
const MAX_PREVIEW_WIDTH: u16 = 80;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const EDITOR_STOP_FILE: &str = "editor.stop";

const AUTOSAVE_SCRIPT: &str = include_str!("notes_autosave.lua");

pub fn run(
    request: &NotesRequest,
    columns: u16,
    shutdown: &AtomicBool,
    input: Stdio,
) -> io::Result<()> {
    let saved = read_sidecar(&request.path).map_err(|error| failure("load notes", error))?;

    match request.tool {
        NotesTool::Edit => edit(&request.path, saved, shutdown, input),
        NotesTool::Preview => preview(saved.as_deref().unwrap_or_default(), columns, shutdown),
    }
}

fn edit(
    path: &Path,
    mut saved: Option<String>,
    shutdown: &AtomicBool,
    input: Stdio,
) -> io::Result<()> {
    let parent = path.parent().expect("the PDF cache path has a parent");
    let staging = Builder::new().prefix(".dactyl-notes-").tempdir_in(parent)?;
    let draft = staging.path().join(DRAFT_FILENAME);
    let script = staging.path().join("autosave.lua");
    let snapshot = staging.path().join(SNAPSHOT_FILENAME);
    let stop_file = staging.path().join(EDITOR_STOP_FILE);
    fs::write(&draft, saved.as_deref().unwrap_or_default())?;
    fs::write(&script, AUTOSAVE_SCRIPT)?;

    let mut editor = Command::new(EDITOR)
        .args(["-u", "NONE", "-i", "NONE", "-n", "-S"])
        .arg(script)
        .arg("--")
        .arg(&draft)
        .stdin(input)
        .spawn()
        .map_err(|error| launch_error(EDITOR, error))?;

    let outcome = wait_for_tool(&mut editor, shutdown, Some(&stop_file), || {
        // Neovim publishes snapshots only after it has finished writing the draft.
        let _ = save_draft(path, &snapshot, &mut saved);
    })
    .and_then(|status| {
        check_exit(EDITOR, status)?;
        // A completed draft can outlive a failed snapshot publication.
        save_draft(path, &draft, &mut saved)
    });

    if let Err(error) = outcome {
        let recovery = staging.keep().join(DRAFT_FILENAME);
        return Err(io::Error::new(
            error.kind(),
            format!("{error}. Draft kept at {}", recovery.display()),
        ));
    }

    Ok(())
}

fn save_draft(path: &Path, draft: &Path, saved: &mut Option<String>) -> io::Result<()> {
    let Some(text) = read_sidecar(draft).map_err(|error| failure("read notes draft", error))?
    else {
        return Ok(());
    };
    if text == saved.as_deref().unwrap_or_default() {
        return Ok(());
    }

    write_sidecar(path, &text, saved.as_deref()).map_err(|error| failure("save notes", error))?;
    *saved = Some(text);

    Ok(())
}

fn wait_for_tool(
    child: &mut Child,
    shutdown: &AtomicBool,
    editor_stop_file: Option<&Path>,
    mut while_running: impl FnMut(),
) -> io::Result<ExitStatus> {
    let mut shutdown_started = None;
    let mut asked_to_stop = false;

    loop {
        while_running();
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }

        if shutdown.load(Ordering::Relaxed) {
            let started = shutdown_started.get_or_insert_with(Instant::now);
            if started.elapsed() >= SHUTDOWN_GRACE {
                let _ = child.kill();
                return child.wait();
            }

            if !asked_to_stop {
                asked_to_stop = match editor_stop_file {
                    Some(path) => fs::write(path, []).is_ok(),
                    None => {
                        signal_shutdown(child);
                        true
                    }
                };
            }
        }

        thread::sleep(AUTOSAVE_POLL_INTERVAL);
    }
}

fn signal_shutdown(child: &mut Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;

        if let Ok(pid) = i32::try_from(child.id()) {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        }
    }

    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

fn preview(markdown: &str, columns: u16, shutdown: &AtomicBool) -> io::Result<()> {
    if markdown.trim().is_empty() {
        return Err(io::Error::other("No notes to preview"));
    }

    let staging = tempfile::tempdir()?;
    let path = staging.path().join(DRAFT_FILENAME);
    fs::write(&path, markdown)?;
    fs::write(staging.path().join("glow.yml"), "{}")?;

    let width = columns.clamp(1, MAX_PREVIEW_WIDTH).to_string();
    let mut rendered = tempfile::tempfile()?;
    let mut glow = Command::new(PREVIEWER)
        .args(["--style", "dark", "--width", &width, "--"])
        .arg(path)
        .env("GLOW_CONFIG_HOME", staging.path())
        .env("GLOW_PAGER", "false")
        .env("GLOW_TUI", "false")
        .stdin(Stdio::null())
        .stdout(rendered.try_clone()?)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| launch_error(PREVIEWER, error))?;

    let status = wait_for_tool(&mut glow, shutdown, None, || {})?;
    if shutdown.load(Ordering::Relaxed) {
        return Ok(());
    }

    check_exit(PREVIEWER, status)?;
    rendered.rewind()?;
    let mut pager = Command::new(PAGER)
        .arg("-R")
        .stdin(rendered)
        .env_remove("LESS")
        .spawn()
        .map_err(|error| launch_error(PAGER, error))?;

    let status = wait_for_tool(&mut pager, shutdown, None, || {})?;
    if shutdown.load(Ordering::Relaxed) {
        return Ok(());
    }

    check_exit(PAGER, status)
}

fn read_sidecar(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_sidecar(path: &Path, text: &str, saved_text: Option<&str>) -> io::Result<()> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_file_name(WRITE_LOCK_FILE))?;

    // The lock covers the comparison and replacement across Dactyl sessions.
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "Notes are locked by another process",
        ),
        TryLockError::Error(error) => error,
    })?;

    replace_sidecar_if_unchanged(path, text, saved_text)
}

fn replace_sidecar_if_unchanged(
    path: &Path,
    text: &str,
    saved_text: Option<&str>,
) -> io::Result<()> {
    let current_text = read_sidecar(path)?;
    if current_text.as_deref() == Some(text) {
        return Ok(());
    }
    if current_text.as_deref() != saved_text {
        return Err(io::Error::other("Notes changed on disk"));
    }

    let directory = path.parent().expect("the PDF cache path has a parent");
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;

    Ok(())
}

fn launch_error(tool: &str, error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        return io::Error::new(error.kind(), format!("Install {tool} to use this action"));
    }

    failure(&format!("start {tool}"), error)
}

fn check_exit(tool: &str, status: ExitStatus) -> io::Result<()> {
    if !status.success() {
        return Err(io::Error::other(format!("{tool} ended with {status}")));
    }

    Ok(())
}

fn failure(action: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("Could not {action}. {error}"))
}
