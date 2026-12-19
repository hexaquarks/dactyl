use std::{collections::BTreeMap, sync::LazyLock};

use ratatui::{
    style::Stylize,
    text::{Line, Span},
};
use time::{Date, UtcOffset};

use crate::{
    taxonomy::BrowseTree,
    theme,
    workspace::{discovery::view::paper_title_lines, library::row::metadata_line, text::truncate},
};

use super::{EventId, InboxEvent, InboxState};

pub(super) const INITIAL_PAPERS_PER_DAY: usize = crate::openalex::inbox::PER_DAY;
pub(super) const PAPERS_PER_EXPANSION: usize = 10;
pub(super) const PAPER_TEXT_INDENT: usize = 4;
const PAPER_TITLE_PREFIX: usize = PAPER_TEXT_INDENT - 1;
const MAX_TITLE_ROWS: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Key {
    Day(Date),
    Paper(EventId),
    More(Date),
    Fetch(Option<Date>),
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
        external: bool,
    },
    Paper,
    Fetch(&'static str),
    More {
        remaining: usize,
        external: bool,
    },
}

pub(super) struct Day {
    pub date: Date,
    papers: Vec<EventId>,
    external: bool,
    unread: usize,
}

pub(super) fn days(state: &InboxState, unread_only: bool, subject: Option<&str>) -> Vec<Day> {
    let today = time::OffsetDateTime::now_utc().date();
    let mut events: Vec<_> = state
        .events()
        .iter()
        .filter(|(_, event)| state.visible_at(event, today))
        .filter(|(_, event)| !unread_only || !event.is_read())
        .filter(|(_, event)| {
            subject.is_none_or(|code| state.matching_subjects(event).contains(code))
        })
        .collect();

    // A check can ingest many papers at once. Within that batch, order by publication time.
    events.sort_by(|(left_id, left), (right_id, right)| {
        right
            .feed_date()
            .cmp(&left.feed_date())
            .then_with(|| right.observed_at.cmp(&left.observed_at))
            .then_with(|| right.paper.published_at.cmp(&left.paper.published_at))
            .then_with(|| left_id.cmp(right_id))
    });

    events
        .chunk_by(|(_, left), (_, right)| left.feed_date() == right.feed_date())
        .map(|events| Day {
            date: events[0].1.feed_date(),
            external: events.iter().any(|(_, event)| event.openalex()),
            papers: events
                .iter()
                .map(|(id, _)| EventId::NewPaper((*id).clone()))
                .collect(),
            unread: events.iter().filter(|(_, event)| !event.is_read()).count(),
        })
        .collect()
}

pub(super) fn rows(
    days: &[Day],
    expanded: &BTreeMap<Date, usize>,
    can_fetch: impl Fn(Date) -> bool,
) -> Vec<Row> {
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
                external: day.external,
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
                    external: day.external,
                },
            });
        } else if visible > 0 && can_fetch(day.date) {
            rows.push(Row {
                key: Key::Fetch(Some(day.date)),
                date: day.date,
                kind: Kind::Fetch(&FETCH_LABEL),
            });
        }
    }

    rows
}

impl Day {
    pub fn first_new_paper(&self, previous: &InboxState) -> Option<EventId> {
        self.papers
            .iter()
            .find(|id| previous.event(id).is_none())
            .cloned()
    }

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
    external: bool,
    year: i32,
    width: usize,
) -> Line<'static> {
    let arrow = if open { "▼" } else { "▶" };
    let heading = format!("{arrow} {}", date_label(date, year));
    let heading = Span::styled(truncate(&heading, width), theme::title(true));
    let mut line = Line::from(heading);

    let total_style = if external {
        theme::text().fg(theme::TEAL)
    } else {
        theme::muted().fg(theme::METADATA)
    };
    let mut remaining = width - line.width();

    if unread > 0 {
        let count = truncate(&format!("  {unread} unread"), remaining);
        line.push_span(Span::styled(count, theme::attention(true)));
        remaining = width - line.width();
    }

    if external || unread < total {
        let total_label = if total == 1 {
            "1 paper".to_owned()
        } else {
            format!("{total} papers")
        };

        let separator = if unread == 0 { "  " } else { " / " };
        let count = truncate(&format!("{separator}{total_label}"), remaining);
        line.push_span(Span::styled(count, total_style));
    }

    line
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
        let subject = subject_filter
            .or_else(|| display_subject(state, event))
            .and_then(|key| BrowseTree::bundled().paper_tag(key));
        let date = event
            .paper
            .published_at
            .map(|published| published.to_offset(UtcOffset::UTC).date().to_string())
            .unwrap_or_else(|| "Date unavailable".into());
        let mut metadata = metadata_line(
            &event.paper,
            subject,
            Some(date),
            "Authors unavailable",
            columns,
            None,
        );

        metadata.spans.insert(0, Span::raw(" ".repeat(indent)));
        lines.push(metadata.not_bold());
    }

    if lines.is_empty() {
        lines.push(Line::default());
    }

    lines
}

fn display_subject<'a>(state: &InboxState, event: &'a InboxEvent) -> Option<&'a str> {
    if matches!(event.paper.id, crate::paper::PaperId::OpenAlex { .. }) {
        return event
            .subjects
            .iter()
            .find(|key| state.follows.contains_key(*key))
            .map(String::as_str);
    }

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

pub(super) static FETCH_LABEL: LazyLock<String> =
    LazyLock::new(|| format!("Load up to {} more", crate::openalex::LOAD_LIMIT));

pub(super) static RANGE_LABEL: LazyLock<String> =
    LazyLock::new(|| format!("{} across dates", FETCH_LABEL.as_str()));

pub(super) static SUBJECT_LABEL: LazyLock<String> = LazyLock::new(|| {
    let limit = INITIAL_PAPERS_PER_DAY * crate::openalex::RECENT_DAYS;
    format!("Load up to {limit} across dates")
});

pub(super) fn more_label(remaining: usize, external: bool) -> String {
    let count = remaining.min(PAPERS_PER_EXPANSION);
    let action = if external { "Load" } else { "Show" };
    format!("{action} {count} more")
}

pub(super) fn draw_more_line(
    kind: &Kind,
    selected: bool,
    focused: bool,
    show_plus: bool,
) -> Line<'static> {
    let label = match *kind {
        Kind::More {
            remaining,
            external,
        } => more_label(remaining, external),
        Kind::Fetch(label) => label.to_owned(),
        _ => unreachable!("paging actions only"),
    };

    if selected && focused {
        theme::keycap_action("↵", &label, theme::primary_action())
    } else if selected || show_plus {
        let key = if selected { "↵" } else { "+" };
        theme::shortcuts(&[(key, &label)])
    } else {
        // Reserve the keycap space without advertising an inactive shortcut.
        Line::styled(format!("    {label}"), theme::MUTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_positive_unread_counts_use_attention() {
        let date = time::OffsetDateTime::UNIX_EPOCH.date();
        let native = day_line(date, true, 3, 1, false, date.year(), 60);
        assert_eq!(native.spans[1].content, "  1 unread");
        assert_eq!(native.spans[2].content, " / 3 papers");
        assert_eq!(native.spans[2].style.fg, Some(theme::METADATA));

        let mixed = day_line(date, true, 363, 361, true, date.year(), 60);
        assert_eq!(mixed.spans[1].content, "  361 unread");
        assert_eq!(mixed.spans[1].style.fg, Some(theme::ATTENTION));
        assert_eq!(mixed.spans[2].content, " / 363 papers");
        assert_eq!(mixed.spans[2].style.fg, Some(theme::TEAL));

        let read = day_line(date, false, 3, 0, true, date.year(), 60);
        assert_eq!(read.spans[1].content, "  3 papers");
        assert_eq!(read.spans[1].style.fg, Some(theme::TEAL));
    }
}
