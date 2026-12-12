use std::ops::Range;

use ratatui_textarea::{CursorMove, DataCursor, TextArea};
use unicode_segmentation::UnicodeSegmentation;

use super::{Count, Selection};

#[derive(Clone, Copy)]
pub(super) enum Motion {
    Left,
    Right,
    Logical(isize),
    Screen(isize),
    LineStart,
    FirstNonblank,
    LineEnd,
    FirstLine,
    LastLine,
    WordStart(bool),
    WordEnd(bool),
    WordBack(bool),
    Paragraph(Direction),
    MatchPair,
    Find(Find),
    Search(Direction),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Forward,
    Backward,
}

impl Direction {
    pub(super) fn reversed(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Find {
    pub(super) direction: Direction,
    pub(super) till: bool,
    pub(super) needle: char,
    pub(super) repeat: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Destination {
    pub(super) cursor: DataCursor,
    pub(super) inclusive: bool,
    pub(super) linewise: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Object {
    Word(bool),
    Pair(char, char),
    Quote(char),
    Paragraph,
}

impl Object {
    pub(super) fn from_key(key: char) -> Option<Self> {
        Some(match key {
            'w' => Self::Word(false),
            'W' => Self::Word(true),
            'b' | '(' | ')' => Self::Pair('(', ')'),
            'B' | '{' | '}' => Self::Pair('{', '}'),
            '[' | ']' => Self::Pair('[', ']'),
            '<' | '>' => Self::Pair('<', '>'),
            '"' | '\'' | '`' => Self::Quote(key),
            'p' => Self::Paragraph,
            _ => return None,
        })
    }
}

pub(super) fn jump(widget: &mut TextArea<'_>, DataCursor(row, col): DataCursor) -> bool {
    // TextArea's coordinate jump API accepts u16. Reject overflow rather than editing
    // a different source position after a truncating conversion.
    let Ok(row) = u16::try_from(row) else {
        return false;
    };
    let Ok(col) = u16::try_from(col) else {
        return false;
    };

    widget.move_cursor(CursorMove::Jump(row, col));
    widget.cursor() == (usize::from(row), usize::from(col))
}

pub(super) fn byte_at(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map_or(line.len(), |(byte, _)| byte)
}

pub(super) fn line_end(line: &str) -> usize {
    line.chars().count()
}

pub(super) fn first_nonblank(line: &str) -> usize {
    line.chars().position(|c| !c.is_whitespace()).unwrap_or(0)
}

pub(super) fn last_column(line: &str) -> usize {
    line.grapheme_indices(true)
        .next_back()
        .map_or(0, |(byte, _)| line[..byte].chars().count())
}

pub(super) fn advance(line: &str, col: usize, count: usize) -> usize {
    if count == 0 {
        return col;
    }

    let byte = byte_at(line, col);
    let next = line
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .filter(|&index| index > byte)
        .nth(count - 1)
        .unwrap_or(line.len());

    line[..next].chars().count()
}

pub(super) fn retreat(line: &str, col: usize, count: usize) -> usize {
    let byte = byte_at(line, col);
    let start = line
        .grapheme_indices(true)
        .rev()
        .skip_while(|&(index, _)| index >= byte)
        .nth(count - 1)
        .map_or(0, |(index, _)| index);

    line[..start].chars().count()
}

pub(super) fn normal_column(line: &str, col: usize) -> usize {
    let byte = byte_at(line, col);
    let start = line
        .grapheme_indices(true)
        .rev()
        .find(|&(index, _)| index <= byte)
        .map_or(0, |(index, _)| index);

    line[..start].chars().count()
}

pub(super) fn resolve(
    lines: &[String],
    from: DataCursor,
    motion: Motion,
    count: Count,
    goal_column: usize,
) -> Option<Destination> {
    let DataCursor(row, col) = from;
    let line = &lines[row];
    let steps = count.get();
    let last_row = lines.len() - 1;
    let target_row = row.saturating_add(steps - 1).min(last_row);
    let (cursor, inclusive, linewise) = match motion {
        Motion::Left => (DataCursor(row, retreat(line, col, steps)), false, false),
        Motion::Right => (DataCursor(row, advance(line, col, steps)), false, false),
        Motion::Logical(delta) => {
            let row = row
                .saturating_add_signed(delta * steps as isize)
                .min(last_row);
            let col = goal_column.min(last_column(&lines[row]));
            (DataCursor(row, col), false, true)
        }
        Motion::LineStart => (DataCursor(row, 0), false, false),
        Motion::FirstNonblank => (DataCursor(row, first_nonblank(line)), false, false),
        Motion::LineEnd => (
            DataCursor(target_row, last_column(&lines[target_row])),
            true,
            false,
        ),
        Motion::FirstLine | Motion::LastLine => {
            let row = match count.explicit() {
                Some(number) => (number - 1).min(last_row),
                None if matches!(motion, Motion::FirstLine) => 0,
                None => last_row,
            };
            (DataCursor(row, first_nonblank(&lines[row])), false, true)
        }
        Motion::WordStart(big) => (word_forward(lines, from, steps, big, false), false, false),
        Motion::WordEnd(big) => (word_forward(lines, from, steps, big, true), true, false),
        Motion::WordBack(big) => (word_back(lines, from, steps, big), false, false),
        Motion::Paragraph(direction) => {
            (paragraph_jump(lines, from, steps, direction), false, false)
        }
        Motion::MatchPair => (matching_pair(lines, from)?, true, false),
        Motion::Find(find) => (
            find_char(line, from, steps, find)?,
            find.direction == Direction::Forward,
            false,
        ),
        Motion::Search(_) | Motion::Screen(_) => return None,
    };

    Some(Destination {
        cursor,
        inclusive,
        linewise,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordKind {
    Space,
    Keyword,
    Punctuation,
}

fn word_kind(grapheme: &str, big: bool) -> WordKind {
    let ch = grapheme.chars().next().unwrap_or(' ');
    if ch.is_whitespace() {
        WordKind::Space
    } else if big || ch.is_alphanumeric() || ch == '_' {
        WordKind::Keyword
    } else {
        WordKind::Punctuation
    }
}

fn columns(line: &str) -> impl DoubleEndedIterator<Item = (usize, &str)> {
    line.graphemes(true)
        .scan(0, |col, grapheme| {
            let start = *col;
            *col += grapheme.chars().count();
            Some((start, grapheme))
        })
        .collect::<Vec<_>>()
        .into_iter()
}

fn word_forward(
    lines: &[String],
    from: DataCursor,
    mut steps: usize,
    big: bool,
    end: bool,
) -> DataCursor {
    for (row, line) in lines.iter().enumerate().skip(from.0) {
        let mut part = columns(line).peekable();
        let mut previous = WordKind::Space;
        while let Some((col, grapheme)) = part.next() {
            let cursor = DataCursor(row, col);
            let kind = word_kind(grapheme, big);
            let starts_word = cursor > from && kind != WordKind::Space && previous != kind;
            let ends_word = cursor > from
                && kind != WordKind::Space
                && part
                    .peek()
                    .is_none_or(|&(_, next)| word_kind(next, big) != kind);

            let reached_boundary = if end { ends_word } else { starts_word };
            if reached_boundary {
                steps -= 1;
                if steps == 0 {
                    return cursor;
                }
            }

            previous = kind;
        }

        if !end && row > from.0 && line.is_empty() {
            steps -= 1;
            if steps == 0 {
                return DataCursor(row, 0);
            }
        }
    }

    DataCursor(lines.len() - 1, line_end(lines.last().unwrap()))
}

pub(super) fn change_word_end(
    lines: &[String],
    from: DataCursor,
    count: usize,
    big: bool,
) -> DataCursor {
    let line = &lines[from.0];
    let start = DataCursor(from.0, retreat(line, from.1, 1));
    let end = if from.1 == 0 {
        let mut part = columns(line).peekable();
        let kind = part.peek().map(|&(_, grapheme)| word_kind(grapheme, big));
        let last = part
            .take_while(|&(_, grapheme)| Some(word_kind(grapheme, big)) == kind)
            .last();
        let first_end = last.map_or(from, |(col, _)| DataCursor(from.0, col));

        if count == 1 {
            first_end
        } else {
            word_forward(lines, first_end, count - 1, big, true)
        }
    } else {
        word_forward(lines, start, count, big, true)
    };

    DataCursor(end.0, advance(&lines[end.0], end.1, 1))
}

fn word_back(lines: &[String], from: DataCursor, mut steps: usize, big: bool) -> DataCursor {
    for (row, line) in lines.iter().enumerate().take(from.0 + 1).rev() {
        let mut part = columns(line).rev().peekable();
        while let Some((col, grapheme)) = part.next() {
            let cursor = DataCursor(row, col);
            let kind = word_kind(grapheme, big);
            let starts_word = cursor < from
                && kind != WordKind::Space
                && part
                    .peek()
                    .is_none_or(|&(_, next)| word_kind(next, big) != kind);

            if starts_word {
                steps -= 1;
                if steps == 0 {
                    return cursor;
                }
            }
        }

        if row < from.0 && line.is_empty() {
            steps -= 1;
            if steps == 0 {
                return DataCursor(row, 0);
            }
        }
    }

    DataCursor(0, 0)
}

fn paragraph_jump(
    lines: &[String],
    from: DataCursor,
    steps: usize,
    direction: Direction,
) -> DataCursor {
    let (start, end) = match direction {
        Direction::Forward => (from.0 + 1, lines.len()),
        Direction::Backward => (0, from.0),
    };
    let boundary = |row: usize| {
        lines[row].trim().is_empty()
            && match direction {
                Direction::Forward => row > 0 && !lines[row - 1].trim().is_empty(),
                Direction::Backward => row + 1 < lines.len() && !lines[row + 1].trim().is_empty(),
            }
    };

    match direction {
        Direction::Forward => {
            let row = (start..end).filter(|&row| boundary(row)).nth(steps - 1);
            row.map_or_else(
                || DataCursor(lines.len() - 1, line_end(lines.last().unwrap())),
                |row| DataCursor(row, 0),
            )
        }
        Direction::Backward => {
            let row = (start..end)
                .rev()
                .filter(|&row| boundary(row))
                .nth(steps - 1);
            DataCursor(row.unwrap_or(0), 0)
        }
    }
}

fn find_char(line: &str, from: DataCursor, steps: usize, find: Find) -> Option<DataCursor> {
    let hits = columns(line)
        .filter(|(_, grapheme)| grapheme.starts_with(find.needle))
        .map(|(col, _)| col);

    let skip_nearest = find.repeat && find.till;
    let col = match find.direction {
        Direction::Forward => {
            let after = if skip_nearest {
                advance(line, from.1, 1)
            } else {
                from.1
            };
            hits.filter(|&col| col > after).nth(steps - 1)?
        }
        Direction::Backward => {
            let before = if skip_nearest {
                retreat(line, from.1, 1)
            } else {
                from.1
            };
            hits.rev().filter(|&col| col < before).nth(steps - 1)?
        }
    };
    let col = match (find.direction, find.till) {
        (Direction::Forward, true) => retreat(line, col, 1),
        (Direction::Backward, true) => advance(line, col, 1),
        (_, false) => col,
    };

    Some(DataCursor(from.0, col))
}

fn pair_symbols(ch: char) -> Option<(char, char)> {
    Some(match ch {
        '(' | ')' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        '{' | '}' => ('{', '}'),
        '<' | '>' => ('<', '>'),
        _ => return None,
    })
}

fn matching_pair(lines: &[String], from: DataCursor) -> Option<DataCursor> {
    let (col, ch, (open, close)) = lines[from.0]
        .chars()
        .enumerate()
        .skip(from.1)
        .find_map(|(col, ch)| Some((col, ch, pair_symbols(ch)?)))?;
    let start = DataCursor(from.0, col);

    let mut depth: usize = 0;
    if ch == open {
        for (row, line) in lines.iter().enumerate().skip(start.0) {
            for (col, ch) in line.chars().enumerate() {
                if DataCursor(row, col) < start {
                    continue;
                }
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        return Some(DataCursor(row, col));
                    }
                }
            }
        }
    } else {
        for (row, line) in lines.iter().enumerate().take(start.0 + 1).rev() {
            let count = line_end(line);
            for (offset, ch) in line.chars().rev().enumerate() {
                let col = count - offset - 1;
                if DataCursor(row, col) > start {
                    continue;
                }
                if ch == close {
                    depth += 1;
                } else if ch == open {
                    depth -= 1;
                    if depth == 0 {
                        return Some(DataCursor(row, col));
                    }
                }
            }
        }
    }

    None
}

pub(super) fn object_selection(
    lines: &[String],
    from: DataCursor,
    object: Object,
    around: bool,
    count: usize,
) -> Option<Selection> {
    let line = &lines[from.0];
    let range = match object {
        Object::Word(big) => {
            let cols = word_object(line, from.1, around, count, big)?;
            DataCursor(from.0, cols.start)..DataCursor(from.0, cols.end)
        }
        Object::Quote(quote) => {
            let cols = quote_object(line, from.1, quote, around, count)?;
            DataCursor(from.0, cols.start)..DataCursor(from.0, cols.end)
        }
        Object::Pair(open, close) => pair_object(lines, from, open, close, count, around)?,
        Object::Paragraph => return paragraph_object(lines, from.0, count, around),
    };

    Some(Selection::Characters(range))
}

fn word_object(
    line: &str,
    col: usize,
    around: bool,
    count: usize,
    big: bool,
) -> Option<Range<usize>> {
    let parts: Vec<_> = columns(line).collect();
    let current = parts.iter().rposition(|&(start, _)| start <= col)?;
    let kind = |index: usize| word_kind(parts[index].1, big);
    let cursor_kind = kind(current);
    let mut start = current;
    while start > 0 && kind(start - 1) == cursor_kind {
        start -= 1;
    }

    let mut end = start;
    for _ in 0..count {
        if end == parts.len() {
            break;
        }

        let current_kind = kind(end);
        while end < parts.len() && kind(end) == current_kind {
            end += 1;
        }

        if around && current_kind == WordKind::Space && end < parts.len() {
            let following_kind = kind(end);
            while end < parts.len() && kind(end) == following_kind {
                end += 1;
            }
        }
    }

    if around && cursor_kind != WordKind::Space {
        let word_end = end;
        while end < parts.len() && kind(end) == WordKind::Space {
            end += 1;
        }
        if end == word_end {
            while start > 0 && kind(start - 1) == WordKind::Space {
                start -= 1;
            }
        }
    }

    let end = parts
        .get(end)
        .map_or_else(|| line_end(line), |&(col, _)| col);
    Some(parts[start].0..end)
}

fn quote_object(
    line: &str,
    col: usize,
    quote: char,
    around: bool,
    count: usize,
) -> Option<Range<usize>> {
    let mut escaped = false;
    let quotes: Vec<_> = line
        .chars()
        .enumerate()
        .filter_map(|(col, ch)| {
            let delimiter = ch == quote && !escaped;
            escaped = ch == '\\' && !escaped;
            delimiter.then_some(col)
        })
        .collect();
    let (pairs, _) = quotes.as_chunks::<2>();
    let pair = pairs.iter().position(|&[_, close]| col <= close)?;
    let open = pairs[pair][0];
    let close = pairs.get(pair + count - 1)?[1];

    Some(if around {
        open..close + 1
    } else {
        open + 1..close
    })
}

fn pair_object(
    lines: &[String],
    from: DataCursor,
    open: char,
    close: char,
    mut count: usize,
    around: bool,
) -> Option<Range<DataCursor>> {
    let mut stack = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        for (col, ch) in line.chars().enumerate() {
            let cursor = DataCursor(row, col);
            if ch == open {
                stack.push(cursor);
            } else if ch == close
                && let Some(start) = stack.pop()
                && start <= from
                && cursor >= from
            {
                count -= 1;
                if count == 0 {
                    let inner = DataCursor(start.0, start.1 + 1)..cursor;
                    let outer = start..DataCursor(row, col + 1);
                    return Some(if around { outer } else { inner });
                }
            }
        }
    }

    None
}

fn paragraph_object(lines: &[String], row: usize, count: usize, around: bool) -> Option<Selection> {
    let blank = |row: usize| lines[row].trim().is_empty();
    let mut start = row;
    while start > 0 && blank(start - 1) == blank(row) {
        start -= 1;
    }

    let mut end = row;
    for index in 0..count {
        while end < lines.len() && !blank(end) {
            end += 1;
        }
        if index + 1 < count || blank(row) || around {
            while end < lines.len() && blank(end) {
                end += 1;
            }
        }

        if end == lines.len() {
            break;
        }
    }

    (start < end).then_some(Selection::Lines(start..end))
}

pub(super) fn search(
    lines: &[String],
    from: DataCursor,
    query: &str,
    whole_word: bool,
    direction: Direction,
    steps: usize,
) -> Option<DataCursor> {
    let mut hits = Vec::new();
    let keyword = |ch: char| ch.is_alphanumeric() || ch == '_';
    for (row, line) in lines.iter().enumerate() {
        let mut previous_byte = 0;
        let mut column = 0;
        for (byte, matched) in line.match_indices(query) {
            if whole_word {
                let before = line[..byte].chars().next_back();
                let after = line[byte + matched.len()..].chars().next();
                if before.is_some_and(keyword) || after.is_some_and(keyword) {
                    continue;
                }
            }

            column += line[previous_byte..byte].chars().count();
            previous_byte = byte;
            hits.push(DataCursor(row, column));
        }
    }

    if hits.is_empty() {
        return None;
    }

    let index = match direction {
        Direction::Forward => hits.partition_point(|&hit| hit <= from) + steps - 1,
        Direction::Backward => {
            hits.partition_point(|&hit| hit < from) + hits.len() - (steps - 1) % hits.len() - 1
        }
    };

    Some(hits[index % hits.len()])
}
