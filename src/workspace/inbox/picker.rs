use std::cell::{Cell, RefCell};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::{Constraint, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use ratatui_textarea::TextArea;
use time::Date;

use crate::workspace::view::{dialog_content, draw_footer_rule, shortcut_rows};
use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::{BrowseTree, subscription_details},
    theme,
    workspace::input::move_list_selection,
};

use super::feed;

const WIDTH: u16 = 61;
const MAX_ROWS: u16 = 15;
const CHROME_ROWS: u16 = 6;

#[derive(Clone)]
pub(super) enum Choice {
    Subject(Option<String>),
    Date(Date),
}

struct Entry {
    choice: Choice,
    code: String,
    label: String,
    searchable: String,
}

impl Entry {
    fn new(choice: Choice, code: String, label: String) -> Self {
        let searchable = format!("{code} {label}").to_lowercase();
        Self {
            choice,
            code,
            label,
            searchable,
        }
    }

    fn subject(key: &str) -> Self {
        let (code, label) = subscription_details(key);
        let mut entry = Self::new(Choice::Subject(Some(key.into())), code.into(), label);

        // A shared row can have a different name in each provider. Readers
        // should still find both subscriptions by the code and name in Browse.
        if let Some(node) = BrowseTree::bundled().lookup(key) {
            let aliases = format!(" {key} {} {}", node.code, node.name);
            entry.searchable.push_str(&aliases.to_lowercase());
        }

        entry
    }

    fn line(&self) -> Line<'_> {
        let mut spans = Vec::new();
        if !self.code.is_empty() {
            let color = match self.choice {
                Choice::Subject(_) => theme::ACCENT,
                Choice::Date(_) => theme::METADATA,
            };
            spans.push(Span::styled(&self.code, color));
            spans.push(Span::raw("  "));
        }
        spans.push(Span::raw(&self.label));
        Line::from(spans)
    }
}

pub(super) enum Result {
    Keep,
    Close,
    Choose(Choice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Search,
}

pub(super) struct Picker {
    title: &'static str,
    focus: Focus,
    entries: Vec<Entry>,
    search: TextArea<'static>,
    matches: Vec<usize>,
    selected: usize,
    scroll: RefCell<ListScroll>,
    hit_area: Cell<(Rect, usize)>,
    search_area: Cell<Rect>,
}

impl Picker {
    pub fn subjects(subjects: Vec<&str>, active: Option<&str>) -> Self {
        let mut entries = vec![Entry::new(
            Choice::Subject(None),
            String::new(),
            "All subjects".into(),
        )];

        let mut selected = 0;
        for key in subjects {
            if active == Some(key) {
                selected = entries.len();
            }

            entries.push(Entry::subject(key));
        }

        Self::new(
            "Followed subjects",
            "Search by name or code",
            entries,
            selected,
        )
    }

    pub fn dates(dates: impl Iterator<Item = Date>) -> Self {
        let entries = dates
            .map(|date| {
                Entry::new(
                    Choice::Date(date),
                    date.to_string(),
                    feed::date_label(date, date.year()),
                )
            })
            .collect();

        Self::new("Jump to date", "Search by arrival date", entries, 0)
    }

    fn new(
        title: &'static str,
        prompt: &'static str,
        entries: Vec<Entry>,
        selected: usize,
    ) -> Self {
        let mut search = TextArea::default();
        search.set_style(theme::dialog().bg(theme::SELECTION));
        search.set_cursor_line_style(theme::dialog().bg(theme::SELECTION));
        search.set_cursor_style(Style::default());
        search.set_placeholder_text(prompt);
        search.set_placeholder_style(theme::muted());

        Self {
            title,
            focus: Focus::List,
            search,
            selected,
            matches: (0..entries.len()).collect(),
            entries,
            scroll: RefCell::default(),
            hit_area: Cell::default(),
            search_area: Cell::default(),
        }
    }

    pub fn handle(&mut self, event: Event) -> Result {
        match event {
            Event::Key(key) => return self.key(key),
            Event::Mouse(mouse) => return self.mouse(mouse),
            Event::Paste(text) => {
                self.set_focus(Focus::Search);

                self.search
                    .insert_str(text.lines().collect::<Vec<_>>().join(" "));
                self.refilter();
            }
            _ => {}
        }

        Result::Keep
    }

    fn key(&mut self, key: KeyEvent) -> Result {
        match key.code {
            KeyCode::Esc => return Result::Close,
            KeyCode::Enter => return self.choose(),
            KeyCode::PageUp | KeyCode::PageDown => {
                let forward = key.code == KeyCode::PageDown;
                if let Some(next) = self.scroll.get_mut().page(self.selected, forward) {
                    self.selected = next;
                }
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                self.move_selection(key.code);
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let focus = if self.focus == Focus::List {
                    Focus::Search
                } else {
                    Focus::List
                };
                self.set_focus(focus);
            }
            KeyCode::Char('/') if self.list_shortcut(key) => {
                self.set_focus(Focus::Search);
            }
            KeyCode::Char('j' | 'k') if self.list_shortcut(key) => {
                self.move_selection(key.code);
            }
            _ => self.edit_search(key),
        }

        Result::Keep
    }

    fn list_shortcut(&self, key: KeyEvent) -> bool {
        self.focus == Focus::List && key.modifiers.is_empty()
    }

    fn move_selection(&mut self, code: KeyCode) {
        self.selected = move_list_selection(code, self.selected, self.matches.len(), 0);
        self.scroll.get_mut().reveal_selection();
    }

    fn edit_search(&mut self, key: KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            return;
        }

        let changed = match key.code {
            KeyCode::Char(character) if !character.is_control() => {
                self.set_focus(Focus::Search);
                self.search.insert_char(character);
                true
            }
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Right
                if self.focus == Focus::Search =>
            {
                self.search.input(key)
            }
            _ => false,
        };
        if changed {
            self.refilter();
        }
    }

    fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
        let caret = match focus {
            Focus::Search => Style::new().fg(theme::CANVAS).bg(theme::FOCUS),
            Focus::List => {
                self.scroll.get_mut().reveal_selection();
                Style::default()
            }
        };
        self.search.set_cursor_style(caret);
    }

    fn mouse(&mut self, mouse: MouseEvent) -> Result {
        let scroll = self.scroll.get_mut();
        if scroll.wheel(mouse) {
            return Result::Keep;
        }
        if let Some(scroll) = scroll.mouse(mouse) {
            if let Scroll::To(window) = scroll {
                self.selected = clamp_selection(self.selected, &window);
            }
            return Result::Keep;
        }

        let (body, start) = *self.hit_area.get_mut();
        let point = Position::new(mouse.column, mouse.row);
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return Result::Keep;
        }

        if self.search_area.get().contains(point) {
            self.set_focus(Focus::Search);
        } else if body.contains(point) {
            self.selected = start + usize::from(point.y - body.y);
            return self.choose();
        }

        Result::Keep
    }

    fn choose(&self) -> Result {
        self.matches
            .get(self.selected)
            .map_or(Result::Keep, |&index| {
                Result::Choose(self.entries[index].choice.clone())
            })
    }

    fn refilter(&mut self) {
        let query = self.search.lines()[0].to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        self.matches = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| words.iter().all(|word| entry.searchable.contains(word)))
            .map(|(index, _)| index)
            .collect();

        self.selected = 0;
        *self.scroll.get_mut() = ListScroll::default();
    }

    pub fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let (list, _) = self.hit_area.get();
        hover.paint_rows(frame, list.rows());
    }

    pub fn draw(&self, frame: &mut Frame) {
        let height = u16::try_from(self.entries.len())
            .unwrap_or(u16::MAX)
            .clamp(1, MAX_ROWS)
            + CHROME_ROWS;
        let area = frame
            .area()
            .centered(Constraint::Length(WIDTH), Constraint::Length(height));
        self.search_area.set(Rect::default());
        self.hit_area.set((Rect::default(), 0));
        if area.is_empty() {
            self.clear_scroll_geometry();
            return;
        }

        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::bordered()
                .border_style(theme::focus_rail(true))
                .style(theme::dialog())
                .title(Line::styled(
                    format!(" {} ", self.title),
                    theme::dialog_title(),
                )),
            area,
        );

        let mut body = dialog_content(area);
        if body.is_empty() {
            self.clear_scroll_geometry();
            return;
        }

        let search = Rect { height: 1, ..body };
        self.search_area.set(search);
        frame.render_widget(&self.search, search);

        body.y += 1;
        body.height -= 1;
        let compact = area.height < height;
        let show_footer = !compact && body.height > 2;
        if show_footer || (compact && body.height > 1) {
            body.y += 1;
            body.height -= 1;
        }

        // Short terminals give the footer row back to the overflowing list.
        if show_footer {
            let [list, rule, footer] = shortcut_rows(body, 1, 1);
            body = list;
            draw_footer_rule(frame, rule);

            let instructions = theme::shortcuts(&[("↵", "Select"), ("Esc", "Close")]);
            frame.render_widget(instructions, footer);
        }

        self.draw_matches(frame, body);
    }

    fn draw_matches(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() || self.matches.is_empty() {
            self.clear_scroll_geometry();
            if !area.is_empty() {
                frame.render_widget(
                    Line::styled("No matches", theme::muted()),
                    Rect { height: 1, ..area },
                );
            }
            return;
        }

        let mut scroll = self.scroll.borrow_mut();
        let rows = ListRows::single_lines(self.matches.len(), area.height);
        let body = rows.body(area);
        let window = scroll.visible(&rows, Some(self.selected));
        let hit = Rect {
            height: window.len() as u16,
            ..body
        };
        self.hit_area.set((hit, window.start));

        for (row, index) in window.clone().enumerate() {
            let bounds = Rect::new(body.x, body.y + row as u16, body.width, 1);
            let entry = &self.entries[self.matches[index]];
            let style = if index == self.selected {
                theme::title(self.focus == Focus::List).bg(theme::SELECTION)
            } else {
                theme::dialog()
            };
            frame.render_widget(Paragraph::new(entry.line()).style(style), bounds);
        }

        scroll.draw(frame, area, rows, window.start, true);
    }

    fn clear_scroll_geometry(&self) {
        let mut scroll = self.scroll.borrow_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

    #[test]
    fn mixed_picker_displays_names_and_returns_the_exact_subscription() {
        let subjects = vec!["cs.AI", "field:17", "subfield:1702"];
        let mut picker = Picker::subjects(subjects, Some("subfield:1702"));

        let entry = &picker.entries[picker.selected];
        assert_eq!(entry.code, "OpenAlex");
        assert_eq!(entry.label, "Artificial Intelligence");
        assert!(matches!(
            picker.choose(),
            Result::Choose(Choice::Subject(Some(key))) if key == "subfield:1702"
        ));

        picker.handle(Event::Paste("Computer Science".into()));
        assert_eq!(picker.matches.len(), 1);
        assert!(matches!(
            picker.choose(),
            Result::Choose(Choice::Subject(Some(key))) if key == "field:17"
        ));
    }

    #[test]
    fn mixed_picker_finds_both_native_scopes_by_their_shared_browse_name_and_code() {
        for term in ["eess.SY", "Systems and Control"] {
            let mut picker = Picker::subjects(vec!["eess.SY", "subfield:2207"], None);
            picker.handle(Event::Paste(term.into()));
            assert_eq!(picker.matches.len(), 2);

            press(&mut picker, KeyCode::Down);
            assert!(matches!(
                picker.choose(),
                Result::Choose(Choice::Subject(Some(key))) if key == "subfield:2207"
            ));
        }
    }

    #[test]
    fn subject_focus_switches_between_navigation_and_literal_search() {
        let mut picker = Picker::subjects(vec!["cs.LG", "math.KT", "cs.NI"], None);
        assert_eq!(picker.focus, Focus::List);

        assert!(matches!(
            press(&mut picker, KeyCode::Char('j')),
            Result::Keep
        ));
        assert_eq!(picker.selected, 1);
        press(&mut picker, KeyCode::Char('k'));
        assert_eq!(picker.selected, 0);
        assert!(picker.search.lines()[0].is_empty());

        press(&mut picker, KeyCode::Char('/'));
        press(&mut picker, KeyCode::Char('j'));
        press(&mut picker, KeyCode::Char('k'));
        assert_eq!(picker.search.lines()[0], "jk");
        assert!(picker.matches.is_empty());
        assert!(matches!(press(&mut picker, KeyCode::Enter), Result::Keep));

        let mut picker = Picker::subjects(vec!["cs.LG", "math.KT", "cs.NI"], None);
        press(&mut picker, KeyCode::Tab);
        for character in "k-theory".chars() {
            press(&mut picker, KeyCode::Char(character));
        }
        assert_eq!(picker.focus, Focus::Search);
        assert_eq!(picker.search.lines()[0], "k-theory");
        assert!(matches!(
            press(&mut picker, KeyCode::Enter),
            Result::Choose(Choice::Subject(Some(code))) if code == "math.KT"
        ));
    }

    #[test]
    fn navigation_works_with_search_focused_or_with_focus_returned_to_the_list() {
        let mut picker = Picker::subjects(vec!["cs.LG", "cs.NI"], None);
        for character in "ing".chars() {
            press(&mut picker, KeyCode::Char(character));
        }
        assert_eq!(picker.focus, Focus::Search);

        press(&mut picker, KeyCode::Down);
        assert_eq!(picker.selected, 1);
        assert_eq!(picker.focus, Focus::Search);

        press(&mut picker, KeyCode::BackTab);
        press(&mut picker, KeyCode::Char('k'));
        assert_eq!(picker.selected, 0);
        assert_eq!(picker.search.lines()[0], "ing");
        assert!(matches!(press(&mut picker, KeyCode::Esc), Result::Close));
    }

    #[test]
    fn compact_scrollbar_tracks_keyboard_wheel_and_drag_before_mouse_selection() {
        let subjects = [
            "cs.AI", "cs.AR", "cs.CC", "cs.CE", "cs.CG", "cs.CL", "cs.CV", "cs.CY",
        ];
        let mut picker = Picker::subjects(subjects.to_vec(), None);
        let initial = draw(&picker, 40, 8);
        let (list, start) = picker.hit_area.get();
        let track_x = list.right();
        assert_eq!(start, 0);
        assert_eq!(list.height, 4);
        assert_eq!(initial[(track_x, list.y)].symbol(), "▐");

        press(&mut picker, KeyCode::PageDown);
        let page = draw(&picker, 40, 8);
        assert_eq!(picker.hit_area.get().1, usize::from(list.height));
        assert_eq!(page[(track_x, list.y)].symbol(), "▕");

        press(&mut picker, KeyCode::Home);
        draw(&picker, 40, 8);
        let wheel = mouse(MouseEventKind::ScrollDown, list.x, list.y);
        assert!(matches!(picker.handle(wheel), Result::Keep));
        let wheeled = draw(&picker, 40, 8);
        assert_eq!(picker.hit_area.get().1, 1);
        assert_eq!(picker.selected, 0);

        let thumb_y = (list.y..list.bottom())
            .find(|&row| wheeled[(track_x, row)].symbol() == "▐")
            .unwrap();
        let grab = mouse(MouseEventKind::Down(MouseButton::Left), track_x, thumb_y);
        let drag = mouse(
            MouseEventKind::Drag(MouseButton::Left),
            track_x,
            list.bottom(),
        );
        let release = mouse(
            MouseEventKind::Up(MouseButton::Left),
            track_x,
            list.bottom(),
        );
        assert!(matches!(picker.handle(grab), Result::Keep));
        assert!(matches!(picker.handle(drag), Result::Keep));
        assert!(matches!(picker.handle(release), Result::Keep));

        let bottom = draw(&picker, 40, 8);
        assert_eq!(
            picker.hit_area.get().1,
            subjects.len() + 1 - usize::from(list.height)
        );
        assert_eq!(bottom[(track_x, list.bottom() - 1)].symbol(), "▐");

        let click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            list.x,
            list.bottom() - 1,
        );
        assert!(matches!(
            picker.handle(click),
            Result::Choose(Choice::Subject(Some(code))) if code == "cs.CY"
        ));
    }

    #[test]
    fn clicking_search_focuses_input_and_a_single_match_hides_the_scrollbar() {
        let mut picker = Picker::subjects(vec!["cs.LG", "math.KT", "cs.NI", "cs.AI"], None);
        let overflowing = draw(&picker, 40, 8);
        assert!(
            overflowing
                .content()
                .iter()
                .any(|cell| cell.symbol() == "▐")
        );

        let search = picker.search_area.get();
        let click = mouse(MouseEventKind::Down(MouseButton::Left), search.x, search.y);
        assert!(matches!(picker.handle(click), Result::Keep));
        assert_eq!(picker.focus, Focus::Search);
        press(&mut picker, KeyCode::Char('k'));
        press(&mut picker, KeyCode::Char('-'));

        let filtered = draw(&picker, 40, 8);
        assert!(
            filtered
                .content()
                .iter()
                .all(|cell| cell.symbol() != "▐" && cell.symbol() != "▕")
        );
        assert_eq!(picker.search.lines()[0], "k-");
        assert!(matches!(
            press(&mut picker, KeyCode::Enter),
            Result::Choose(Choice::Subject(Some(code))) if code == "math.KT"
        ));
    }

    #[test]
    fn date_picker_highlights_with_jk_and_scrolls_until_search_narrows_the_list() {
        let first_date = Date::from_calendar_date(2025, time::Month::January, 1).unwrap();
        let dates: Vec<_> = (0..8)
            .rev()
            .map(|offset| first_date + time::Duration::days(offset))
            .collect();

        let mut picker = Picker::dates(dates.iter().copied());
        let initial = draw(&picker, 40, 8);
        let (list, _) = picker.hit_area.get();
        let track_x = list.right();
        assert_eq!(initial[(track_x, list.y)].symbol(), "▐");
        assert_eq!(initial[(list.x, list.y)].fg, theme::METADATA);
        assert_eq!(initial[(list.x, list.y)].bg, theme::SELECTION);

        for _ in 0..list.height {
            assert!(matches!(
                press(&mut picker, KeyCode::Char('j')),
                Result::Keep
            ));
        }
        draw(&picker, 40, 8);
        assert_eq!(picker.hit_area.get().1, 1);

        press(&mut picker, KeyCode::Char('k'));
        let highlighted = dates[usize::from(list.height) - 1];
        assert!(matches!(
            press(&mut picker, KeyCode::Enter),
            Result::Choose(Choice::Date(date)) if date == highlighted
        ));

        press(&mut picker, KeyCode::Char('/'));
        press(&mut picker, KeyCode::Char('j'));
        press(&mut picker, KeyCode::Char('k'));
        assert_eq!(picker.search.lines()[0], "jk");
        assert!(matches!(press(&mut picker, KeyCode::Enter), Result::Keep));

        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Backspace);
        for character in first_date.to_string().chars() {
            press(&mut picker, KeyCode::Char(character));
        }

        let filtered = draw(&picker, 40, 8);
        assert!(
            filtered
                .content()
                .iter()
                .all(|cell| cell.symbol() != "▐" && cell.symbol() != "▕")
        );
        assert!(matches!(
            press(&mut picker, KeyCode::Enter),
            Result::Choose(Choice::Date(date)) if date == first_date
        ));
    }

    #[test]
    fn resizing_until_the_list_is_hidden_clears_previous_mouse_targets() {
        let mut picker = Picker::subjects(vec!["cs.LG", "math.KT", "cs.NI", "cs.AI"], None);
        draw(&picker, 40, 8);
        let (list, _) = picker.hit_area.get();

        draw(&picker, 4, 2);
        let click = mouse(MouseEventKind::Down(MouseButton::Left), list.x, list.y);
        assert!(matches!(picker.handle(click), Result::Keep));
        assert_eq!(picker.hit_area.get(), (Rect::default(), 0));
        assert!(picker.scroll.get_mut().page(0, true).is_none());
    }

    fn draw(picker: &Picker, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| picker.draw(frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn press(picker: &mut Picker, code: KeyCode) -> Result {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        picker.handle(Event::Key(key))
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }
}
