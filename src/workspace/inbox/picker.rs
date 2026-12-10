use std::cell::{Cell, RefCell};

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Margin, Position, Rect},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use ratatui_textarea::TextArea;
use time::Date;

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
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

    fn line(&self) -> Line<'_> {
        let mut spans = Vec::new();
        if !self.code.is_empty() {
            spans.push(Span::styled(
                &self.code,
                theme::title(false).fg(theme::ACCENT),
            ));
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

pub(super) struct Picker {
    title: &'static str,
    entries: Vec<Entry>,
    search: TextArea<'static>,
    matches: Vec<usize>,
    selected: usize,
    scroll: RefCell<ListScroll>,
    hit_area: Cell<(Rect, usize)>,
}

impl Picker {
    pub fn subjects(subjects: Vec<&str>, active: Option<&str>) -> Self {
        let mut entries = vec![Entry::new(
            Choice::Subject(None),
            String::new(),
            "All subjects".into(),
        )];
        let taxonomy = Taxonomy::bundled();
        entries.extend(subjects.into_iter().map(|code| {
            Entry::new(
                Choice::Subject(Some(code.into())),
                code.into(),
                taxonomy.subject_label(code).into_owned(),
            )
        }));

        let selected = active.and_then(|code| entries.iter().position(|entry| entry.code == code));
        Self::new(
            "Filter subjects",
            "Search by name or code",
            entries,
            selected.unwrap_or(0),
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
        search.set_cursor_style(theme::active_tab(true));
        search.set_placeholder_text(prompt);
        search.set_placeholder_style(theme::muted());

        Self {
            title,
            search,
            selected,
            matches: (0..entries.len()).collect(),
            entries,
            scroll: RefCell::default(),
            hit_area: Cell::default(),
        }
    }

    pub fn handle(&mut self, event: Event) -> Result {
        match event {
            Event::Key(key) => match key.code {
                KeyCode::Esc => return Result::Close,
                KeyCode::Enter => return self.choose(),
                KeyCode::PageUp | KeyCode::PageDown => {
                    if let Some(next) = self
                        .scroll
                        .get_mut()
                        .page(self.selected, key.code == KeyCode::PageDown)
                    {
                        self.selected = next;
                    }
                }
                KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                    self.selected =
                        move_list_selection(key.code, self.selected, self.matches.len(), 0);
                    self.scroll.get_mut().reveal_selection();
                }
                KeyCode::Char(_)
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Left
                | KeyCode::Right => {
                    let modified = key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    );
                    if !modified && self.search.input(key) {
                        self.refilter();
                    }
                }
                _ => {}
            },
            Event::Mouse(mouse) => return self.mouse(mouse),
            Event::Paste(text) => {
                self.search
                    .insert_str(text.lines().collect::<Vec<_>>().join(" "));
                self.refilter();
            }
            _ => {}
        }

        Result::Keep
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
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) && body.contains(point) {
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

    pub fn draw(&self, frame: &mut Frame) {
        let height = u16::try_from(self.entries.len())
            .unwrap_or(u16::MAX)
            .clamp(1, MAX_ROWS);
        let area = frame.area().centered(
            Constraint::Length(WIDTH),
            Constraint::Length(height + CHROME_ROWS),
        );
        if area.is_empty() {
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

        let mut body = area.inner(Margin::new(2, 1));
        if body.is_empty() {
            return;
        }

        frame.render_widget(&self.search, Rect { height: 1, ..body });
        body.y += 1;
        body.height -= 1;
        if body.height > 2 {
            body.y += 1;
            body.height -= 2;
            let instructions = theme::shortcuts(&[("↵", "Select"), ("Esc", "Close")]);
            frame.render_widget(
                instructions,
                Rect::new(body.x, body.bottom(), body.width, 1),
            );
        }

        self.draw_matches(frame, body);
    }

    fn draw_matches(&self, frame: &mut Frame, area: Rect) {
        let mut scroll = self.scroll.borrow_mut();
        self.hit_area.set((Rect::default(), 0));
        if area.is_empty() || self.matches.is_empty() {
            scroll.clear_geometry();
            if !area.is_empty() {
                frame.render_widget(
                    Line::styled("No matches", theme::muted()),
                    Rect { height: 1, ..area },
                );
            }
            return;
        }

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
                theme::active_tab(true)
            } else {
                theme::dialog()
            };
            frame.render_widget(Paragraph::new(entry.line()).style(style), bounds);
        }

        scroll.draw(frame, area, rows, window.start, true);
    }
}
