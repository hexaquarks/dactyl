use std::collections::BTreeMap;

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use time::{Date, UtcOffset};

use crate::{
    taxonomy::Taxonomy,
    theme,
    workspace::text::{truncate, wrapped_excerpt},
};

use super::{EventId, InboxEvent, InboxState};

pub(super) const INITIAL_PAPERS_PER_GROUP: usize = 5;
pub(super) const PAPERS_PER_EXPANSION: usize = 10;
pub(super) const PAPER_TEXT_INDENT: usize = 4;
const TITLE_INDENT: usize = PAPER_TEXT_INDENT - TITLE_GUTTER;
const MAX_TITLE_ROWS: usize = 3;
const EXPAND_CONTROL_ROWS_WITH_GAP: usize = 2;
const MIN_ROWS_FOR_HEADINGS: usize = 4;
const MIN_ROWS_FOR_GROUP_GAP: usize = 10;
const MIN_ROWS_FOR_PAPER_GAPS: usize = 12;
const MIN_COLUMNS_FOR_SUBJECT_NAME: usize = 30;
const TITLE_GUTTER: usize = 1;

#[derive(Clone, Eq, PartialEq)]
pub(super) struct Entry {
    pub id: EventId,
    pub group: Group,
    pub remaining: usize,
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Group {
    date: Date,
    subject: Option<String>,
}

pub(super) fn entries(
    state: &InboxState,
    unread_only: bool,
    pinned: Option<&EventId>,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    for (base, event) in &state.events {
        let id = EventId::NewPaper(base.clone());
        if unread_only && event.is_read() && pinned != Some(&id) {
            continue;
        }

        let time = event.event_time().to_offset(UtcOffset::UTC);
        let entry = Entry {
            id,
            group: Group {
                date: time.date(),
                subject: subject(state, event).map(str::to_owned),
            },
            remaining: 0,
        };
        entries.push((entry, time));
    }

    entries.sort_by(|(left, left_time), (right, right_time)| {
        right
            .group
            .date
            .cmp(&left.group.date)
            .then_with(|| left.group.subject.cmp(&right.group.subject))
            .then_with(|| right_time.cmp(left_time))
            .then_with(|| left.id.cmp(&right.id))
    });

    entries.into_iter().map(|(entry, _)| entry).collect()
}

pub(super) fn visible_entries(
    entries: &[Entry],
    expanded: &mut BTreeMap<Group, usize>,
    selected: Option<&EventId>,
    anchor: Option<&EventId>,
) -> Vec<Entry> {
    let retained_positions: Vec<_> = [selected, anchor]
        .into_iter()
        .flatten()
        .filter_map(|id| entries.iter().position(|entry| entry.id == *id))
        .collect();

    let mut visible_entries = Vec::new();
    let mut offset = 0;
    for group in entries.chunk_by(|left, right| left.group == right.group) {
        let mut shown = expanded
            .get(&group[0].group)
            .copied()
            .unwrap_or(INITIAL_PAPERS_PER_GROUP);
        let group_end = offset + group.len();
        let retained_end = retained_positions
            .iter()
            .copied()
            .filter(|index| (offset..group_end).contains(index))
            .max();
        if let Some(index) = retained_end {
            let position = index - offset + 1;
            if position > shown {
                // New arrivals can push the selected paper or the scroll anchor past the limit.
                shown = position;
                expanded.insert(group[0].group.clone(), shown);
            }
        }

        let visible = shown.min(group.len());
        let (last, earlier) = group[..visible]
            .split_last()
            .expect("a feed group always has a visible paper");
        visible_entries.extend_from_slice(earlier);

        let mut final_entry = last.clone();
        final_entry.remaining = group.len() - visible;
        visible_entries.push(final_entry);
        offset = group_end;
    }

    visible_entries
}

fn subject<'a>(state: &InboxState, event: &'a InboxEvent) -> Option<&'a str> {
    let matches = state.matching_subjects(event);

    // Give cross-listed papers a single row. Prefer their first matching arXiv category.
    event
        .paper
        .categories
        .iter()
        .map(String::as_str)
        .find(|code| matches.contains(code))
        .or_else(|| matches.first().copied())
}

pub(super) struct Row {
    pub headings: Vec<Line<'static>>,
    pub paper: Vec<Line<'static>>,
    more_rows: usize,
}

impl Row {
    pub fn height(&self) -> usize {
        self.headings.len() + self.paper.len() + self.more_rows
    }

    pub fn more_line(&self) -> Option<usize> {
        (self.more_rows > 0).then(|| self.height() - 1)
    }
}

pub(super) fn row(
    entry: &Entry,
    groups: GroupHeadings,
    event: &InboxEvent,
    width: usize,
    height: usize,
    year: i32,
) -> Row {
    let headings = groups.lines(entry, width, year);
    let paper_width = if width > TITLE_GUTTER {
        width - TITLE_GUTTER
    } else {
        width
    };
    let body_rows = height - headings.len();
    // Leave room for the paper in short panes, where the action may have no gap.
    let more_rows = if entry.remaining > 0 {
        body_rows
            .saturating_sub(1)
            .min(EXPAND_CONTROL_ROWS_WITH_GAP)
    } else {
        0
    };
    let paper = paper_lines(event, paper_width, body_rows - more_rows);

    Row {
        headings,
        paper,
        more_rows,
    }
}

#[derive(Default)]
pub(super) struct GroupHeadings {
    leading_gap: bool,
    date: bool,
    subject: bool,
    spaced: bool,
}

impl GroupHeadings {
    pub fn at(entries: &[Entry], index: usize, height: u16) -> Self {
        if usize::from(height) < MIN_ROWS_FOR_HEADINGS {
            return Self::default();
        }

        let entry = &entries[index];
        let previous = index.checked_sub(1).map(|index| &entries[index]);
        let date = previous.is_none_or(|previous| entry.group.date != previous.group.date);
        let subject =
            date || previous.is_none_or(|previous| entry.group.subject != previous.group.subject);
        let spaced = usize::from(height) >= MIN_ROWS_FOR_PAPER_GAPS;
        let separate_group = subject && usize::from(height) >= MIN_ROWS_FOR_GROUP_GAP;
        let leading_gap = previous.is_some() && (spaced || separate_group);

        Self {
            leading_gap,
            date,
            subject,
            spaced,
        }
    }

    pub fn len(&self) -> usize {
        let heading_count = usize::from(self.date) + usize::from(self.subject);
        let heading_gaps = if self.spaced { heading_count } else { 0 };

        usize::from(self.leading_gap) + heading_count + heading_gaps
    }

    fn lines(&self, entry: &Entry, width: usize, year: i32) -> Vec<Line<'static>> {
        let mut headings = Vec::new();
        if self.leading_gap {
            headings.push(Line::default());
        }
        if self.date {
            headings.push(date_heading(entry.group.date, width, year));
            if self.spaced {
                headings.push(Line::default());
            }
        }
        if self.subject {
            headings.push(subject_heading(entry.group.subject.as_deref(), width));
            if self.spaced {
                headings.push(Line::default());
            }
        }

        headings
    }
}

fn date_heading(date: Date, width: usize, year: i32) -> Line<'static> {
    let weekday = date.weekday().to_string();
    let month = date.month().to_string();
    let mut label = format!("{}, {} {}", &weekday[..3], &month[..3], date.day());
    if date.year() != year {
        label.push_str(&format!(", {}", date.year()));
    }

    let label = Span::styled(truncate(&label, width), theme::text().bold());
    ruled(vec![label], width)
}

fn subject_heading(code: Option<&str>, width: usize) -> Line<'static> {
    let heading = theme::muted().fg(theme::ACCENT).bold();
    let Some(code) = code else {
        return ruled(vec![Span::styled("  Other papers", heading)], width);
    };

    let prefix = "  ◇ ";
    let remaining = width.saturating_sub(Span::raw(prefix).width());
    let badge_style = theme::text().fg(theme::ACCENT).bg(theme::SELECTION);
    let badge = if remaining > 2 {
        format!(" {} ", truncate(code, remaining - 2))
    } else {
        truncate(code, remaining)
    };

    let name = Taxonomy::bundled().subject_label(code);
    let mut spans = vec![Span::styled(prefix, heading)];
    if name != code && width >= MIN_COLUMNS_FOR_SUBJECT_NAME {
        let name_width = remaining.saturating_sub(Span::raw(&badge).width() + 2);
        if name_width > 0 {
            spans.push(Span::styled(truncate(&name, name_width), heading));
            spans.push(Span::raw("  "));
        }
    }
    spans.push(Span::styled(badge, badge_style));

    ruled(spans, width)
}

fn ruled(mut spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let label_width: usize = spans.iter().map(Span::width).sum();
    let rule_width = width.saturating_sub(label_width + 2);
    if rule_width > 0 {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            "─".repeat(rule_width),
            theme::muted().fg(theme::DIVIDER),
        ));
    }

    Line::from(spans)
}

fn paper_lines(event: &InboxEvent, width: usize, height: usize) -> Vec<Line<'static>> {
    let indent = TITLE_INDENT.min(width.saturating_sub(1));
    let columns = width - indent;
    let text = Style::default().fg(theme::TEXT);
    let title_style = if event.is_read() { text } else { text.bold() };
    let title_rows = height.min(MAX_TITLE_ROWS);
    let mut lines: Vec<_> = wrapped_excerpt(&event.paper.title, columns, title_rows)
        .into_iter()
        .enumerate()
        .map(|(index, title)| {
            let prefix = if index == 0 && !event.is_read() && indent == TITLE_INDENT {
                " • ".to_owned()
            } else {
                " ".repeat(indent)
            };
            Line::from(vec![
                Span::styled(prefix, theme::muted().fg(theme::ACCENT)),
                Span::styled(title, title_style),
            ])
        })
        .collect();
    if lines.is_empty() {
        lines.push(Line::default());
    }

    lines
}
