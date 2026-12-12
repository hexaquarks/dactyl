mod hybrid;

use std::cell::RefCell;
use std::fs::{self, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::Line,
    widgets::{Paragraph, Wrap},
};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};
use tempfile::{Builder, NamedTempFile};

use crate::markdown::{Markdown, RowLink};
use crate::scrollbar::{ListRows, ListScroll, Scroll};
use crate::theme;
use hybrid::Hybrid;

use super::{
    keybindings::{
        EDITOR_PREVIEW_HINT, EDITOR_PREVIEW_KEY, EDITOR_RECOVERY_HINT, EDITOR_RECOVERY_KEY,
    },
    view::{below_header, draw_empty_state},
};

pub(super) const AUTOSAVE_DELAY: Duration = Duration::from_millis(350);
const SIDECAR_EXTENSION: &str = "notes.md";
const WRITE_LOCK_FILE: &str = ".notes.lock";
const RECOVERY_FILE_PREFIX: &str = ".dactyl-notes-";
const MAX_ERROR_ROWS: u16 = 3;
pub(super) const MIN_FEEDBACK_ROWS: u16 = 3;

pub(super) fn latest_excerpt(pdf_path: &Path) -> Option<String> {
    const EXCERPT_COLUMNS: usize = 160;
    let text = fs::read_to_string(pdf_path.with_extension(SIDECAR_EXTENSION)).ok()?;
    let line = text
        .lines()
        .rev()
        // The queue shows the note text without its Markdown blockquote markers.
        .map(|line| line.trim().trim_start_matches(['>', ' ', '\t']))
        .find(|line| !line.is_empty())?;
    Some(super::text::truncate(line, EXCERPT_COLUMNS))
}

#[derive(Default)]
pub(super) struct Notes {
    pub(super) visible: bool,
    draft: Option<Draft>,
    preview: Option<RefCell<Preview>>,
}

#[derive(Default)]
pub(super) struct Preview {
    source: String,
    width: u16,
    rows: Vec<PreviewRow>,
    rows_with_scrollbar: Option<Vec<PreviewRow>>,
    offset: usize,
    height: u16,
    scroll: ListScroll,
    follow_link: Option<fn(&str) -> bool>,
    link_hits: Vec<(Rect, String)>,
}

type PreviewRow = (Line<'static>, Vec<RowLink>);

struct Draft {
    path: PathBuf,
    editor: io::Result<Editor>,
    save: SaveState,
    nonempty_write: bool,
}

struct Editor {
    widget: RefCell<TextArea<'static>>,
    saved_text: Option<String>,
    hybrid: RefCell<Hybrid>,
    inserting: bool,
}

enum SaveState {
    Clean,
    Pending(Instant),
    Failed(io::Error),
    Recovered(PathBuf),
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
            nonempty_write: false,
        });
    }

    pub(super) fn detach(&mut self) {
        self.preview = None;
        self.draft = None;
    }

    pub(super) fn edit(&mut self) {
        self.preview = None;
    }

    pub(super) fn toggle_preview(&mut self) {
        if self.preview.is_some() {
            self.edit();
        } else if let Some(editor) = self
            .draft
            .as_ref()
            .and_then(|draft| draft.editor.as_ref().ok())
        {
            self.preview = Some(RefCell::new(Preview {
                source: editor.source(),
                ..Preview::default()
            }));
        }
    }

    pub(super) fn handle_paste(&mut self, text: &str) -> bool {
        if self.preview.is_some() {
            return false;
        }
        let Some(draft) = &mut self.draft else {
            return false;
        };
        let Ok(editor) = &mut draft.editor else {
            return false;
        };

        let markdown = clipboard_markdown(text);
        if !markdown.is_empty() && editor.widget.get_mut().insert_str(markdown) {
            editor.inserting = true;
            draft.save = SaveState::Pending(Instant::now() + AUTOSAVE_DELAY);
            return true;
        }

        false
    }

    pub(super) fn selection(&self) -> String {
        let Some(editor) = self
            .draft
            .as_ref()
            .and_then(|draft| draft.editor.as_ref().ok())
        else {
            return String::new();
        };
        let editor = editor.widget.borrow();
        if editor.selection_range().is_none() {
            return String::new();
        }

        // Take a snapshot so copying into a notebook does not move the Notes selection.
        let mut selection = editor.clone();
        selection.copy();

        selection.yank_text()
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> bool {
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            return false;
        }
        if (key.code, key.modifiers) == (KeyCode::Esc, KeyModifiers::NONE) {
            if self.preview.take().is_some() {
                return true;
            }

            return self
                .draft
                .as_mut()
                .and_then(|draft| draft.editor.as_mut().ok())
                .is_some_and(|editor| std::mem::take(&mut editor.inserting));
        }

        if key.modifiers == KeyModifiers::CONTROL {
            match key.code {
                KeyCode::Char(EDITOR_PREVIEW_KEY) => {
                    self.toggle_preview();
                    return true;
                }
                KeyCode::Char(EDITOR_RECOVERY_KEY) => {
                    self.recover_failed_draft();
                    return true;
                }
                _ => {}
            }
        }

        let Some(draft) = &mut self.draft else {
            return true;
        };
        if (key.code, key.modifiers) == (KeyCode::Char('s'), KeyModifiers::CONTROL) {
            if draft.editor.is_err() {
                draft.editor = read_editor(&draft.path);
            } else {
                draft.save_now();
            }
        } else if let Some(preview) = &mut self.preview {
            preview.get_mut().handle_key(key);
        } else if let Ok(editor) = &mut draft.editor
            && editor.handle_key(key)
        {
            draft.save = SaveState::Pending(Instant::now() + AUTOSAVE_DELAY);
        }

        true
    }

    pub(super) fn scroll(&mut self, mouse: MouseEvent) -> bool {
        if let Some(preview) = &mut self.preview {
            let key = if mouse.kind == MouseEventKind::ScrollDown {
                KeyCode::Down
            } else {
                KeyCode::Up
            };
            preview.get_mut().handle_key(key.into());
            return true;
        }
        if let Some(draft) = &mut self.draft
            && let Ok(editor) = &mut draft.editor
        {
            let movement = if mouse.kind == MouseEventKind::ScrollDown {
                CursorMove::Down
            } else {
                CursorMove::Up
            };
            editor.widget.get_mut().move_cursor(movement);
            return true;
        }

        false
    }

    pub(super) fn scrollbar_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(preview) = &mut self.preview else {
            return false;
        };

        preview.get_mut().scrollbar_mouse(mouse)
    }

    pub(super) fn cancel_scroll_drag(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.get_mut().scroll.cancel_drag();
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

    pub(super) fn take_nonempty_write(&mut self) -> bool {
        self.draft
            .as_mut()
            .is_some_and(|draft| std::mem::take(&mut draft.nonempty_write))
    }

    pub(super) fn recover_failed_draft(&mut self) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        let SaveState::Failed(save_error) = &draft.save else {
            return;
        };

        draft.save = match draft.write_recovery() {
            Ok(path) => SaveState::Recovered(path),
            Err(error) => SaveState::Failed(io::Error::new(
                save_error.kind(),
                format!("{save_error}. Could not keep a recovery copy: {error}"),
            )),
        };
    }

    // An I/O failure can end the terminal session without the normal quit guard.
    pub(super) fn finish(&mut self) -> io::Result<()> {
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        let Err(save_error) = draft.flush() else {
            return Ok(());
        };

        let reason = match draft.write_recovery() {
            Ok(path) => format!("{save_error}. Draft kept at {}", path.display()),
            Err(error) => format!("{save_error}. Could not keep a recovery copy: {error}"),
        };

        Err(io::Error::new(save_error.kind(), reason))
    }

    pub(super) fn error(&self) -> Option<String> {
        let draft = self.draft.as_ref()?;
        match &draft.save {
            SaveState::Failed(error) => return Some(save_error(error)),
            SaveState::Recovered(path) => {
                if path.parent() == Some(draft.directory()) {
                    let file = path.file_name().expect("recovery file has a name");
                    return Some(format!("Draft kept beside the paper as {}", file.display()));
                }

                return Some(format!("Draft kept at {}", path.display()));
            }
            _ => {}
        }
        if self.visible
            && let Err(error) = &draft.editor
        {
            return Some(format!("Could not load notes: {error}"));
        }

        None
    }

    pub(super) fn hover_action(
        &self,
        frame: &mut Frame,
        area: Rect,
        membership_error: Option<&str>,
        hover: &theme::Hover,
    ) {
        if let Some((bounds, _)) = self.action(area, membership_error) {
            hover.paint(frame, bounds);
        }
    }

    pub(super) fn action_at(
        &self,
        area: Rect,
        point: Position,
        membership_error: Option<&str>,
    ) -> bool {
        self.action(area, membership_error)
            .is_some_and(|(bounds, _)| bounds.contains(point))
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        membership_error: Option<&str>,
    ) {
        let Some(draft) = &self.draft else {
            draw_empty_state(frame, area, "Open a paper to edit notes");
            return;
        };

        let error = self.error().or_else(|| membership_error.map(str::to_owned));
        let mut body = area;
        if let Some((bounds, action)) = self.action(area, membership_error) {
            frame.render_widget(action, bounds);
            self.draw_insert_mode(frame, area, bounds, focused);

            let warning_rows = error
                .as_deref()
                .map_or(0, |message| feedback_rows(message, area.width));
            let reserved = 1 + warning_rows;
            let gap = u16::from(area.height > bounds.height + reserved);
            body = below_header(area, bounds.height + gap);
        }
        if let Some(error) = error {
            let reserved = u16::from(draft.editor.is_ok());
            let (message, rows) = error_message(error, body, reserved);
            frame.render_widget(
                message,
                Rect {
                    height: rows,
                    ..body
                },
            );
            body.y += rows;
            body.height -= rows;
        }

        let Ok(editor) = &draft.editor else {
            return;
        };
        if body.is_empty() {
            if let Some(preview) = &self.preview {
                preview.borrow_mut().scroll.clear_geometry();
            }
            return;
        }

        if let Some(preview) = &self.preview {
            preview.borrow_mut().draw(frame, body, focused);
            return;
        }

        editor
            .hybrid
            .borrow_mut()
            .draw(frame, body, &editor.widget.borrow(), focused);
    }

    fn draw_insert_mode(&self, frame: &mut Frame, area: Rect, action: Rect, focused: bool) {
        let inserting = self
            .draft
            .as_ref()
            .and_then(|draft| draft.editor.as_ref().ok())
            .is_some_and(|editor| editor.inserting);
        if !focused || !inserting || self.preview.is_some() {
            return;
        }

        let label = Line::styled("Insert", theme::title(true));
        let width = label.width() as u16;
        if area.right() - action.right() > width {
            let bounds = Rect::new(area.right() - width, area.y, width, 1);
            frame.render_widget(label, bounds);
        }
    }

    fn action(&self, area: Rect, membership_error: Option<&str>) -> Option<(Rect, Line<'static>)> {
        let draft = self.draft.as_ref()?;
        let has_feedback = matches!(draft.save, SaveState::Failed(_) | SaveState::Recovered(_));
        let minimum_height = if let Some(message) = membership_error {
            feedback_rows(message, area.width) + 2
        } else if has_feedback {
            MIN_FEEDBACK_ROWS
        } else {
            2
        };
        if draft.editor.is_err() || area.is_empty() || area.height < minimum_height {
            return None;
        }

        let label = if self.preview.is_some() {
            "Edit"
        } else {
            "Preview"
        };
        let mut line = theme::shortcuts(&[(EDITOR_PREVIEW_HINT, label)]);
        if line.width() > usize::from(area.width) {
            line = Line::raw(label);
        }
        if let Some(description) = line.spans.last_mut() {
            description.style = theme::title(false);
        }

        let bounds = Rect {
            width: area.width.min(line.width() as u16),
            height: 1,
            ..area
        };
        Some((bounds, line))
    }
}

pub(super) fn feedback_rows(message: &str, width: u16) -> u16 {
    Paragraph::new(message)
        .wrap(Wrap { trim: true })
        .line_count(width)
        .min(usize::from(MAX_ERROR_ROWS)) as u16
}

fn error_message(error: String, area: Rect, reserved: u16) -> (Paragraph<'static>, u16) {
    let message = Paragraph::new(error)
        .style(theme::text().fg(theme::ERROR))
        .wrap(Wrap { trim: true });
    let available = area.height.saturating_sub(reserved).min(MAX_ERROR_ROWS);
    let rows = message.line_count(area.width).min(usize::from(available)) as u16;
    (message, rows)
}

impl Preview {
    pub(super) fn with_links(follow_link: fn(&str) -> bool) -> Self {
        Self {
            follow_link: Some(follow_link),
            ..Self::default()
        }
    }

    pub(super) fn link_at(&self, point: Position) -> Option<&str> {
        self.link_hits
            .iter()
            .find_map(|(area, link)| area.contains(point).then_some(link.as_str()))
    }

    pub(super) fn replace_source(&mut self, source: String) {
        if self.source != source {
            self.source = source;
            self.width = 0;
        }
    }

    pub(super) fn mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollDown => self.handle_key(KeyCode::Down.into()),
            MouseEventKind::ScrollUp => self.handle_key(KeyCode::Up.into()),
            _ => {}
        }
    }

    pub(super) fn cancel_drag(&mut self) {
        self.scroll.cancel_drag();
    }

    pub(super) fn scrollbar_mouse(&mut self, mouse: MouseEvent) -> bool {
        match self.scroll.mouse(mouse) {
            Some(Scroll::To(window)) => self.offset = window.start,
            Some(Scroll::Consumed) => {}
            None => return false,
        }

        true
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        self.height = area.height;
        self.link_hits.clear();
        if self.width != area.width {
            self.width = area.width;
            self.rows = preview_rows(&self.source, self.width, self.follow_link);
            self.rows_with_scrollbar = None;
        }

        let height = usize::from(area.height);
        let lines = if self.rows.len() > height && self.width > 1 {
            self.rows_with_scrollbar
                .get_or_insert_with(|| preview_rows(&self.source, self.width - 1, self.follow_link))
        } else {
            &self.rows
        };

        self.offset = self.offset.min(lines.len().saturating_sub(height));
        let rows = ListRows::single_lines(lines.len(), area.height);
        let body = rows.body(area);
        for (visible_row, (line, links)) in lines.iter().skip(self.offset).take(height).enumerate()
        {
            let row = Rect::new(body.x, body.y + visible_row as u16, body.width, 1);
            frame.render_widget(line, row);
            for link in links {
                let start = link.columns.start.min(usize::from(row.width)) as u16;
                let end = link.columns.end.min(usize::from(row.width)) as u16;
                let bounds = Rect::new(row.x + start, row.y, end - start, 1);
                self.link_hits.push((bounds, link.destination.clone()));
            }
        }
        self.scroll.draw(frame, area, rows, self.offset, focused);
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers != KeyModifiers::NONE {
            return;
        }

        let page = usize::from(self.height).max(1);
        self.offset = match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.offset.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.offset.saturating_sub(1),
            KeyCode::PageDown => self.offset.saturating_add(page),
            KeyCode::PageUp => self.offset.saturating_sub(page),
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            _ => self.offset,
        };
    }
}

fn preview_rows(
    source: &str,
    width: u16,
    follow_link: Option<fn(&str) -> bool>,
) -> Vec<PreviewRow> {
    let width = usize::from(width);
    if let Some(follow_link) = follow_link {
        return Markdown::parse_linked(source, width, follow_link).linked_rows(width);
    }

    Markdown::parse(source, width)
        .rows(width)
        .into_iter()
        .map(|line| (line, Vec::new()))
        .collect()
}

impl Editor {
    fn handle_key(&mut self, key: KeyEvent) -> bool {
        let widget = self.widget.get_mut();
        if key.modifiers == KeyModifiers::NONE
            && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
        {
            self.hybrid
                .get_mut()
                .page(widget, key.code == KeyCode::PageDown);
            return false;
        }

        let undo_or_redo =
            key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('u' | 'r'));
        if self.inserting || undo_or_redo {
            return widget.input(key);
        }

        if (key.code, key.modifiers) == (KeyCode::Char('i'), KeyModifiers::NONE) {
            self.inserting = true;
        } else {
            hybrid::navigate(widget, key);
        }

        false
    }

    fn source(&self) -> String {
        self.widget.borrow().lines().join("\n")
    }
}

impl Draft {
    fn flush(&mut self) -> io::Result<()> {
        if matches!(self.save, SaveState::Clean | SaveState::Recovered(_)) {
            return Ok(());
        }

        self.persist()
    }

    fn save_now(&mut self) {
        let SaveState::Recovered(path) = &self.save else {
            let _ = self.flush();
            return;
        };

        let recovery_path = path.clone();
        if self.persist().is_err() {
            self.save = SaveState::Recovered(recovery_path);
        }
    }

    fn persist(&mut self) -> io::Result<()> {
        let editor = self
            .editor
            .as_mut()
            .expect("only a loaded editor can be dirty");
        let text = editor.source();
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

        self.nonempty_write = !text.trim().is_empty();
        editor.saved_text = Some(text);
        self.save = SaveState::Clean;
        Ok(())
    }

    fn directory(&self) -> &Path {
        self.path.parent().expect("the PDF cache path has a parent")
    }

    fn write_recovery(&self) -> io::Result<PathBuf> {
        let editor = self
            .editor
            .as_ref()
            .expect("only a loaded editor can be dirty");
        let text = editor.source();
        let mut builder = Builder::new();
        builder.prefix(RECOVERY_FILE_PREFIX).suffix(".md");

        let write_copy = |directory: &Path| -> io::Result<PathBuf> {
            let mut recovery = builder.tempfile_in(directory)?;

            recovery.write_all(text.as_bytes())?;
            recovery.as_file().sync_all()?;

            let (_, path) = recovery.keep().map_err(|error| error.error)?;
            Ok(path)
        };
        write_copy(self.directory()).or_else(|_| write_copy(&std::env::temp_dir()))
    }
}

pub(super) fn clipboard_markdown(text: &str) -> String {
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
    let widget = editor_widget(text);

    Ok(Editor {
        widget: RefCell::new(widget),
        saved_text,
        hybrid: RefCell::default(),
        inserting: false,
    })
}

pub(super) fn editor_widget(text: &str) -> TextArea<'static> {
    // Keep empty lines, including the final newline, when reopening a Markdown file.
    let lines = text.split('\n').map(str::to_owned).collect();
    let mut widget = TextArea::new(lines);
    widget.set_style(theme::text());
    widget.set_cursor_line_style(Style::default());
    widget.set_wrap_mode(WrapMode::WordOrGlyph);

    widget
}

pub(super) fn draw_editor(frame: &mut Frame, area: Rect, widget: &mut TextArea<'_>, focused: bool) {
    let cursor = if focused {
        Style::new().fg(theme::CANVAS).bg(theme::FOCUS)
    } else {
        Style::default()
    };
    widget.set_cursor_style(cursor);
    frame.render_widget(&*widget, area);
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
        return Err(io::Error::other(format!(
            "notes changed on disk. {EDITOR_RECOVERY_HINT} keeps a copy"
        )));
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
