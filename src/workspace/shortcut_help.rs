use std::cell::RefCell;

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

use crate::workspace::view::{dialog_content, draw_footer_rule, shortcut_rows};
use crate::{
    scrollbar::{ListRows, ListScroll, Scroll},
    theme,
};

use super::keybindings::{
    ABSTRACT_HINT, ACTIONS_HINT, ADD_PAPERS_HINT, ATTACH_EVIDENCE_HINT, CLEAR_SAVED_FILTERS_HINT,
    EDITOR_ACTIONS_HINT, EDITOR_PREVIEW_HINT, EDITOR_RECOVERY_HINT, EDITOR_SAVE_HINT,
    NOTEBOOK_SOURCES_HINT, OPEN_NOTEBOOK_HINT, OPEN_QUEUE_HINT, Prefix, REMOVE_PAPER_HINT,
};

const HELP_WIDTH: u16 = 90;
const HELP_HEIGHT: u16 = 34;
const KEY_COLUMN_WIDTH: usize = 28;
const COLUMN_GAP: usize = 2;
const MODAL_MARGIN: u16 = 1;
const HEADER_AND_FOOTER_ROWS: u16 = 4;
const HEADER_AND_GROUP_ROWS: u16 = 4;
const SPACIOUS_HEIGHT: u16 = 12;
const WHEEL_ROWS: usize = 3;

const BINDINGS: &[(&str, &str, &str)] = &[
    ("General", "prefix+?", "Keybindings"),
    ("General", "prefix+s", "Open Settings"),
    (
        "General",
        "prefix+q / Ctrl+Q",
        "Quit (q or Ctrl+C in tree/PDF)",
    ),
    ("General", "prefix+n / Ctrl+D", "Open Browse"),
    ("Panes", "prefix+h/j/k/l", "Select pane"),
    ("Panes", "prefix+H/J/K/L", "Resize pane"),
    ("Panes", "prefix+=", "Reset pane sizes to defaults"),
    ("Panes", "prefix+c", "Cycle pane"),
    ("Panes", "prefix+z / prefix+u", "Zoom or restore pane"),
    ("Panes", "prefix+t", "Toggle tree"),
    ("Panes", "prefix+r", "Focus library tree"),
    ("Panes", "prefix+p", "Focus PDF preview"),
    ("Panes", "Ctrl+J", "Focus chat or notes"),
    ("Panes", "prefix+m", "Switch between AI Chat and Notes"),
    ("Library", "↑/↓ or j/k", "Move tree selection"),
    ("Library", "←/→ or h/l", "Collapse or expand Following"),
    ("Library", "Enter", "Open selection or toggle Following"),
    ("Saved papers", "/", "Search title, authors or paper ID"),
    ("Saved papers", "f", "Choose saved subjects"),
    (
        "Saved papers",
        CLEAR_SAVED_FILTERS_HINT,
        "Clear search and subjects",
    ),
    ("Filter saved papers", "Space", "Toggle the focused subject"),
    (
        "Saved papers",
        "Enter / Esc",
        "Open a paper or apply / cancel an edit",
    ),
    ("Saved papers", "r", "Retry loading the library"),
    (
        "Saved papers",
        ACTIONS_HINT,
        "Actions for the selected paper",
    ),
    ("Projects", "n", "New project in Manage projects"),
    ("Projects", "f", "Show active or archived projects"),
    (
        "Projects",
        ACTIONS_HINT,
        "Actions for the project or selected paper",
    ),
    (
        "Project papers",
        ADD_PAPERS_HINT,
        "Browse saved papers to add",
    ),
    (
        "Project papers",
        REMOVE_PAPER_HINT,
        "Remove the selected edition from this project",
    ),
    ("Add papers", "Tab", "Focus search or paper rows"),
    ("Add papers", "Space", "Toggle the selected edition"),
    ("Add papers", "Enter", "Add selected papers"),
    (
        "Saved papers",
        REMOVE_PAPER_HINT,
        "Remove selected saved paper",
    ),
    ("Browse", "Tab", "Switch between Subjects and Papers"),
    ("Browse", "←/→ or h/l", "Navigate subject branches"),
    ("Browse", "/", "Search papers"),
    ("Browse", "g", "Search all subjects"),
    (
        "Browse",
        "s",
        "Star or unstar a subject, or change the paper feed",
    ),
    (
        "Browse",
        "w",
        "Follow or unfollow an arXiv category in What's new",
    ),
    ("Browse", "d", "Change the publication date filter"),
    ("Browse", ABSTRACT_HINT, "Open Abstract"),
    ("Browse", "i", "Open Findings"),
    ("Browse", ACTIONS_HINT, "Actions for the selected paper"),
    ("What's new", ACTIONS_HINT, "Actions for the selected paper"),
    ("What's new", "f", "Filter all or unread papers"),
    ("What's new", "m", "Mark read or unread"),
    ("What's new", "r", "Refresh followed subjects"),
    ("What's new", "c / Esc", "Cycle or close coverage details"),
    ("What's new", "b", "Browse subjects"),
    (
        "What's new",
        "+",
        "Show more papers in the selected subject group",
    ),
    (
        "What's new",
        "Enter / Esc",
        "Activate selection / return to inbox",
    ),
    ("Reading queue", "Enter", "Open selected edition"),
    ("Reading queue", "F", "Finish selected paper"),
    (
        "Reading queue",
        REMOVE_PAPER_HINT,
        "Remove selected paper from queue",
    ),
    ("Reading queue", "u", "Undo finish or removal"),
    (
        "Reading queue",
        ACTIONS_HINT,
        "Actions for the selected edition",
    ),
    ("Paper", "←/→, PgUp/PgDn or h/l", "Turn page"),
    ("Paper", "↑/↓ or j/k", "Scroll page"),
    ("Paper", "+ or = / -", "PDF zoom in / out"),
    ("Paper", "0", "Fit whole PDF page"),
    ("Paper", "[ / ]", "Pan PDF left / right"),
    ("Paper", "s", "Bookmark (add to Saved papers)"),
    (
        "Paper",
        OPEN_QUEUE_HINT,
        "Open queue for the selected paper",
    ),
    ("Paper", ACTIONS_HINT, "Actions for the displayed PDF page"),
    ("Questions", "n", "New project question"),
    ("Questions", "f", "Show Open or Resolved"),
    ("Questions", "Enter / Esc", "Open details or source / Back"),
    ("Questions", "r", "Resolve or reopen the selected question"),
    ("Questions", ACTIONS_HINT, "Question Actions"),
    (
        "Questions",
        ATTACH_EVIDENCE_HINT,
        "Attach the displayed evidence page",
    ),
    ("Paper", "r / Esc", "Retry / return to results or library"),
    ("Chat", "←/→", "Change level with empty draft"),
    ("Chat", "Shift+←/→", "Change level while typing"),
    ("Chat", "↑/↓", "Scroll transcript"),
    ("Chat", "Enter", "Send question"),
    ("Chat", EDITOR_ACTIONS_HINT, "Actions for the reading pane"),
    ("Chat", "Ctrl+E", "Explain current PDF page"),
    ("Chat", "Ctrl+F", "Focus citations"),
    (
        "Chat",
        "←/→, Enter, Esc",
        "Select citation, open page, return to draft",
    ),
    (
        "Pickers and slash suggestions",
        "↓ or Ctrl+N",
        "Select next item",
    ),
    (
        "Pickers and slash suggestions",
        "↑ or Ctrl+P",
        "Select previous item",
    ),
    ("Notes and Notebook", EDITOR_SAVE_HINT, "Save now or retry"),
    (
        "Notes and Notebook",
        EDITOR_RECOVERY_HINT,
        "Keep a recovery copy",
    ),
    ("Notes and Notebook", "Tab / Shift+Tab", "Indent / outdent"),
    (
        "Notes and Notebook (Standard)",
        "Ctrl-u / Ctrl-r",
        "Undo / redo",
    ),
    (
        "Notes and Notebook (Vim)",
        "h/j/k/l or arrows",
        "Move the caret",
    ),
    ("Notes and Notebook (Vim)", "w/b/e", "Move by word"),
    ("Notes and Notebook (Vim)", "u / Ctrl-r", "Undo / redo"),
    ("Notes and Notebook (Vim)", "i / Esc", "Insert / Normal"),
    (
        "Notes and Notebook (Vim)",
        "v / V / Ctrl-v",
        "Visual / line / block",
    ),
    ("Notes and Notebook (Vim)", "/ or ?", "Find next / previous"),
    ("Notes and Notebook (Vim)", "n / N", "Next / previous match"),
    ("Paper notes", EDITOR_ACTIONS_HINT, "Reader actions"),
    ("Notebook", OPEN_NOTEBOOK_HINT, "Open after appending"),
    ("Notebook", "p", "Project paper notes"),
    ("Notebook", "e / g", "Edit / show Sources"),
    ("Notebook", "Enter", "Write the first note"),
    ("Notebook", "r", "Retry loading"),
    ("Notebook (editing)", EDITOR_PREVIEW_HINT, "Toggle preview"),
    ("Notebook (editing)", NOTEBOOK_SOURCES_HINT, "Show Sources"),
    (
        "Notebook (editing)",
        EDITOR_ACTIONS_HINT,
        "Focus editor / footer",
    ),
    ("Notebook (editing)", "Esc", "Back or save and exit"),
    ("Notebook (preview)", "Esc", "Return to editor"),
    ("Notebook (preview)", "j / k or ↓ / ↑", "Scroll down / up"),
    ("Notebook (footer)", "← / → / Enter", "Choose / activate"),
    ("Notebook Sources", "j / k or ↓ / ↑", "Select a citation"),
    ("Notebook Sources", "Enter / Esc", "Open reader / go back"),
];

#[derive(Default)]
pub(super) struct ShortcutHelp {
    query: String,
    searching: bool,
    scroll: usize,
    scrollbar: RefCell<ListScroll>,
}

impl ShortcutHelp {
    pub(super) fn cancel_drag(&mut self) {
        self.scrollbar.get_mut().cancel_drag();
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if !self.searching {
            return false;
        }

        self.cancel_drag();
        self.query.push_str(&super::text::search_paste(text));
        self.scroll = 0;
        true
    }

    fn shortcut_lines(&self, width: u16) -> Vec<Line<'static>> {
        let query = self.query.to_lowercase();
        let width = usize::from(width);
        let key_width = KEY_COLUMN_WIDTH.min(width / 2);
        let mut lines = Vec::new();
        let mut previous_group = "";

        for &(group, shortcut, label) in BINDINGS {
            if group == "Questions" && !super::PROJECT_QUESTIONS_ENABLED {
                continue;
            }

            let keys = shortcut.replace("prefix+", &format!("{} ", Prefix::LABEL));
            let searchable = format!("{group} {shortcut} {keys} {label}").to_lowercase();
            if !searchable.contains(&query) {
                continue;
            }

            if group != previous_group {
                if !lines.is_empty() {
                    lines.push(Line::default());
                }
                lines.push(Line::styled(group, theme::title(true)));
                previous_group = group;
            }

            let key = theme::keycap(&keys);
            let label_column = key_width + COLUMN_GAP;
            let mut line = Line::from(key);

            // Stack long keycaps instead of squeezing the description into a few cells.
            let indent = if line.width() > key_width || label_column >= width {
                lines.push(line);
                line = Line::default();
                0
            } else {
                label_column
            };

            for part in textwrap::wrap(label, (width - indent).max(1)) {
                let gap = indent - line.width();
                line.push_span(" ".repeat(gap));
                line.push_span(Span::styled(part, theme::title(false)));
                lines.push(line);
                line = Line::default();
            }
        }

        if lines.is_empty() {
            lines.push(Line::styled("No matching shortcuts", theme::muted()));
        }
        lines
    }

    fn shortcut_modal_area(screen: Rect) -> Rect {
        let available = screen.inner(Margin::new(MODAL_MARGIN, MODAL_MARGIN));
        let width = available.width.min(HELP_WIDTH);
        let height = available.height.min(HELP_HEIGHT);
        Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        )
    }

    fn shortcut_layout(area: Rect) -> [Rect; 7] {
        let inner = dialog_content(area);
        let header_height = u16::from(inner.height > HEADER_AND_FOOTER_ROWS);
        let spacing = u16::from(area.height >= SPACIOUS_HEIGHT);

        let [body, rule, footer] = shortcut_rows(inner, header_height, HEADER_AND_FOOTER_ROWS);

        // Keep the first binding visible below its group, even if the prefix hint has to go.
        let prefix_height = u16::from(body.height > HEADER_AND_GROUP_ROWS);
        let [title, prefix, search, gap, content] = Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(prefix_height),
            Constraint::Length(header_height),
            Constraint::Length(spacing),
            Constraint::Min(0),
        ])
        .areas(body);

        [title, prefix, search, gap, content, rule, footer]
    }

    fn shortcut_body(&self, content: Rect) -> (Rect, Vec<Line<'static>>) {
        let mut lines = self.shortcut_lines(content.width);
        let body = ListRows::single_lines(lines.len(), content.height).body(content);

        // Reserving the scrollbar can add another line to a description.
        if body.width != content.width {
            lines = self.shortcut_lines(body.width);
        }

        (body, lines)
    }

    /// Return whether the event dismissed the help overlay.
    pub(super) fn handle(&mut self, event: Event, screen: Rect) -> bool {
        let modal = Self::shortcut_modal_area(screen);
        let [_, _, _, _, content, _, _] = Self::shortcut_layout(modal);
        let page = usize::from(content.height.max(1));
        let (_, lines) = self.shortcut_body(content);
        let limit = lines.len().saturating_sub(usize::from(content.height));
        self.scroll = self.scroll.min(limit);

        if let Event::Key(_) = event {
            self.scrollbar.get_mut().cancel_drag();
        } else if let Event::Mouse(mouse) = event
            && let Some(update) = self.scrollbar.get_mut().mouse(mouse)
        {
            if let Scroll::To(window) = update {
                self.scroll = window.start;
            }
            return false;
        }

        if let Event::Key(key) = event
            && self.searching
        {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.query.clear();
                }
                KeyCode::Enter => self.searching = false,
                KeyCode::Backspace => {
                    self.query.pop();
                }
                KeyCode::Char(character)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.query.push(character);
                }
                _ => {}
            }
            self.scroll = 0;
            return false;
        }

        match event {
            Event::Key(key) => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') => return true,
                KeyCode::Char('/') => self.searching = true,
                KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll = (self.scroll + 1).min(limit),
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
                KeyCode::PageDown => self.scroll = (self.scroll + page).min(limit),
                KeyCode::Home => self.scroll = 0,
                KeyCode::End => self.scroll = limit,
                _ => {}
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(WHEEL_ROWS),
                MouseEventKind::ScrollDown => self.scroll = (self.scroll + WHEEL_ROWS).min(limit),
                MouseEventKind::Down(MouseButton::Left) => {
                    let position = Position::new(mouse.column, mouse.row);
                    return !modal.contains(position);
                }
                _ => {}
            },
            _ => {}
        }
        false
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let area = Self::shortcut_modal_area(frame.area());
        let block = Block::bordered()
            .border_style(theme::focus_rail(true))
            .style(theme::dialog());
        let [title, prefix, search, _, content, rule, footer] = Self::shortcut_layout(area);

        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        frame.render_widget(Line::styled("Keybindings", theme::title(true)), title);
        frame.render_widget(
            Paragraph::new(format!("Prefix: {}", Prefix::LABEL)).style(theme::muted()),
            prefix,
        );
        let search_text = if self.searching || !self.query.is_empty() {
            format!("/ {}", self.query)
        } else {
            "/ Search commands or shortcuts".into()
        };
        let search_style = if self.searching {
            theme::title(false).bg(theme::SELECTION)
        } else {
            theme::muted()
        };
        frame.render_widget(Paragraph::new(search_text).style(search_style), search);

        let (body, lines) = self.shortcut_body(content);
        let rows = ListRows::single_lines(lines.len(), content.height);
        let scroll = self
            .scroll
            .min(lines.len().saturating_sub(usize::from(content.height)));
        frame.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), body);
        self.scrollbar
            .borrow_mut()
            .draw(frame, content, rows, scroll, true);
        let (controls, compact): (&[(&str, &str)], _) = if self.searching {
            (
                &[("Enter", "Apply"), ("Esc", "Clear")],
                "Enter Apply   Esc Clear",
            )
        } else {
            (
                &[("/", "Search"), ("↑/↓", "Scroll"), ("Esc", "Close")],
                "/ Search   ↑/↓ Scroll   Esc Close",
            )
        };
        let mut hint = theme::shortcuts(controls);
        if hint.width() > usize::from(footer.width) {
            hint = Line::styled(compact, theme::muted());
        }

        draw_footer_rule(frame, rule);
        frame.render_widget(hint, footer);
    }
}
