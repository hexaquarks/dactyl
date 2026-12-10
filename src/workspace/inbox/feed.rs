use std::collections::BTreeMap;

use ratatui::text::{Line, Span};
use time::{Date, UtcOffset};

use crate::{
    theme,
    workspace::{
        discovery::view::{paper_metadata_line, paper_title_lines},
        text::truncate,
    },
};

use super::{EventId, InboxEvent, InboxState};

pub(super) const INITIAL_PAPERS_PER_DAY: usize = 5;
pub(super) const PAPERS_PER_EXPANSION: usize = 10;
pub(super) const PAPER_TEXT_INDENT: usize = 4;
const PAPER_TITLE_PREFIX: usize = PAPER_TEXT_INDENT - 1;
const MAX_TITLE_ROWS: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Key {
    Day(Date),
    Paper(EventId),
    More(Date),
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct Row {
    pub key: Key,
    pub date: Date,
    pub kind: Kind,
}

#[derive(Clone, Eq, PartialEq)]
pub(super) enum Kind {
    Day {
        open: bool,
        total: usize,
        unread: usize,
    },
    Paper,
    More {
        remaining: usize,
    },
}

pub(super) struct Day {
    pub date: Date,
    papers: Vec<EventId>,
    unread: usize,
}

pub(super) fn days(state: &InboxState, unread_only: bool, subject: Option<&str>) -> Vec<Day> {
    let mut events: Vec<_> = state
        .events()
        .iter()
        .filter(|(_, event)| !unread_only || !event.is_read())
        .filter(|(_, event)| {
            subject.is_none_or(|code| state.matching_subjects(event).contains(code))
        })
        .collect();

    // A check can ingest many papers at once. Within that batch, order by publication time.
    events.sort_by(|(left_id, left), (right_id, right)| {
        right
            .observed_at
            .cmp(&left.observed_at)
            .then_with(|| right.paper.published_at.cmp(&left.paper.published_at))
            .then_with(|| left_id.cmp(right_id))
    });

    let arrival_date = |event: &InboxEvent| event.observed_at.to_offset(UtcOffset::UTC).date();
    events
        .chunk_by(|(_, left), (_, right)| arrival_date(left) == arrival_date(right))
        .map(|events| Day {
            date: arrival_date(events[0].1),
            papers: events
                .iter()
                .map(|(id, _)| EventId::NewPaper((*id).clone()))
                .collect(),
            unread: events.iter().filter(|(_, event)| !event.is_read()).count(),
        })
        .collect()
}

pub(super) fn rows(days: &[Day], expanded: &BTreeMap<Date, usize>) -> Vec<Row> {
    let mut rows = Vec::new();
    for day in days {
        let visible = expanded
            .get(&day.date)
            .copied()
            .unwrap_or(0)
            .min(day.papers.len());
        rows.push(Row {
            key: Key::Day(day.date),
            date: day.date,
            kind: Kind::Day {
                open: visible > 0,
                total: day.papers.len(),
                unread: day.unread,
            },
        });

        rows.extend(day.papers[..visible].iter().map(|id| Row {
            key: Key::Paper(id.clone()),
            date: day.date,
            kind: Kind::Paper,
        }));

        if visible > 0 && visible < day.papers.len() {
            rows.push(Row {
                key: Key::More(day.date),
                date: day.date,
                kind: Kind::More {
                    remaining: day.papers.len() - visible,
                },
            });
        }
    }

    rows
}

impl Day {
    pub fn rank(&self, key: &Key) -> Option<usize> {
        let Key::Paper(id) = key else {
            return None;
        };

        self.papers.iter().position(|paper| paper == id)
    }
}

pub(super) fn date_label(date: Date, year: i32) -> String {
    let weekday = date.weekday().to_string();
    let month = date.month().to_string();
    let mut label = format!("{}, {} {}", &weekday[..3], &month[..3], date.day());
    if date.year() != year {
        label.push_str(&format!(", {}", date.year()));
    }

    label
}

pub(super) fn day_line(
    date: Date,
    open: bool,
    total: usize,
    unread: usize,
    year: i32,
    width: usize,
) -> Line<'static> {
    let arrow = if open { "▼" } else { "▶" };
    let heading = format!("{arrow} {}", date_label(date, year));
    let total_label = if total == 1 {
        "1 paper".to_owned()
    } else {
        format!("{total} papers")
    };
    let counts = match unread {
        0 => total_label,
        unread if unread == total => format!("{unread} unread"),
        unread => format!("{unread} unread / {total_label}"),
    };
    if Span::raw(&heading).width() + counts.len() + 2 > width {
        return Line::styled(
            truncate(&format!("{heading}  {counts}"), width),
            theme::title(true),
        );
    }

    Line::from(vec![
        Span::styled(heading, theme::title(true)),
        Span::styled(format!("  {counts}"), theme::muted().fg(theme::METADATA)),
    ])
}

pub(super) fn paper_lines(
    state: &InboxState,
    event: &InboxEvent,
    subject_filter: Option<&str>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let indent = PAPER_TITLE_PREFIX.min(width.saturating_sub(1));
    let columns = width - indent;
    let metadata_rows = usize::from(height >= 2);
    let title_rows = height.saturating_sub(metadata_rows).min(MAX_TITLE_ROWS);

    let mut lines: Vec<_> = paper_title_lines(&event.paper, columns, title_rows)
        .into_iter()
        .enumerate()
        .map(|(index, title)| {
            let unread = !event.is_read() && index == 0 && indent == PAPER_TITLE_PREFIX;
            let marker = if unread {
                " • ".to_owned()
            } else {
                " ".repeat(indent)
            };
            Line::from(vec![
                Span::styled(marker, theme::attention(unread)),
                Span::raw(title),
            ])
        })
        .collect();

    if metadata_rows > 0 {
        let subject = subject_filter.or_else(|| display_subject(state, event));
        let date = event
            .paper
            .published_at
            .map(|published| published.to_offset(UtcOffset::UTC).date().to_string())
            .unwrap_or_else(|| "Date unavailable".into());
        let mut metadata = paper_metadata_line(
            &event.paper,
            subject,
            Some(date),
            "Authors unavailable",
            columns,
        );

        metadata.spans.insert(0, Span::raw(" ".repeat(indent)));
        lines.push(metadata);
    }

    if lines.is_empty() {
        lines.push(Line::default());
    }

    lines
}

fn display_subject<'a>(state: &InboxState, event: &'a InboxEvent) -> Option<&'a str> {
    let matches = state.matching_subjects(event);
    event
        .paper
        .categories
        .iter()
        .map(String::as_str)
        .find(|code| matches.contains(code))
        .or_else(|| matches.first().copied())
        .or_else(|| event.paper.categories.first().map(String::as_str))
}

pub(super) fn draw_more_line(remaining: usize, selected: bool, focused: bool) -> Line<'static> {
    let key = if selected { "↵" } else { "+" };
    let count = remaining.min(PAPERS_PER_EXPANSION);
    let mut line = theme::shortcuts(&[(key, &format!("Show {count} more"))]);
    if selected
        && focused
        && let Some(action) = line.spans.last_mut()
    {
        action.style = theme::primary_action();
    }

    line
}
