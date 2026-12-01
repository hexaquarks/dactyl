use std::cell::RefCell;
use std::fs::{self, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::{Frame, layout::Rect, style::Style};
use ratatui_textarea::{TextArea, WrapMode};
use tempfile::NamedTempFile;

use crate::theme;

use super::view::draw_empty_state;

const AUTOSAVE_DELAY: Duration = Duration::from_millis(350);
const SIDECAR_EXTENSION: &str = "notes.md";
const WRITE_LOCK_FILE: &str = ".notes.lock";

#[derive(Default)]
pub(super) struct Notes {
    pub(super) visible: bool,
    draft: Option<Draft>,
}

struct Draft {
    path: PathBuf,
    editor: io::Result<Editor>,
    save: SaveState,
}

struct Editor {
    widget: RefCell<TextArea<'static>>,
    saved_text: Option<String>,
}

enum SaveState {
    Clean,
    Pending(Instant),
    Failed(io::Error),
}

impl Notes {
    pub(super) fn attach(&mut self, pdf_path: &Path) {
        if !self.visible || self.draft.is_some() {
            return;
        }

        let path = pdf_path.with_extension(SIDECAR_EXTENSION);
        let editor = read_editor(&path);
        self.draft = Some(Draft {
            path,
            editor,
            save: SaveState::Clean,
        });
    }

    pub(super) fn detach(&mut self) {
        self.draft = None;
    }

    pub(super) fn has_editor(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|draft| draft.editor.is_ok())
    }

    pub(super) fn handle_paste(&mut self, text: &str) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        let Ok(editor) = &mut draft.editor else {
            return;
        };

        let markdown = clipboard_markdown(text);
        if !markdown.is_empty() && editor.widget.get_mut().insert_str(markdown) {
            draft.save = SaveState::Pending(Instant::now() + AUTOSAVE_DELAY);
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> bool {
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc) {
            return false;
        }

        if let Some(draft) = &mut self.draft {
            if (key.code, key.modifiers) == (KeyCode::Char('s'), KeyModifiers::CONTROL) {
                if draft.editor.is_err() {
                    draft.editor = read_editor(&draft.path);
                } else {
                    let _ = draft.flush();
                }
            } else if let Ok(editor) = &mut draft.editor
                && editor.widget.get_mut().input(key)
            {
                draft.save = SaveState::Pending(Instant::now() + AUTOSAVE_DELAY);
            }
        }

        true
    }

    pub(super) fn scroll(&mut self, mouse: MouseEvent) {
        if let Some(draft) = &mut self.draft
            && let Ok(editor) = &mut draft.editor
        {
            editor.widget.get_mut().input(mouse);
        }
    }

    pub(super) fn poll(&mut self, now: Instant) -> bool {
        let Some(draft) = &mut self.draft else {
            return false;
        };
        if !matches!(draft.save, SaveState::Pending(deadline) if now >= deadline) {
            return false;
        }

        let _ = draft.flush();
        true
    }

    pub(super) fn flush(&mut self) -> io::Result<()> {
        if let Some(draft) = &mut self.draft {
            draft.flush()?;
        }

        Ok(())
    }

    pub(super) fn error(&self) -> Option<String> {
        let draft = self.draft.as_ref()?;
        if let SaveState::Failed(error) = &draft.save {
            return Some(save_error(error));
        }
        if self.visible
            && let Err(error) = &draft.editor
        {
            return Some(format!("Could not load notes: {error}"));
        }

        None
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let Some(draft) = &self.draft else {
            draw_empty_state(frame, area, "Open a paper to edit notes");
            return;
        };
        let Ok(editor) = &draft.editor else {
            return;
        };

        let mut widget = editor.widget.borrow_mut();
        let cursor = if focused {
            Style::default().fg(theme::BACKGROUND).bg(theme::ACCENT)
        } else {
            Style::default()
        };
        widget.set_cursor_style(cursor);
        frame.render_widget(&*widget, area);
    }
}

impl Draft {
    fn flush(&mut self) -> io::Result<()> {
        if matches!(self.save, SaveState::Clean) {
            return Ok(());
        }

        let editor = self
            .editor
            .as_mut()
            .expect("only a loaded editor can be dirty");
        let text = editor.widget.get_mut().lines().join("\n");
        let saved_text = editor.saved_text.as_deref();
        if text == saved_text.unwrap_or_default() {
            self.save = SaveState::Clean;
            return Ok(());
        }

        if let Err(error) = write_sidecar(&self.path, &text, saved_text) {
            let result = io::Error::new(error.kind(), save_error(&error));
            self.save = SaveState::Failed(error);
            return Err(result);
        }

        editor.saved_text = Some(text);
        self.save = SaveState::Clean;
        Ok(())
    }
}

fn clipboard_markdown(text: &str) -> String {
    let mut markdown = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();

    while let Some(character) = characters.next() {
        match character {
            // Some terminals send clipboard line breaks as CR. The editor stores LF.
            '\r' => {
                characters.next_if_eq(&'\n');
                markdown.push('\n');
            }
            '\n' | '\t' => markdown.push(character),
            character if !character.is_control() => markdown.push(character),
            _ => {}
        }
    }

    markdown
}

fn read_editor(path: &Path) -> io::Result<Editor> {
    let saved_text = read_sidecar(path)?;
    let text = saved_text.as_deref().unwrap_or_default();
    // Keep empty lines, including the final newline, when reopening a Markdown file.
    let lines = text.split('\n').map(str::to_owned).collect();
    let mut widget = TextArea::new(lines);
    widget.set_style(theme::text());
    widget.set_cursor_line_style(Style::default());
    widget.set_wrap_mode(WrapMode::WordOrGlyph);

    Ok(Editor {
        widget: RefCell::new(widget),
        saved_text,
    })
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

    // Hold the lock through replacement, but never wait for it on the UI thread.
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "notes are locked by another process",
        ),
        TryLockError::Error(error) => error,
    })?;

    let result = replace_sidecar_if_unchanged(path, text, saved_text);

    // A child starting during a save can still hold a copy of this file descriptor.
    // Release the lock as soon as the save finishes, even if that copy is still open.
    let unlocked = lock.unlock();
    result.and(unlocked)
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
        return Err(io::Error::other("notes changed on disk"));
    }

    let directory = path.parent().expect("the PDF cache path has a parent");
    let mut staged = NamedTempFile::new_in(directory)?;

    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;

    Ok(())
}

fn save_error(error: &io::Error) -> String {
    format!("Could not save notes: {error}")
}
