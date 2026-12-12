use std::ops::Range;

use ratatui_textarea::{DataCursor, TextArea};

use super::motion::{advance, byte_at, first_nonblank, jump, line_end, normal_column, retreat};
use super::{Count, MAX_REPEAT_BYTES, Selection};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operator {
    Delete,
    Change,
    Yank,
    Lowercase,
    Uppercase,
    ToggleCase,
    Indent,
    Outdent,
}

impl Operator {
    pub(super) fn from_key(key: char) -> Option<Self> {
        Some(match key {
            'd' => Self::Delete,
            'c' => Self::Change,
            'y' => Self::Yank,
            '>' => Self::Indent,
            '<' => Self::Outdent,
            _ => return None,
        })
    }
}

#[derive(Clone)]
pub(super) enum Register {
    Characters(String),
    Lines(String),
    Block(Vec<String>),
}

impl Selection {
    pub(super) fn text(&self, lines: &[String]) -> Register {
        match self {
            Selection::Characters(range) => Register::Characters(text_in(lines, range)),
            Selection::Lines(rows) => Register::Lines(lines[rows.clone()].join("\n")),
            Selection::Block { rows, columns } => {
                let pieces = lines[rows.clone()]
                    .iter()
                    .map(|line| {
                        let range = block_columns(line, columns);
                        line[byte_at(line, range.start)..byte_at(line, range.end)].to_owned()
                    })
                    .collect();

                Register::Block(pieces)
            }
        }
    }

    pub(super) fn start(&self) -> DataCursor {
        match self {
            Selection::Characters(range) => range.start,
            Selection::Lines(rows) => DataCursor(rows.start, 0),
            Selection::Block { rows, columns } => DataCursor(rows.start, columns.start),
        }
    }

    fn rows(&self) -> Range<usize> {
        match self {
            Selection::Characters(range) => {
                let last = if range.end.1 == 0 && range.end.0 > range.start.0 {
                    range.end.0
                } else {
                    range.end.0 + 1
                };
                range.start.0..last
            }
            Selection::Lines(rows) | Selection::Block { rows, .. } => rows.clone(),
        }
    }
}

impl Register {
    pub(super) fn as_text(&self) -> String {
        match self {
            Register::Characters(text) => text.clone(),
            Register::Lines(text) => format!("{text}\n"),
            Register::Block(pieces) => pieces.join("\n"),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum InsertAt {
    Here,
    After,
    FirstNonblank,
    End,
    Below,
    Above,
}

impl InsertAt {
    pub(super) fn prepare(self, widget: &mut TextArea<'_>) -> usize {
        let DataCursor(row, col) = widget.cursor();
        let line = &widget.lines()[row];
        let end = line_end(line);

        match self {
            Self::Here => 0,
            Self::After => {
                jump(widget, DataCursor(row, advance(line, col, 1)));
                0
            }
            Self::FirstNonblank => {
                jump(widget, DataCursor(row, first_nonblank(line)));
                0
            }
            Self::End => {
                jump(widget, DataCursor(row, end));
                0
            }
            Self::Below | Self::Above => {
                let indent: String = line.chars().take_while(|ch| ch.is_whitespace()).collect();
                let below = matches!(self, Self::Below);
                let target = DataCursor(row, if below { end } else { 0 });
                if !jump(widget, target) {
                    return 0;
                }

                let text = if below {
                    format!("\n{indent}")
                } else {
                    format!("{indent}\n")
                };
                let steps = usize::from(widget.insert_str(text));
                if !below {
                    jump(widget, DataCursor(row, indent.chars().count()));
                }

                steps
            }
        }
    }
}

pub(super) fn text_in(lines: &[String], range: &Range<DataCursor>) -> String {
    let DataCursor(start_row, start_col) = range.start;
    let DataCursor(end_row, end_col) = range.end;
    let first = &lines[start_row];
    let last = &lines[end_row];
    let start_byte = byte_at(first, start_col);
    let end_byte = byte_at(last, end_col);
    if start_row == end_row {
        return first[start_byte..end_byte].to_owned();
    }

    let mut text = first[start_byte..].to_owned();
    for line in &lines[start_row + 1..end_row] {
        text.push('\n');
        text.push_str(line);
    }
    text.push('\n');
    text.push_str(&last[..end_byte]);

    text
}

pub(super) fn replace(widget: &mut TextArea<'_>, range: Range<DataCursor>, text: &str) -> usize {
    let removed = text_in(widget.lines(), &range);
    if removed == text || !jump(widget, range.start) {
        return 0;
    }

    let deleted = widget.delete_str(removed.chars().count());
    let inserted = widget.insert_str(text);

    usize::from(deleted) + usize::from(inserted)
}

pub(super) fn block_columns(line: &str, requested: &Range<usize>) -> Range<usize> {
    let end = line_end(line);
    let boundary = |column| {
        if column >= end {
            end
        } else {
            normal_column(line, column)
        }
    };

    boundary(requested.start)..boundary(requested.end)
}

fn entire_rows(lines: &[String], rows: Range<usize>) -> Range<DataCursor> {
    DataCursor(rows.start, 0)..DataCursor(rows.end - 1, line_end(&lines[rows.end - 1]))
}

pub(super) fn operate(
    widget: &mut TextArea<'_>,
    selection: &Selection,
    operator: Operator,
) -> usize {
    match operator {
        Operator::Yank => return 0,
        Operator::Indent | Operator::Outdent => return indent(widget, selection.rows(), operator),
        _ => {}
    }

    match selection {
        Selection::Lines(rows) if matches!(operator, Operator::Delete | Operator::Change) => {
            line_operator(widget, rows.clone(), operator)
        }
        Selection::Lines(rows) => {
            let range = entire_rows(widget.lines(), rows.clone());
            let transformed = transform(&text_in(widget.lines(), &range), operator);
            let start = range.start;
            let steps = replace(widget, range, &transformed);
            jump(widget, start);

            steps
        }
        Selection::Characters(range) => {
            let transformed = transform(&text_in(widget.lines(), range), operator);
            let steps = replace(widget, range.clone(), &transformed);
            jump(widget, range.start);
            steps
        }
        Selection::Block { rows, columns } => {
            let range = entire_rows(widget.lines(), rows.clone());
            let mut changed_lines = Vec::new();

            for line in &widget.lines()[rows.clone()] {
                let cols = block_columns(line, columns);
                let start = byte_at(line, cols.start);
                let end = byte_at(line, cols.end);
                let transformed = transform(&line[start..end], operator);
                changed_lines.push(format!("{}{transformed}{}", &line[..start], &line[end..]));
            }

            let steps = replace(widget, range, &changed_lines.join("\n"));
            let col = columns.start.min(line_end(&widget.lines()[rows.start]));
            jump(widget, DataCursor(rows.start, col));

            steps
        }
    }
}

fn line_operator(widget: &mut TextArea<'_>, rows: Range<usize>, operator: Operator) -> usize {
    let lines = widget.lines();
    let has_next = rows.end < lines.len();
    let start = DataCursor(rows.start, 0);

    if operator == Operator::Change {
        let indent: String = lines[rows.start]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .collect();
        let range = entire_rows(lines, rows);
        let steps = replace(widget, range, &indent);
        jump(widget, DataCursor(start.0, indent.chars().count()));
        return steps;
    }

    let range = if has_next {
        start..DataCursor(rows.end, 0)
    } else if rows.start > 0 {
        let previous = rows.start - 1;
        DataCursor(previous, line_end(&lines[previous]))..entire_rows(lines, rows).end
    } else {
        entire_rows(lines, rows)
    };
    let steps = replace(widget, range, "");
    let row = start.0.min(widget.lines().len() - 1);
    jump(
        widget,
        DataCursor(row, first_nonblank(&widget.lines()[row])),
    );

    steps
}

// Normal ~ advances past the replacement, unlike g~ and Visual ~.
// A case conversion can change the character count, as in ß becoming SS.
pub(super) fn toggle_case(widget: &mut TextArea<'_>, count: Count) -> usize {
    let from = widget.cursor();
    let line = &widget.lines()[from.0];
    let end = DataCursor(from.0, advance(line, from.1, count.get()));
    let text = text_in(widget.lines(), &(from..end));
    let replacement = transform(&text, Operator::ToggleCase);

    if replacement == text {
        jump(widget, DataCursor(from.0, normal_column(line, end.1)));
        return 0;
    }

    replace(widget, from..end, &replacement)
}

fn transform(text: &str, operator: Operator) -> String {
    match operator {
        Operator::Lowercase => text.to_lowercase(),
        Operator::Uppercase => text.to_uppercase(),
        Operator::ToggleCase => {
            let mut transformed = String::new();
            for ch in text.chars() {
                if ch.is_uppercase() {
                    transformed.extend(ch.to_lowercase());
                } else {
                    transformed.extend(ch.to_uppercase());
                }
            }
            transformed
        }
        _ => String::new(),
    }
}

fn indent(widget: &mut TextArea<'_>, rows: Range<usize>, operator: Operator) -> usize {
    let indent = widget.indent();
    let range = entire_rows(widget.lines(), rows.clone());
    let mut replacement = Vec::new();

    for line in &widget.lines()[rows.clone()] {
        if operator == Operator::Indent && !line.is_empty() {
            replacement.push(format!("{indent}{line}"));
        } else if operator == Operator::Outdent {
            let spaces = line
                .bytes()
                .take(indent.len())
                .take_while(|&ch| ch == b' ')
                .count();
            let trimmed = line.strip_prefix('\t').unwrap_or(&line[spaces..]);
            replacement.push(trimmed.to_owned());
        } else {
            replacement.push(line.clone());
        }
    }

    let steps = replace(widget, range, &replacement.join("\n"));
    jump(
        widget,
        DataCursor(rows.start, first_nonblank(&widget.lines()[rows.start])),
    );

    steps
}

pub(super) fn repeated(text: &str, count: usize) -> Option<String> {
    if count == 1 {
        return Some(text.to_owned());
    }
    let bytes = text.len().checked_mul(count)?;
    (bytes <= MAX_REPEAT_BYTES).then(|| text.repeat(count))
}

pub(super) fn paste(
    widget: &mut TextArea<'_>,
    register: &Register,
    after: bool,
    count: Count,
) -> usize {
    let DataCursor(row, col) = widget.cursor();
    let line = &widget.lines()[row];

    match register {
        Register::Characters(text) => {
            let Some(text) = repeated(text, count.get()) else {
                return 0;
            };
            let start = if after { advance(line, col, 1) } else { col };
            let cursor = DataCursor(row, start);
            let steps = replace(widget, cursor..cursor, &text);
            if steps > 0 {
                let DataCursor(row, end) = widget.cursor();
                jump(
                    widget,
                    DataCursor(row, retreat(&widget.lines()[row], end, 1)),
                );
            }

            steps
        }
        Register::Lines(text) => {
            let Some(lines) = repeated(&format!("{text}\n"), count.get()) else {
                return 0;
            };
            let (cursor, replacement) = if after {
                let text = lines.strip_suffix('\n').unwrap_or(&lines);
                (DataCursor(row, line_end(line)), format!("\n{text}"))
            } else {
                (DataCursor(row, 0), lines)
            };

            let steps = replace(widget, cursor..cursor, &replacement);
            let row = row + usize::from(after);
            if steps > 0 {
                jump(
                    widget,
                    DataCursor(row, first_nonblank(&widget.lines()[row])),
                );
            }

            steps
        }
        Register::Block(pieces) => {
            let col = if after { advance(line, col, 1) } else { col };
            paste_block(widget, pieces, DataCursor(row, col), count.get())
        }
    }
}

pub(super) fn paste_block(
    widget: &mut TextArea<'_>,
    pieces: &[String],
    start: DataCursor,
    count: usize,
) -> usize {
    let lines = widget.lines();
    let last = (start.0 + pieces.len()).min(lines.len());
    let range = entire_rows(lines, start.0..last);
    let mut replacement = Vec::new();

    let Some(bytes) = pieces
        .iter()
        .try_fold(0usize, |sum, piece| sum.checked_add(piece.len()))
    else {
        return 0;
    };
    let padding = pieces.iter().enumerate().fold(0usize, |sum, (offset, _)| {
        let width = lines.get(start.0 + offset).map_or(0, |line| line_end(line));
        sum.saturating_add(start.1.saturating_sub(width))
    });
    if bytes.saturating_mul(count).saturating_add(padding) > MAX_REPEAT_BYTES {
        return 0;
    }

    for (offset, piece) in pieces.iter().enumerate() {
        let line = lines.get(start.0 + offset).map_or("", String::as_str);
        let pad = start.1.saturating_sub(line_end(line));
        let col = block_columns(line, &(start.1..start.1)).start;
        let byte = byte_at(line, col);
        let spaces = " ".repeat(pad);
        let piece = piece.repeat(count);
        replacement.push(format!("{}{spaces}{piece}{}", &line[..byte], &line[byte..]));
    }

    let steps = replace(widget, range, &replacement.join("\n"));
    jump(widget, start);

    steps
}

pub(super) fn join(widget: &mut TextArea<'_>, count: Count, space: bool) -> usize {
    let DataCursor(row, _) = widget.cursor();
    let lines = widget.lines();
    let end = (row + count.get().max(2)).min(lines.len());
    if end <= row + 1 {
        return 0;
    }

    let range = entire_rows(lines, row..end);
    let mut text = lines[row].clone();
    let mut join_col = line_end(&text);

    for (index, next) in lines[row + 1..end].iter().enumerate() {
        if space {
            let trimmed = text.trim_end().len();
            text.truncate(trimmed);
            if index == 0 {
                join_col = line_end(&text);
            }
            let next = next.trim_start();
            if !text.is_empty() && !next.is_empty() && !next.starts_with(')') {
                text.push(' ');
            }
            text.push_str(next);
        } else {
            text.push_str(next);
        }
    }

    let steps = replace(widget, range, &text);
    jump(widget, DataCursor(row, join_col));

    steps
}
