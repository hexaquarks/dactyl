mod command;
mod edit;
mod history;
mod motion;

#[cfg(test)]
mod tests;

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_textarea::{CursorMove, DataCursor, TextArea};
use unicode_segmentation::UnicodeSegmentation;

use super::markdown_editor_key;
use edit::{InsertAt, Operator, Register};
use history::{History, UndoGroup};
use motion::{Direction, Find, Motion, Object};
use motion::{advance, jump, line_end, normal_column, retreat};

const MAX_COUNT: usize = 100_000;
const MAX_REPEAT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const HISTORY_EDITS: usize = 4096;

#[derive(Clone, Copy, Default)]
struct Count(usize);

impl Count {
    fn append(&mut self, digit: usize) {
        self.0 = (self.0 * 10 + digit).min(MAX_COUNT);
    }

    fn get(self) -> usize {
        self.0.max(1)
    }

    fn explicit(self) -> Option<usize> {
        (self.0 != 0).then_some(self.0)
    }

    fn combine(self, inner: Self) -> Self {
        match (self.explicit(), inner.explicit()) {
            (Some(outer), Some(inner)) => Self(outer.saturating_mul(inner).min(MAX_COUNT)),
            _ => Self(self.0.max(inner.0)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisualKind {
    Characters,
    Lines,
    Block,
}

#[derive(Clone)]
pub(super) enum Selection {
    Characters(Range<DataCursor>),
    Lines(Range<usize>),
    Block {
        rows: Range<usize>,
        columns: Range<usize>,
    },
}

impl Selection {
    pub(super) fn row_columns(&self, row: usize, line: &str) -> Option<Range<usize>> {
        match self {
            Self::Characters(range) if (range.start.0..=range.end.0).contains(&row) => {
                let start = if row == range.start.0 {
                    range.start.1
                } else {
                    0
                };
                let end = if row == range.end.0 {
                    range.end.1
                } else {
                    line_end(line)
                };
                (start < end || row < range.end.0).then_some(start..end)
            }
            Self::Lines(rows) if rows.contains(&row) => Some(0..line_end(line)),
            Self::Block { rows, columns } if rows.contains(&row) => {
                Some(edit::block_columns(line, columns))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Visual {
    kind: VisualKind,
    anchor: DataCursor,
    exclusive_end: bool,
}

impl Visual {
    fn selection(self, lines: &[String], cursor: DataCursor) -> Selection {
        let start = self.anchor.min(cursor);
        let end = self.anchor.max(cursor);
        let rows = start.0..end.0 + 1;

        match self.kind {
            VisualKind::Characters => {
                let end_col = if self.exclusive_end {
                    end.1
                } else {
                    advance(&lines[end.0], end.1, 1)
                };
                Selection::Characters(start..DataCursor(end.0, end_col))
            }
            VisualKind::Lines => Selection::Lines(rows),
            VisualKind::Block => {
                let left = self.anchor.1.min(cursor.1);
                let right =
                    advance(&lines[end.0], end.1, 1).max(advance(&lines[start.0], start.1, 1));
                Selection::Block {
                    rows,
                    columns: left..right,
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SelectionSize {
    Characters(usize),
    AcrossLines { rows: usize, last_column: usize },
    Lines(usize),
    Block { rows: usize, columns: usize },
}

impl SelectionSize {
    fn of(selection: &Selection, lines: &[String]) -> Self {
        match selection {
            Selection::Characters(range) if range.start.0 == range.end.0 => {
                Self::Characters(edit::text_in(lines, range).graphemes(true).count())
            }
            Selection::Characters(range) => {
                let last_line = &lines[range.end.0];
                let end = motion::byte_at(last_line, range.end.1);
                Self::AcrossLines {
                    rows: range.end.0 - range.start.0,
                    last_column: last_line[..end].graphemes(true).count(),
                }
            }
            Selection::Lines(rows) => Self::Lines(rows.len()),
            Selection::Block { rows, columns } => Self::Block {
                rows: rows.len(),
                columns: columns.len(),
            },
        }
    }

    fn at(self, lines: &[String], start: DataCursor) -> Selection {
        match self {
            Self::Characters(columns) => {
                let end = advance(&lines[start.0], start.1, columns);
                Selection::Characters(start..DataCursor(start.0, end))
            }
            Self::AcrossLines { rows, last_column } => {
                let row = (start.0 + rows).min(lines.len() - 1);
                let col = advance(&lines[row], 0, last_column);
                Selection::Characters(start..DataCursor(row, col).max(start))
            }
            Self::Lines(rows) => Selection::Lines(start.0..(start.0 + rows).min(lines.len())),
            Self::Block { rows, columns } => Selection::Block {
                rows: start.0..(start.0 + rows).min(lines.len()),
                columns: start.1..start.1 + columns,
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Target {
    Motion(Motion),
    Object(Object, bool),
    Lines,
    CharactersRight,
    CharactersLeft,
    Visual(SelectionSize),
}

#[derive(Clone, Copy)]
enum Edit {
    Insert(InsertAt),
    Operate(Operator, Target),
    Replace(char),
    ToggleCase,
    Paste(bool),
    PasteOver(SelectionSize, bool),
    Join(bool),
}

#[derive(Default)]
enum Pending {
    #[default]
    None,
    G,
    Find(Direction, bool),
    Object(bool),
    Replace,
}

#[derive(Clone)]
enum InsertAction {
    Key(KeyEvent),
    Paste(String),
}

struct InsertSession {
    edit: Edit,
    count: Count,
    actions: Vec<InsertAction>,
    group: UndoGroup,
}

#[derive(Clone)]
struct LastChange {
    edit: Edit,
    count: Count,
    actions: Vec<InsertAction>,
}

struct Search {
    direction: Direction,
    query: String,
    whole_word: bool,
}

struct SearchPrompt {
    direction: Direction,
    query: String,
}

#[derive(Default)]
pub(super) struct Vim {
    count: Count,
    pending: Pending,
    operator: Option<(Operator, Count)>,
    visual: Option<Visual>,
    insert: Option<InsertSession>,
    register: Option<Register>,
    last_find: Option<Find>,
    last_change: Option<LastChange>,
    search: Option<Search>,
    prompt: Option<SearchPrompt>,
    goal_column: Option<usize>,
    history: History,
    message: Option<&'static str>,
}

impl Vim {
    pub(super) fn inserting(&self) -> bool {
        self.insert.is_some()
    }

    pub(super) fn label(&self) -> &'static str {
        if self.inserting() {
            return "INSERT";
        }

        match self.visual.map(|visual| visual.kind) {
            Some(VisualKind::Characters) => "VISUAL",
            Some(VisualKind::Lines) => "V-LINE",
            Some(VisualKind::Block) => "V-BLOCK",
            None => "NORMAL",
        }
    }

    pub(super) fn status(&self) -> Option<String> {
        if let Some(prompt) = &self.prompt {
            let marker = if prompt.direction == Direction::Forward {
                '/'
            } else {
                '?'
            };
            return Some(format!("{marker}{}", prompt.query));
        }

        self.message.map(str::to_owned)
    }

    pub(super) fn escape_label(&self) -> Option<&'static str> {
        if self.prompt.is_some() {
            return Some("Cancel");
        }

        (self.insert.is_some() || self.visual.is_some() || self.command_pending())
            .then_some("Normal")
    }

    pub(super) fn selection(&self, widget: &TextArea<'_>) -> Option<Selection> {
        self.visual
            .map(|visual| visual.selection(widget.lines(), widget.cursor()))
    }

    pub(super) fn selection_text(&self, widget: &TextArea<'_>) -> Option<String> {
        Some(self.selection(widget)?.text(widget.lines()).as_text())
    }

    pub(super) fn reset(&mut self, widget: &mut TextArea<'_>) -> bool {
        let modified = self.finish_insert_group(widget, true);
        *self = Self::default();
        widget.cancel_selection();
        modified
    }

    pub(super) fn escape(&mut self, widget: &mut TextArea<'_>) -> Option<bool> {
        if self.prompt.take().is_some() {
            self.cancel_command();
            return Some(false);
        }
        self.escape_label()?;

        self.cancel_command();
        self.visual = None;
        self.message = None;
        Some(self.finish_insert_group(widget, true))
    }

    pub(super) fn key(
        &mut self,
        widget: &mut TextArea<'_>,
        key: KeyEvent,
        page_rows: usize,
    ) -> bool {
        self.message = None;
        if self.prompt.is_some() {
            return self.search_key(widget, key);
        }
        if self.insert.is_some() {
            return self.insert_key(widget, key);
        }

        self.normal_key(widget, key, page_rows)
    }

    pub(super) fn searching(&self) -> bool {
        self.prompt.is_some()
    }

    pub(super) fn paste_query(&mut self, text: &str) -> bool {
        let Some(prompt) = &mut self.prompt else {
            return false;
        };
        prompt
            .query
            .push_str(text.split('\n').next().unwrap_or_default());

        true
    }

    pub(super) fn paste(&mut self, widget: &mut TextArea<'_>, text: String) -> bool {
        self.cancel_command();
        if let Some(selection) = self.selection(widget) {
            let size = SelectionSize::of(&selection, widget.lines());
            self.run_edit(
                widget,
                Edit::Operate(Operator::Change, Target::Visual(size)),
                Count::default(),
            );
        } else if self.insert.is_none() {
            self.run_edit(widget, Edit::Insert(InsertAt::Here), Count::default());
        }

        self.apply_insert(widget, InsertAction::Paste(text))
    }

    pub(super) fn scroll(&mut self, widget: &mut TextArea<'_>, down: bool) {
        self.goal_column = None;
        if self.insert.is_some() {
            widget.move_cursor(if down {
                CursorMove::Down
            } else {
                CursorMove::Up
            });
        } else {
            let delta = if down { 1 } else { -1 };
            self.move_for(widget, Motion::Screen(delta), Count::default());
        }
    }

    fn command_pending(&self) -> bool {
        self.operator.is_some() || !matches!(self.pending, Pending::None) || self.count.0 != 0
    }

    fn cancel_command(&mut self) {
        self.operator = None;
        self.pending = Pending::None;
        self.count = Count::default();
    }

    fn move_for(&mut self, widget: &mut TextArea<'_>, motion: Motion, count: Count) {
        let before = widget.cursor();
        let goal = if matches!(motion, Motion::Logical(_)) {
            *self.goal_column.get_or_insert(before.1)
        } else {
            self.goal_column = None;
            before.1
        };

        if let Some(destination) = self.destination(widget, motion, count, goal) {
            if let Some(visual) = &mut self.visual {
                visual.exclusive_end = false;
            }
            jump(widget, destination.cursor);
            normalize(widget);
        } else if matches!(motion, Motion::Search(_)) {
            self.message = Some("Pattern not found");
        }
    }

    fn destination(
        &self,
        widget: &TextArea<'_>,
        motion: Motion,
        count: Count,
        goal: usize,
    ) -> Option<motion::Destination> {
        let from = widget.cursor();
        let lines = widget.lines();
        let cursor = match motion {
            Motion::Search(direction) => {
                let search = self.search.as_ref()?;
                motion::search(
                    lines,
                    from,
                    &search.query,
                    search.whole_word,
                    direction,
                    count.get(),
                )?
            }
            Motion::Screen(delta) => {
                let screen = widget.screen_cursor();
                let rows = delta.saturating_mul(count.get() as isize);
                let row = screen.row.saturating_add_signed(rows);
                widget.screen_to_data(row, screen.col)
            }
            _ => return motion::resolve(lines, from, motion, count, goal),
        };

        Some(motion::Destination {
            cursor,
            inclusive: false,
            linewise: false,
        })
    }

    fn target(
        &self,
        widget: &TextArea<'_>,
        operator: Operator,
        target: Target,
        count: Count,
    ) -> Option<Selection> {
        let from = widget.cursor();
        let lines = widget.lines();
        let line = &lines[from.0];
        let steps = count.get();

        Some(match target {
            Target::Visual(size) => self
                .selection(widget)
                .unwrap_or_else(|| size.at(lines, from)),
            Target::Lines => Selection::Lines(from.0..(from.0 + steps).min(lines.len())),
            Target::CharactersRight => {
                let end = DataCursor(from.0, advance(line, from.1, steps));
                Selection::Characters(from..end)
            }
            Target::CharactersLeft => {
                let start = DataCursor(from.0, retreat(line, from.1, steps));
                Selection::Characters(start..from)
            }
            Target::Object(object, around) => {
                motion::object_selection(lines, from, object, around, steps)?
            }
            Target::Motion(motion) => self.motion_target(widget, operator, motion, count)?,
        })
    }

    fn motion_target(
        &self,
        widget: &TextArea<'_>,
        operator: Operator,
        motion: Motion,
        count: Count,
    ) -> Option<Selection> {
        let from = widget.cursor();
        let lines = widget.lines();
        let line = &lines[from.0];

        if let Motion::WordStart(big) = motion
            && operator == Operator::Change
            && line
                .chars()
                .nth(from.1)
                .is_some_and(|ch| !ch.is_whitespace())
        {
            let destination = motion::change_word_end(lines, from, count.get(), big);
            return Some(Selection::Characters(from..destination));
        }

        let mut destination = self.destination(widget, motion, count, from.1)?;
        if destination.linewise {
            if destination.cursor.0 == from.0 && matches!(motion, Motion::Logical(_)) {
                return None;
            }

            let first = from.0.min(destination.cursor.0);
            let last = from.0.max(destination.cursor.0);
            return Some(Selection::Lines(first..last + 1));
        }

        // A word operator stops at the end of the last word on a line, without
        // joining the next line simply because it starts with another word.
        if let Motion::WordStart(_) = motion
            && destination.cursor.0 > from.0
        {
            let prior = if count.get() == 1 {
                from
            } else {
                self.destination(widget, motion, Count(count.get() - 1), from.1)?
                    .cursor
            };
            if prior.0 < destination.cursor.0 {
                destination.cursor = DataCursor(prior.0, line_end(&lines[prior.0]));
            }
        }

        let start = from.min(destination.cursor);
        let mut end = from.max(destination.cursor);
        if destination.inclusive {
            end.1 = advance(&lines[end.0], end.1, 1);
        }

        Some(Selection::Characters(start..end))
    }

    fn run_edit(&mut self, widget: &mut TextArea<'_>, edit: Edit, count: Count) -> bool {
        self.goal_column = None;
        let before = widget.cursor();
        let (steps, insert) = self.begin_edit(widget, edit, count);
        let after = widget.cursor();
        let group = UndoGroup {
            before,
            after,
            steps,
        };
        if insert {
            self.insert = Some(InsertSession {
                edit,
                count,
                group,
                actions: Vec::new(),
            });
        } else if steps > 0 {
            normalize(widget);
            self.history.record(UndoGroup {
                after: widget.cursor(),
                ..group
            });
            self.last_change = Some(LastChange {
                edit,
                count,
                actions: Vec::new(),
            });
        }

        steps > 0
    }

    fn begin_edit(&mut self, widget: &mut TextArea<'_>, edit: Edit, count: Count) -> (usize, bool) {
        let steps = match edit {
            Edit::Insert(at) => return (at.prepare(widget), true),
            Edit::Operate(operator, target) => {
                let Some(selection) = self.target(widget, operator, target, count) else {
                    if matches!(target, Target::Motion(Motion::Search(_))) {
                        self.message = Some("Pattern not found");
                    }
                    return (0, false);
                };

                let was_visual = self.visual.take().is_some();
                if matches!(
                    operator,
                    Operator::Change | Operator::Delete | Operator::Yank
                ) {
                    let register = selection.text(widget.lines());
                    if !matches!(&register, Register::Characters(text) if text.is_empty()) {
                        self.register = Some(register);
                    }
                }

                let steps = edit::operate(widget, &selection, operator);
                if operator == Operator::Yank && was_visual {
                    jump(widget, selection.start());
                    normalize(widget);
                }

                return (steps, operator == Operator::Change);
            }
            Edit::ToggleCase => edit::toggle_case(widget, count),
            Edit::Replace(ch) => self.replace_character(widget, ch, count),
            Edit::Paste(after) => self
                .register
                .as_ref()
                .map_or(0, |register| edit::paste(widget, register, after, count)),
            Edit::PasteOver(size, swap) => self.paste_over(widget, size, count, swap),
            Edit::Join(space) => edit::join(widget, count, space),
        };

        (steps, false)
    }

    fn replace_character(&self, widget: &mut TextArea<'_>, ch: char, count: Count) -> usize {
        let from = widget.cursor();
        let line = &widget.lines()[from.0];
        let rest = &line[motion::byte_at(line, from.1)..];
        if rest.graphemes(true).take(count.get()).count() < count.get() {
            return 0;
        }

        let end = DataCursor(from.0, advance(line, from.1, count.get()));
        let replacement = ch.to_string().repeat(count.get());
        let steps = edit::replace(widget, from..end, &replacement);
        if steps > 0 {
            jump(widget, DataCursor(from.0, from.1 + count.get() - 1));
        }

        steps
    }

    fn paste_over(
        &mut self,
        widget: &mut TextArea<'_>,
        size: SelectionSize,
        count: Count,
        swap: bool,
    ) -> usize {
        let Some(register) = self.register.clone() else {
            return 0;
        };
        let selection = self
            .selection(widget)
            .unwrap_or_else(|| size.at(widget.lines(), widget.cursor()));
        let replacement = register.as_text();
        let Some(mut text) = edit::repeated(&replacement, count.get()) else {
            return 0;
        };

        if let Selection::Block { rows, .. } = &selection
            && text.len().saturating_mul(rows.len()) > MAX_REPEAT_BYTES
        {
            return 0;
        }
        if swap {
            self.register = Some(selection.text(widget.lines()));
        }

        self.visual = None;
        match selection {
            Selection::Characters(range) => {
                let start = range.start;
                let steps = edit::replace(widget, range, &text);
                jump(widget, start);
                steps
            }
            Selection::Lines(rows) => {
                let start = DataCursor(rows.start, 0);
                let last = rows.end - 1;
                let end = DataCursor(last, line_end(&widget.lines()[last]));
                if matches!(register, Register::Lines(_)) {
                    text.pop();
                }
                let steps = edit::replace(widget, start..end, &text);
                jump(widget, start);
                steps
            }
            Selection::Block { ref rows, .. } => {
                let steps = edit::operate(widget, &selection, Operator::Delete);
                if matches!(register, Register::Characters(_)) && !text.contains('\n') {
                    let start = widget.cursor();
                    let pieces = vec![text; rows.len()];
                    return steps + edit::paste_block(widget, &pieces, start, 1);
                }

                steps + edit::paste(widget, &register, false, count)
            }
        }
    }

    fn insert_key(&mut self, widget: &mut TextArea<'_>, key: KeyEvent) -> bool {
        if let (KeyCode::Char(ch @ ('u' | 'r')), KeyModifiers::CONTROL) = (key.code, key.modifiers)
        {
            let cursor = widget.cursor();
            self.finish_insert_group(widget, false);
            let modified = self.rewind(widget, Count::default(), ch == 'r');
            if !modified {
                jump(widget, cursor);
            }
            self.run_edit(widget, Edit::Insert(InsertAt::Here), Count::default());
            return modified;
        }

        if (key.code, key.modifiers) == (KeyCode::Char('y'), KeyModifiers::CONTROL) {
            let text = widget.yank_text();
            return self.apply_insert(widget, InsertAction::Paste(text));
        }

        self.apply_insert(widget, InsertAction::Key(key))
    }

    fn apply_insert(&mut self, widget: &mut TextArea<'_>, action: InsertAction) -> bool {
        let Some(session) = &mut self.insert else {
            return false;
        };

        let before = widget.cursor();
        let changed = insert_action(widget, &action);
        if changed || widget.cursor() != before {
            session.actions.push(action);
        }
        session.group.steps += usize::from(changed);

        changed
    }

    fn finish_insert_group(&mut self, widget: &mut TextArea<'_>, leave_insert: bool) -> bool {
        let Some(mut session) = self.insert.take() else {
            return false;
        };

        let extra = repeat_insert(widget, session.edit, session.count, &session.actions);
        session.group.steps += extra;
        if leave_insert {
            let DataCursor(row, col) = widget.cursor();
            jump(
                widget,
                DataCursor(row, retreat(&widget.lines()[row], col, 1)),
            );
            normalize(widget);
        }

        session.group.after = widget.cursor();
        if session.group.steps > 0 {
            self.history.record(session.group);
            self.last_change = Some(LastChange {
                edit: session.edit,
                count: session.count,
                actions: session.actions,
            });
        }

        extra > 0
    }

    fn rewind(&mut self, widget: &mut TextArea<'_>, count: Count, redo: bool) -> bool {
        self.visual = None;
        let mut modified = false;

        for _ in 0..count.get() {
            if !self.history.step(widget, redo) {
                break;
            }

            modified = true;
        }

        self.goal_column = None;
        normalize(widget);
        modified
    }

    fn repeat_change(&mut self, widget: &mut TextArea<'_>, count: Count) -> bool {
        let Some(change) = self.last_change.clone() else {
            return false;
        };

        let count = count.explicit().map_or(change.count, Count);
        let before = widget.cursor();
        let (mut steps, insert) = self.begin_edit(widget, change.edit, count);
        if insert {
            for action in &change.actions {
                steps += usize::from(insert_action(widget, action));
            }
            steps += repeat_insert(widget, change.edit, count, &change.actions);
            let DataCursor(row, col) = widget.cursor();
            jump(
                widget,
                DataCursor(row, retreat(&widget.lines()[row], col, 1)),
            );
        }

        normalize(widget);
        let after = widget.cursor();
        self.history.record(UndoGroup {
            before,
            after,
            steps,
        });
        self.goal_column = None;

        steps > 0
    }

    fn search_key(&mut self, widget: &mut TextArea<'_>, key: KeyEvent) -> bool {
        let Some(prompt) = &mut self.prompt else {
            return false;
        };

        match (key.code, key.modifiers) {
            (KeyCode::Enter, KeyModifiers::NONE) => {
                let prompt = self.prompt.take().expect("search prompt is open");
                if !prompt.query.is_empty() {
                    self.search = Some(Search {
                        direction: prompt.direction,
                        query: prompt.query,
                        whole_word: false,
                    });
                } else if let Some(search) = &mut self.search {
                    search.direction = prompt.direction;
                }

                if self.search.is_none() {
                    self.cancel_command();
                    return false;
                }

                return self.apply_motion(widget, Motion::Search(prompt.direction));
            }
            (KeyCode::Backspace, _) => {
                prompt.query.pop();
            }
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) if !ch.is_control() => {
                prompt.query.push(ch);
            }
            _ => {}
        }

        false
    }

    fn search_word(&mut self, widget: &mut TextArea<'_>, ch: char) {
        let count = std::mem::take(&mut self.count);
        let from = widget.cursor();
        let Some(Selection::Characters(range)) =
            motion::object_selection(widget.lines(), from, Object::Word(false), false, 1)
        else {
            return;
        };
        let query = edit::text_in(widget.lines(), &range);
        let keyword = query.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
        if query.trim().is_empty() {
            return;
        }

        let direction = if ch == '*' {
            Direction::Forward
        } else {
            Direction::Backward
        };
        self.search = Some(Search {
            direction,
            query,
            whole_word: keyword,
        });
        jump(widget, range.start);
        self.move_for(widget, Motion::Search(direction), count);
    }
}

fn normalize(widget: &mut TextArea<'_>) {
    let DataCursor(row, col) = widget.cursor();
    let col = normal_column(&widget.lines()[row], col);
    jump(widget, DataCursor(row, col));
}

fn insert_action(widget: &mut TextArea<'_>, action: &InsertAction) -> bool {
    match action {
        InsertAction::Key(key) => {
            let changed = markdown_editor_key(widget, *key);

            // Shifted navigation must never leave a second, hidden selection behind.
            widget.cancel_selection();
            changed
        }
        InsertAction::Paste(text) => widget.insert_str(text),
    }
}

fn repeat_insert(
    widget: &mut TextArea<'_>,
    edit: Edit,
    count: Count,
    actions: &[InsertAction],
) -> usize {
    if let Edit::Operate(Operator::Change, Target::Visual(SelectionSize::Block { rows, .. })) = edit
    {
        let Some(text) = inserted_text(actions) else {
            return 0;
        };
        if text.is_empty()
            || text.contains('\n')
            || text.len().saturating_mul(rows) > MAX_REPEAT_BYTES
        {
            return 0;
        }

        let end = widget.cursor();
        let start = DataCursor(end.0 + 1, end.1.saturating_sub(text.chars().count()));
        let remaining = (rows - 1).min(widget.lines().len().saturating_sub(start.0));
        if remaining == 0 {
            return 0;
        }

        let steps = edit::paste_block(widget, &vec![text; remaining], start, 1);
        jump(widget, end);
        return steps;
    }

    let Edit::Insert(at) = edit else {
        return 0;
    };
    if count.get() == 1 {
        return 0;
    }

    let opening_line = matches!(at, InsertAt::Above | InsertAt::Below);
    if let Some(mut text) = inserted_text(actions) {
        if opening_line {
            let line = &widget.lines()[widget.cursor().0];
            let indent: String = line.chars().take_while(|ch| ch.is_whitespace()).collect();
            text = format!("\n{indent}{text}");
        }

        let Some(extra) = edit::repeated(&text, count.get() - 1) else {
            return 0;
        };
        return usize::from(widget.insert_str(extra));
    }

    if opening_line || actions.len().saturating_mul(count.get()) > HISTORY_EDITS {
        return 0;
    }

    let bytes = actions.iter().fold(0usize, |bytes, action| {
        let size = match action {
            InsertAction::Key(_) => char::MAX.len_utf8(),
            InsertAction::Paste(text) => text.len(),
        };
        bytes.saturating_add(size)
    });
    if bytes.saturating_mul(count.get()) > MAX_REPEAT_BYTES {
        return 0;
    }

    let mut steps = 0;
    for _ in 1..count.get() {
        for action in actions {
            steps += usize::from(insert_action(widget, action));
        }
    }

    steps
}

// Batch literal counts into a single TextArea edit to keep large repeats undoable.
fn inserted_text(actions: &[InsertAction]) -> Option<String> {
    let mut text = String::new();
    for action in actions {
        match action {
            InsertAction::Paste(content) => text.push_str(content),
            InsertAction::Key(key)
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                match key.code {
                    KeyCode::Char(ch) => text.push(ch),
                    KeyCode::Enter => text.push('\n'),
                    KeyCode::Backspace => {
                        text.pop()?;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }

    Some(text)
}
