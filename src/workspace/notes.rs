mod gutter;
mod hybrid;
mod vim;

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
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use ratatui_textarea::{CursorMove, DataCursor, TextArea, WrapMode};
use tempfile::{Builder, NamedTempFile};

use crate::markdown::{Markdown, RowLink};
use crate::paper::{Paper, PaperId};
use crate::paper_notes::{PaperNotes, read_markdown};
use crate::scrollbar::{ListRows, ListScroll, Scroll};
use crate::theme;
use hybrid::{Cursor, Hybrid, LineNumbers, LinkedPaper};

use super::{
    EditorInputMode,
    keybindings::{EDITOR_RECOVERY_HINT, EDITOR_RECOVERY_KEY},
    notebook_sources::{self, SourceLink},
    view::draw_empty_state,
};

pub(super) const AUTOSAVE_DELAY: Duration = Duration::from_millis(350);
const WRITE_LOCK_FILE: &str = ".notes.lock";
const RECOVERY_FILE_PREFIX: &str = ".didakt-notes-";
const MAX_ERROR_ROWS: u16 = 3;
pub(super) const MIN_FEEDBACK_ROWS: u16 = 3;

pub(super) fn display_excerpt(text: &str, paper: Option<&Paper>, width: usize) -> String {
    if !text.contains("didakt://") {
        return text.to_owned();
    }

    let paper = paper.map(|paper| LinkedPaper::new(paper, None));
    let mut excerpt = String::new();
    let mut start = 0;
    for (range, link) in notebook_sources::links(text) {
        excerpt.push_str(&text[start..range.start]);
        if let Some(label) = paper.as_ref().and_then(|paper| paper.label(&link, width)) {
            excerpt.push_str(&label);
        } else {
            excerpt.push_str(&format!("arXiv {}", link.paper_id()));
            if let Some(page) = link.page() {
                excerpt.push_str(&format!(", p. {page}"));
            }
        }
        start = range.end;
    }

    // A truncated excerpt may end in the middle of a destination.
    let tail = &text[start..];
    if tail.ends_with('…')
        && let Some((label, destination)) = tail.rsplit_once("](didakt://")
        && !destination.contains(')')
        && let Some((before, _)) = label.rsplit_once('[')
    {
        excerpt.push_str(before);
        excerpt.push('…');
    } else {
        excerpt.push_str(tail);
    }

    excerpt
}

#[derive(Default)]
pub(super) struct Notes {
    pub(super) visible: bool,
    store: Option<PaperNotes>,
    draft: Option<Draft>,
}

#[derive(Default)]
pub(super) struct Preview {
    source: String,
    width: u16,
    rows: Vec<PreviewRow>,
    rows_with_scrollbar: Option<Vec<PreviewRow>>,
    offset: usize,
    scroll_limit: usize,
    height: u16,
    scroll: ListScroll,
    paper: Option<LinkedPaper>,
    follow_link: Option<fn(&str) -> bool>,
    link_hits: Vec<(Rect, String)>,
}

type PreviewRow = (Line<'static>, Vec<RowLink>);

struct Draft {
    store: PaperNotes,
    paper: Paper,
    page_count: Option<usize>,
    editor: io::Result<PaperEditor>,
    save: SaveState,
    nonempty_write: bool,
}

struct PaperEditor {
    markdown: MarkdownEditor,
    saved_text: Option<String>,
    conflict: bool,
}

pub(super) struct MarkdownEditor {
    widget: RefCell<TextArea<'static>>,
    hybrid: RefCell<Hybrid>,
    vim: vim::Vim,
}

pub(super) enum Paste {
    Ignored,
    Search,
    Edited,
}

enum SaveState {
    Clean,
    Pending(Instant),
    Failed(io::Error),
    Recovered(PathBuf),
}

impl Notes {
    pub(super) fn in_profile(library: &Path) -> Self {
        Self {
            store: Some(PaperNotes::new(library)),
            ..Self::default()
        }
    }

    pub(super) fn with_profile(library: &Path, pdf: &Path) -> Self {
        let mut notes = Self::in_profile(library);
        if let Some(store) = &mut notes.store {
            store.set_transfer_source(pdf);
        }

        notes
    }

    pub(super) fn attach(&mut self, paper: &Paper, page_count: Option<usize>) {
        // An editor opened from the library travels with the note into the reader.
        if let Some(draft) = &mut self.draft
            && draft.paper.id == paper.id
            && draft.page_count.is_none()
            && let Some(count) = page_count
            && let Ok(editor) = &mut draft.editor
        {
            draft.page_count = Some(count);
            editor.markdown.hybrid.get_mut().set_page_count(count);
        }

        if !self.visible || self.draft.is_some() {
            return;
        }
        let Some(store) = &self.store else {
            return;
        };

        self.draft = Some(Draft {
            store: store.clone(),
            paper: paper.clone(),
            page_count,
            editor: read_editor(store, paper, page_count),
            save: SaveState::Clean,
            nonempty_write: false,
        });
    }

    // Park the draft with its reader while keeping the profile available to the next one.
    pub(super) fn suspend(&mut self) -> Self {
        Self {
            visible: std::mem::take(&mut self.visible),
            store: self.store.clone(),
            draft: self.draft.take(),
        }
    }

    pub(super) fn detach(&mut self) {
        self.draft = None;
    }

    pub(super) fn vim_inserting(&self) -> bool {
        self.draft
            .as_ref()
            .and_then(|draft| draft.editor.as_ref().ok())
            .is_some_and(|editor| editor.markdown.inserting())
    }

    pub(super) fn vim_escape_label(&self) -> Option<&'static str> {
        self.draft
            .as_ref()?
            .editor
            .as_ref()
            .ok()?
            .markdown
            .escape_label()
    }

    pub(super) fn reset_input_mode(&mut self) {
        if let Some(draft) = &mut self.draft
            && let Ok(editor) = &mut draft.editor
            && editor.markdown.reset_input_mode()
        {
            draft.mark_changed();
        }
    }

    fn escape_vim(&mut self) -> bool {
        let Some(draft) = &mut self.draft else {
            return false;
        };
        let Ok(editor) = &mut draft.editor else {
            return false;
        };

        let Some(changed) = editor.markdown.escape() else {
            return false;
        };
        if changed {
            draft.mark_changed();
        }

        true
    }

    fn page_editor(&self, paper: &PaperId) -> Option<&MarkdownEditor> {
        let draft = self.draft.as_ref()?;
        let editor = draft.editor.as_ref().ok()?;
        if !self.visible || &draft.paper.id != paper || editor.markdown.vim.searching() {
            return None;
        }

        Some(&editor.markdown)
    }

    pub(super) fn can_link_page(&self, paper: &PaperId) -> bool {
        self.page_editor(paper).is_some()
    }

    pub(super) fn insert_page_link(&mut self, source: &SourceLink, mode: EditorInputMode) {
        let Some(editor) = self.page_editor(source.paper_id()) else {
            return;
        };

        let mut markdown = source.markdown_link();
        if editor.needs_link_separator() {
            markdown.insert(0, ' ');
        }

        let return_to_normal = mode == EditorInputMode::Vim && !editor.vim.inserting();
        if self.handle_paste(&markdown, mode) && return_to_normal {
            self.escape_vim();
        }
    }

    pub(super) fn link_paper(&self) -> Option<&Paper> {
        let paper = &self.draft.as_ref()?.paper;
        self.can_link_page(&paper.id).then_some(paper)
    }

    pub(super) fn page_link_at(&self, point: Position) -> Option<SourceLink> {
        let editor = self.draft.as_ref()?.editor.as_ref().ok()?;
        let hybrid = editor.markdown.hybrid.borrow();
        let (_, destination) = hybrid
            .link_hits
            .iter()
            .find(|(area, _)| area.contains(point))?;
        SourceLink::parse_destination(destination)
    }

    pub(super) fn hover_page_links(&self, frame: &mut Frame, hover: &theme::Hover) {
        if let Some(draft) = &self.draft
            && let Ok(editor) = &draft.editor
        {
            let hybrid = editor.markdown.hybrid.borrow();
            hover.paint_all(frame, hybrid.link_hits.iter().map(|(area, _)| *area));
        }
    }

    pub(super) fn link_at_cursor(&self) -> Option<SourceLink> {
        let editor = &self.draft.as_ref()?.editor.as_ref().ok()?.markdown;
        let widget = editor.widget.borrow();
        let DataCursor(row, column) = widget.cursor();

        // TextArea counts characters per line. Markdown spans count bytes in the whole draft.
        let line_start: usize = widget.lines()[..row]
            .iter()
            .map(|line| line.len() + 1)
            .sum();
        let prefix = widget.lines()[row]
            .chars()
            .take(column)
            .map(char::len_utf8)
            .sum::<usize>();
        let offset = line_start + prefix;

        let markdown = editor.source();
        let mut preceding = None;
        for (range, link) in notebook_sources::links(&markdown) {
            if range.contains(&offset) {
                return Some(link);
            }

            // The caret sits just after a newly inserted link. Prefer a link starting here.
            if range.end == offset {
                preceding = Some(link);
            }
        }

        preceding
    }

    pub(super) fn handle_paste(&mut self, text: &str, mode: EditorInputMode) -> bool {
        let Some(draft) = &mut self.draft else {
            return false;
        };
        let Ok(editor) = &mut draft.editor else {
            return false;
        };

        match editor.markdown.paste(text, mode) {
            Paste::Ignored => false,
            Paste::Search => true,
            Paste::Edited => {
                draft.mark_changed();
                true
            }
        }
    }

    pub(super) fn selection(&self) -> String {
        let Some(editor) = self
            .draft
            .as_ref()
            .and_then(|draft| draft.editor.as_ref().ok())
        else {
            return String::new();
        };
        let editor = &editor.markdown;
        let widget = editor.widget.borrow();
        if let Some(text) = editor.vim.selection_text(&widget) {
            return text;
        }

        if widget.selection_range().is_none() {
            return String::new();
        }

        // Take a snapshot so copying into a notebook does not move the Notes selection.
        let mut selection = widget.clone();
        selection.copy();

        selection.yank_text()
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, mode: EditorInputMode) -> bool {
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            let indentation_key = Indentation::for_key(key).is_some();
            let editor_loaded = self
                .draft
                .as_ref()
                .is_some_and(|draft| draft.editor.is_ok());
            let writing = mode == EditorInputMode::Standard || self.vim_inserting();

            if !(indentation_key && editor_loaded && writing) {
                return false;
            }
        }

        if (key.code, key.modifiers) == (KeyCode::Esc, KeyModifiers::NONE) {
            return mode == EditorInputMode::Vim && self.escape_vim();
        }
        let recover = (key.code, key.modifiers)
            == (KeyCode::Char(EDITOR_RECOVERY_KEY), KeyModifiers::CONTROL);
        if recover {
            self.recover_failed_draft();
            return true;
        }

        let Some(draft) = &mut self.draft else {
            return true;
        };
        if (key.code, key.modifiers) == (KeyCode::Char('s'), KeyModifiers::CONTROL) {
            if draft.editor.is_err() {
                draft.editor = read_editor(&draft.store, &draft.paper, draft.page_count);
            } else {
                draft.save_now();
            }
        } else if let Ok(editor) = &mut draft.editor
            && editor.markdown.handle_key(key, mode)
        {
            draft.mark_changed();
        }

        true
    }

    pub(super) fn scroll(&mut self, mouse: MouseEvent, mode: EditorInputMode) -> bool {
        if let Some(draft) = &mut self.draft
            && let Ok(editor) = &mut draft.editor
        {
            editor.markdown.scroll(mouse, mode);
            return true;
        }

        false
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

    pub(super) fn take_nonempty_write(&mut self) -> Option<Paper> {
        let draft = self.draft.as_mut()?;
        std::mem::take(&mut draft.nonempty_write).then(|| draft.paper.clone())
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

    pub(super) fn save_label(&self) -> &'static str {
        if let Some(draft) = &self.draft
            && draft.editor.is_err()
        {
            "Retry"
        } else {
            "Save"
        }
    }

    pub(super) fn error(&self) -> Option<String> {
        let draft = self.draft.as_ref()?;
        match &draft.save {
            SaveState::Failed(error) => return Some(save_error(error)),
            SaveState::Recovered(path) => {
                if path.parent() == Some(draft.directory()) {
                    let file = path.file_name().expect("recovery file has a name");
                    return Some(format!("Draft kept in notes as {}", file.display()));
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

        if let Ok(editor) = &draft.editor
            && editor.conflict
        {
            return Some("Conflicting copy kept in notes/conflicts".into());
        }

        None
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        membership_error: Option<&str>,
        mode: EditorInputMode,
        from_all_notes: bool,
    ) {
        let Some(draft) = &self.draft else {
            draw_empty_state(frame, area, "Open a paper to edit notes");
            return;
        };

        let error = self.error().or_else(|| membership_error.map(str::to_owned));
        let mut body = area;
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
        editor
            .markdown
            .draw(frame, body, focused, mode, from_all_notes);
    }
}

fn vim_mode_label(vim: &vim::Vim, width: u16) -> Option<Line<'static>> {
    if let Some(status) = vim.status() {
        return Some(Line::styled(status, theme::text()));
    }

    let mode = vim.label();
    let mode_style = if vim.inserting() {
        theme::text().fg(theme::GREEN).bold()
    } else {
        theme::muted()
    };
    let mut label = Line::from(vec![
        Span::styled("VIM", theme::text().fg(theme::GREEN)),
        Span::raw(" "),
        Span::styled(mode, mode_style),
    ]);

    if label.width() > usize::from(width) {
        label = Line::styled(mode, mode_style);
    }

    (label.width() <= usize::from(width)).then_some(label)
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
    // A narrower citation split rewraps the text and clamps its own scroll offset.
    pub(super) fn reading_context(&self) -> Self {
        Self {
            source: self.source.clone(),
            offset: self.offset,
            paper: self.paper.clone(),
            follow_link: self.follow_link,
            ..Self::default()
        }
    }

    pub(super) fn for_paper(paper: &Paper) -> Self {
        Self {
            paper: Some(LinkedPaper::new(paper, None)),
            ..Self::default()
        }
    }

    pub(super) fn hover_links(&self, frame: &mut Frame, hover: &theme::Hover) {
        hover.paint_all(frame, self.link_hits.iter().map(|(area, _)| *area));
    }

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
            MouseEventKind::ScrollDown => {
                self.offset = self.offset.saturating_add(1).min(self.scroll_limit);
            }
            MouseEventKind::ScrollUp => self.handle_key(KeyCode::Up.into()),
            _ => {}
        }
    }

    pub(super) fn hide(&mut self) {
        self.scroll.clear_geometry();
        self.scroll.cancel_drag();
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
            self.rows = preview_rows(
                &self.source,
                self.width,
                self.follow_link,
                self.paper.as_ref(),
            );
            self.rows_with_scrollbar = None;
        }

        let height = usize::from(area.height);
        let lines = if self.rows.len() > height && self.width > 1 {
            self.rows_with_scrollbar.get_or_insert_with(|| {
                preview_rows(
                    &self.source,
                    self.width - 1,
                    self.follow_link,
                    self.paper.as_ref(),
                )
            })
        } else {
            &self.rows
        };

        self.scroll_limit = lines.len().saturating_sub(height);
        self.offset = self.offset.min(self.scroll_limit);
        let rows = ListRows::single_lines(lines.len(), area.height);
        let body = rows.body(area);
        for (visible_row, (line, links)) in lines.iter().skip(self.offset).take(height).enumerate()
        {
            let row = Rect::new(body.x, body.y + visible_row as u16, body.width, 1);
            frame.render_widget(line, row);
            for link in links {
                self.link_hits
                    .push((link.bounds(row), link.destination.clone()));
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
    paper: Option<&LinkedPaper>,
) -> Vec<PreviewRow> {
    let width = usize::from(width);
    if let Some(paper) = paper {
        return Markdown::labeled_rows(source, width, |destination| {
            paper.label(&SourceLink::parse_destination(destination)?, width)
        });
    }

    if let Some(follow_link) = follow_link {
        return Markdown::parse_linked(source, width, follow_link).linked_rows(width);
    }

    Markdown::parse(source, width)
        .rows(width)
        .into_iter()
        .map(|line| (line, Vec::new()))
        .collect()
}

impl MarkdownEditor {
    pub(super) fn new(text: &str) -> Self {
        Self::with_hybrid(text, Hybrid::default())
    }

    fn with_hybrid(text: &str, hybrid: Hybrid) -> Self {
        let mut widget = editor_widget(text);
        widget.set_max_histories(vim::HISTORY_EDITS);

        Self {
            widget: RefCell::new(widget),
            hybrid: RefCell::new(hybrid),
            vim: vim::Vim::default(),
        }
    }

    pub(super) fn snapshot(&self) -> Self {
        Self {
            widget: RefCell::new(self.widget.borrow().clone()),
            hybrid: RefCell::default(),
            vim: vim::Vim::default(),
        }
    }

    pub(super) fn append(&mut self, suffix: &str) {
        let widget = self.widget.get_mut();
        widget.cancel_selection();
        widget.move_cursor(CursorMove::Bottom);
        widget.move_cursor(CursorMove::End);
        widget.insert_str(suffix);
        self.invalidate();
    }

    pub(super) fn inserting(&self) -> bool {
        self.vim.inserting()
    }

    pub(super) fn escape_label(&self) -> Option<&'static str> {
        self.vim.escape_label()
    }

    pub(super) fn reset_input_mode(&mut self) -> bool {
        self.vim.reset(self.widget.get_mut())
    }

    pub(super) fn escape(&mut self) -> Option<bool> {
        self.vim.escape(self.widget.get_mut())
    }

    pub(super) fn invalidate(&mut self) {
        self.hybrid.get_mut().invalidate();
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        mut body: Rect,
        focused: bool,
        mode: EditorInputMode,
        from_all_notes: bool,
    ) {
        if body.is_empty() {
            self.hybrid.borrow_mut().link_hits.clear();
            return;
        }

        if mode == EditorInputMode::Vim
            && body.height > 1
            && let Some(label) = vim_mode_label(&self.vim, body.width)
        {
            let status = Rect::new(body.x, body.bottom() - 1, body.width, 1);
            frame.render_widget(label, status);
            body.height -= 1;
        }

        let widget = self.widget.borrow();
        let selection = self.vim.selection(&widget);
        let vim = mode == EditorInputMode::Vim;
        let cursor = if !focused {
            Cursor::Hidden
        } else if vim && self.vim.inserting() {
            Cursor::Insert
        } else {
            Cursor::Block
        };

        let numbers = match (from_all_notes, focused, vim) {
            (true, false, _) => LineNumbers::Hidden,
            (_, _, true) => LineNumbers::Vim,
            (true, true, false) => LineNumbers::Muted,
            _ => LineNumbers::Hidden,
        };

        self.hybrid
            .borrow_mut()
            .draw(frame, body, &widget, cursor, numbers, selection.as_ref());
    }

    // A Vim search accepts pasted text without changing the document.
    pub(super) fn paste(&mut self, text: &str, mode: EditorInputMode) -> Paste {
        let markdown = clipboard_markdown(text);
        if markdown.is_empty() {
            return Paste::Ignored;
        }

        let widget = self.widget.get_mut();
        let changed = match mode {
            EditorInputMode::Standard => widget.insert_str(markdown),
            EditorInputMode::Vim if self.vim.paste_query(&markdown) => return Paste::Search,
            EditorInputMode::Vim => self.vim.paste(widget, markdown),
        };
        if changed {
            Paste::Edited
        } else {
            Paste::Ignored
        }
    }

    pub(super) fn scroll(&mut self, mouse: MouseEvent, mode: EditorInputMode) {
        let down = mouse.kind == MouseEventKind::ScrollDown;
        if mode == EditorInputMode::Vim {
            self.vim.scroll(self.widget.get_mut(), down);
            return;
        }

        self.hybrid
            .get_mut()
            .move_vertical(self.widget.get_mut(), down);
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, mode: EditorInputMode) -> bool {
        let widget = self.widget.get_mut();
        let hybrid = self.hybrid.get_mut();
        if mode == EditorInputMode::Vim {
            return self.vim.key(widget, key, hybrid.page_rows());
        }

        if key.modifiers == KeyModifiers::NONE {
            match key.code {
                KeyCode::Up | KeyCode::Down => {
                    hybrid.move_vertical(widget, key.code == KeyCode::Down);
                    return false;
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    hybrid.page(widget, key.code == KeyCode::PageDown);
                    return false;
                }
                _ => {}
            }
        }

        markdown_editor_key(widget, key)
    }

    fn needs_link_separator(&self) -> bool {
        let widget = self.widget.borrow();
        let DataCursor(row, column) = widget.cursor();

        // An adjacent bang or backslash turns the opening bracket into an image or literal.
        matches!(
            widget.lines()[row].chars().take(column).last(),
            Some('!' | '\\')
        )
    }

    pub(super) fn source(&self) -> String {
        self.widget.borrow().lines().join("\n")
    }
}

impl Draft {
    fn mark_changed(&mut self) {
        if let Ok(editor) = &mut self.editor {
            editor.markdown.invalidate();
        }

        self.save = SaveState::Pending(Instant::now() + AUTOSAVE_DELAY);
    }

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
        let text = editor.markdown.source();
        let saved_text = editor.saved_text.as_deref();
        if text == saved_text.unwrap_or_default() {
            self.save = SaveState::Clean;
            return Ok(());
        }

        if let Err(error) = write_note(&self.store, &self.paper, &text, saved_text) {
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
        self.store.directory()
    }

    fn write_recovery(&self) -> io::Result<PathBuf> {
        let editor = self
            .editor
            .as_ref()
            .expect("only a loaded editor can be dirty");
        let text = editor.markdown.source();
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

fn read_editor(
    store: &PaperNotes,
    paper: &Paper,
    page_count: Option<usize>,
) -> io::Result<PaperEditor> {
    let saved_text = store.read(&paper.id)?;
    let conflict = store.conflict(&paper.id)?;

    let text = saved_text.as_deref().unwrap_or_default();
    Ok(PaperEditor {
        markdown: MarkdownEditor::with_hybrid(text, Hybrid::new(paper, page_count)),
        saved_text,
        conflict,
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

enum Indentation {
    Increase,
    Decrease,
}

impl Indentation {
    fn for_key(key: KeyEvent) -> Option<Self> {
        match (key.code, key.modifiers) {
            (KeyCode::Tab, KeyModifiers::NONE) => Some(Self::Increase),
            (KeyCode::Tab, KeyModifiers::SHIFT)
            | (KeyCode::BackTab, KeyModifiers::NONE | KeyModifiers::SHIFT) => Some(Self::Decrease),
            _ => None,
        }
    }
}

pub(super) fn markdown_editor_key(widget: &mut TextArea<'_>, key: KeyEvent) -> bool {
    let Some(indentation) = Indentation::for_key(key) else {
        return widget.input(key);
    };
    let DataCursor(row, column) = widget.cursor();
    let width = match indentation {
        Indentation::Increase => widget.indent().len(),
        Indentation::Decrease => outdent_width(&widget.lines()[row], widget.indent().len()),
    };
    if width == 0 {
        return false;
    }

    let adjusted_column = match indentation {
        Indentation::Increase => column + width,
        Indentation::Decrease => column.saturating_sub(width),
    };

    // TextArea uses u16 coordinates for jumps. Check before modifying the line.
    let (Ok(row), Ok(adjusted_column)) = (u16::try_from(row), u16::try_from(adjusted_column))
    else {
        return false;
    };

    widget.cancel_selection();
    widget.move_cursor(CursorMove::Head);
    let changed = match indentation {
        Indentation::Increase => widget.insert_str(widget.indent()),
        Indentation::Decrease => {
            // Deleting text through TextArea also changes its clipboard.
            let clipboard = widget.yank_text();
            let changed = widget.delete_str(width);
            widget.set_yank_text(clipboard);
            changed
        }
    };
    widget.move_cursor(CursorMove::Jump(row, adjusted_column));

    changed
}

fn outdent_width(line: &str, indent_width: usize) -> usize {
    let mut width = 0;
    for byte in line.bytes().take(indent_width) {
        match byte {
            b' ' => width += 1,
            // A leading tab advances to the end of this indentation level.
            b'\t' => return width + 1,
            _ => break,
        }
    }

    width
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

fn write_note(
    store: &PaperNotes,
    paper: &Paper,
    text: &str,
    saved_text: Option<&str>,
) -> io::Result<()> {
    let path = store.path(&paper.id)?;
    fs::create_dir_all(store.directory())?;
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

    let result = store
        .remember(paper)
        .and_then(|_| replace_if_unchanged(&path, text, saved_text));

    // A child starting during a save can still hold a copy of this file descriptor.
    // Release the lock as soon as the save finishes, even if that copy is still open.
    let unlocked = lock.unlock();
    result.and(unlocked)
}

fn replace_if_unchanged(path: &Path, text: &str, saved_text: Option<&str>) -> io::Result<()> {
    let current_text = read_markdown(path)?;
    if current_text.as_deref() == Some(text) {
        return Ok(());
    }
    if current_text.as_deref() != saved_text {
        return Err(io::Error::other(format!(
            "notes changed on disk. {EDITOR_RECOVERY_HINT} keeps a copy"
        )));
    }

    let directory = path.parent().expect("the note path has a parent");
    let mut staged = NamedTempFile::new_in(directory)?;

    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;

    if saved_text.is_some() {
        staged.persist(path).map_err(|error| error.error)?;
    } else {
        staged
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
    }

    Ok(())
}

fn save_error(error: &io::Error) -> String {
    format!("Could not save notes: {error}")
}
