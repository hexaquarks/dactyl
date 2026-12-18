use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{library::UNCATEGORIZED, taxonomy::Taxonomy, theme};

use super::{Dashboard, Field, Filters, TITLE, browser::CardPresentation, filter::ALL};
use crate::workspace::{
    keybindings::{CLEAR_SAVED_FILTERS_HINT, CLEAR_SAVED_FILTERS_KEY},
    sidebar::Destination,
    text::{truncate, wrapped_excerpt},
    view::{below_header, draw_empty_state},
};

const HEADER_MIN_HEIGHT_WITH_GAP: u16 = 8;
const CONTROL_GAP: usize = 2;
const COMPACT_CONTROL_GAP: usize = 1;
const MIN_FIELD_WIDTH: u16 = 12;
// Wrapped controls and search scope can use seven rows before the list and warning.
const MIN_ROWS_WITH_LOAD_WARNING: u16 = 9;
const NO_MATCHING_PAPERS: &str = "No matching saved papers";

impl Dashboard {
    pub(in crate::workspace) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        presentation: CardPresentation<'_>,
        warning_in_footer: bool,
    ) {
        let focused = presentation.focused;
        self.controls.borrow_mut().clear();
        let content = self.draw_heading(frame, area, focused);

        if let Some(Field::Subject(picker)) = &self.field {
            self.browser.clear_hits();
            picker.draw(frame, padded(content), self.browser.subjects(), focused);
            return;
        }

        let warning = self.load_warning();
        let mut body = self.draw_filters(frame, content, focused && presentation.workspace_visible);
        let has_results = self.browser.counts().0 > 0;

        if !has_results {
            self.browser.clear_hits();

            if self.can_filter()
                && let Some(warning) = warning.as_deref()
            {
                draw_empty_state(frame, padded(row(body)), NO_MATCHING_PAPERS);
                if !warning_in_footer {
                    let notice = row(below_header(body, 1));
                    draw_empty_state(frame, padded(notice), warning);
                }
            } else {
                self.draw_empty(frame, body, warning.as_deref());
            }
            return;
        }

        if body.height > 1
            && !warning_in_footer
            && let Some(warning) = &warning
        {
            body.height -= 1;
            let notice = Rect::new(body.x, body.bottom(), body.width, 1);
            draw_empty_state(frame, notice, warning);
        }

        self.browser.draw(frame, body, self, presentation);
    }

    fn draw_heading(&self, frame: &mut Frame, area: Rect, focused: bool) -> Rect {
        if area.height <= 1 {
            return area;
        }

        let header = paper_list_heading(area);
        let title = if matches!(self.field, Some(Field::Subject(_))) {
            "Filter saved papers"
        } else if matches!(self.field, Some(Field::Search(_))) {
            "Search saved papers"
        } else {
            TITLE
        };
        let mut title = Line::styled(title, theme::page_title(focused));
        let mut title_row = row(header);
        let fitted_subject;
        let mut keys = self.heading_controls(area.width);

        if let Some(index) = keys
            .iter()
            .position(|&(key, _, _)| key == KeyCode::Char('f'))
        {
            // The empty picker already reserves its key, padding and caret.
            let reserved = controls_width(&keys, COMPACT_CONTROL_GAP);
            let available = usize::from(area.width).saturating_sub(reserved);

            let filters = self.browser.filters();
            let subject = match filters.subject_count() {
                0 => ALL.into(),
                1 => filters.subjects().next().map_or_else(
                    || ALL.into(),
                    |code| {
                        let name = Taxonomy::bundled().subject_label(code);
                        let name_fits = Span::raw(name.as_ref()).width() <= available;
                        let use_code = !code.starts_with("topic:") && code.len() <= available;

                        if !name_fits && use_code {
                            code.into()
                        } else {
                            name
                        }
                    },
                ),
                count => format!("{count} subjects").into(),
            };

            fitted_subject = truncate(&subject, available);
            keys[index].2 = &fitted_subject;
        }

        // On narrow screens keep Apply and Cancel together below the title.
        if matches!(self.field, Some(Field::Subject(_)))
            && controls_width(&keys, COMPACT_CONTROL_GAP) > usize::from(area.width)
            && self.heading_can_wrap(area)
        {
            let toggle = keys.remove(0);
            let width = control_line(toggle).width() as u16;
            let x = header.right().saturating_sub(width).max(header.x);
            let bounds = Rect::new(x, header.y, header.right() - x, 1);
            self.draw_controls(frame, bounds, &[toggle]);
            title_row.width = title_row
                .width
                .saturating_sub(width + COMPACT_CONTROL_GAP as u16);
            if title.width() > usize::from(title_row.width) {
                title = Line::styled("Subjects", theme::page_title(focused));
            }
        }

        let controls_width = controls_width(&keys, CONTROL_GAP);
        let mut header_rows = 1;
        let can_share_row =
            title.width() + CONTROL_GAP + controls_width <= usize::from(title_row.width);

        if can_share_row {
            let width = controls_width as u16;
            let bounds = Rect::new(header.right() - width, header.y, width, 1);
            self.draw_controls(frame, bounds, &keys);
            title_row.width = title_row.width.saturating_sub(width);
        } else if !keys.is_empty() {
            let controls_area = if controls_width > usize::from(header.width) {
                area
            } else {
                header
            };
            let can_wrap = self.heading_can_wrap(area);
            let search_needs_room =
                can_wrap && area.height <= 4 && matches!(self.field, Some(Field::Search(_)));
            let compact_heading = !matches!(self.field, Some(Field::Search(_))) && !can_wrap;

            if search_needs_room || compact_heading {
                self.draw_controls(frame, row(controls_area), &keys);
                title_row.width = 0;
            } else if can_wrap {
                let bounds = row(below_header(controls_area, 1));
                self.draw_controls(frame, bounds, &keys);
                header_rows += 1;
            }
        }

        let heading_width = if can_share_row && !keys.is_empty() {
            title_row.width.saturating_sub(CONTROL_GAP as u16)
        } else {
            title_row.width
        };
        let mut heading = Destination::Saved.heading(title, heading_width);
        if self.field.is_none() && self.can_filter() {
            let count = self.saved_count();
            let noun = if count == 1 { "paper" } else { "papers" };
            let total = format!("  {count} {noun}");
            if heading.width() + Line::raw(&total).width() + CONTROL_GAP
                <= usize::from(title_row.width)
            {
                heading.push_span(Span::styled(total, theme::muted()));
            }
        }
        frame.render_widget(heading, title_row);

        paper_list_body(area, header_rows)
    }

    fn heading_can_wrap(&self, area: Rect) -> bool {
        let reserved = if self.scope_visible() { 3 } else { 2 };

        area.height > reserved
    }

    pub(in crate::workspace) fn scope_visible(&self) -> bool {
        self.field.is_none() && *self.browser.filters() != Filters::default()
    }

    fn heading_controls(&self, width: u16) -> Vec<(KeyCode, &'static str, &str)> {
        match self.field {
            Some(Field::Subject(_)) => vec![
                (KeyCode::Char(' '), "Space", "Toggle"),
                (KeyCode::Enter, "Enter", "Apply"),
                (KeyCode::Esc, "Esc", "Cancel"),
            ],
            Some(Field::Search(_)) => vec![
                (KeyCode::Enter, "Enter", "Apply"),
                (KeyCode::Esc, "Esc", "Cancel"),
            ],
            None if self.can_filter() => {
                let search = (KeyCode::Char('/'), "/", "Search");
                let subject = (KeyCode::Char('f'), "f", "");
                let clear = (
                    KeyCode::Char(CLEAR_SAVED_FILTERS_KEY),
                    CLEAR_SAVED_FILTERS_HINT,
                    "Clear",
                );
                let clear_in_heading = self.browser.counts().0 > 0 || self.load_warning().is_some();

                // Leave at least one column for the subject label before adding other controls.
                let search_width = controls_width(&[search, subject], COMPACT_CONTROL_GAP) + 1;
                let clear_width =
                    controls_width(&[search, subject, clear], COMPACT_CONTROL_GAP) + 1;
                let width = usize::from(width);

                let mut keys = if width >= search_width {
                    vec![search, subject]
                } else {
                    vec![subject]
                };

                if *self.browser.filters() != Filters::default()
                    && clear_in_heading
                    && width >= clear_width
                {
                    keys.push(clear);
                }

                keys
            }
            None => Vec::new(),
        }
    }

    fn draw_filters(&self, frame: &mut Frame, area: Rect, focused: bool) -> Rect {
        if area.height <= 1 {
            return area;
        }

        let filters = self.browser.filters();
        let header = padded(area);
        if let Some(Field::Search(search)) = &self.field {
            let label = "Search ";
            let label_width = label.len() as u16;
            let show_label = header.width >= label_width + MIN_FIELD_WIDTH;
            let field_x = header.x + u16::from(show_label) * label_width;

            if show_label {
                let bounds = Rect::new(header.x, header.y, label_width, 1);
                frame.render_widget(Line::styled(label, theme::muted()), bounds);
            }

            let bounds = Rect::new(field_x, header.y, header.right() - field_x, 1);
            search.draw(frame, bounds, focused);
            return self.draw_scope(frame, below_header(area, 1), false);
        }

        if *filters != Filters::default() {
            return self.draw_scope(frame, area, true);
        }

        area
    }

    fn draw_scope(&self, frame: &mut Frame, area: Rect, show_query: bool) -> Rect {
        if area.height <= 1 {
            return area;
        }

        let filters = self.browser.filters();
        let (matches, total) = self.browser.counts();
        let count = format!("{matches} of {total}");
        let summary = if show_query {
            filters.query.as_str()
        } else {
            ""
        };

        let header = padded(area);
        let mut text_width = header
            .width
            .saturating_sub(count.len() as u16 + CONTROL_GAP as u16);
        let mut count_y = header.y;

        // Give a long query the full row when there is space to move the count.
        let stacked_count = area.height > 3 && Line::raw(summary).width() > usize::from(text_width);
        let extra_row = u16::from(stacked_count);
        let mut text_x = header.x;
        if stacked_count {
            if Line::raw(summary).width() > usize::from(header.width) {
                text_x = area.x;
                text_width = area.width;
            } else {
                text_width = header.width;
            }
        }

        let max_lines = usize::from(area.height.saturating_sub(1 + extra_row)).min(2);
        let lines: Vec<_> = wrapped_excerpt(summary, usize::from(text_width), max_lines)
            .into_iter()
            .map(Line::raw)
            .collect();
        let height = lines.len().max(1) as u16;
        if stacked_count {
            count_y += height;
        }

        let count_width = count.len().min(usize::from(header.width)) as u16;
        let count_area = Rect::new(header.right() - count_width, count_y, count_width, 1);
        frame.render_widget(Line::styled(count, theme::muted()), count_area);

        let bounds = Rect::new(text_x, header.y, text_width, height);
        frame.render_widget(Paragraph::new(lines).style(theme::muted()), bounds);
        below_header(area, height + extra_row)
    }

    fn draw_empty(&self, frame: &mut Frame, area: Rect, warning: Option<&str>) {
        let (message, control) = if let Some(warning) = warning {
            (warning, None)
        } else if self.loading && !self.initialized {
            ("Loading saved papers…", None)
        } else if self.empty() {
            ("No saved papers", Some((KeyCode::Enter, "Enter", "Browse")))
        } else {
            let clear = self.field.is_none().then_some((
                KeyCode::Char(CLEAR_SAVED_FILTERS_KEY),
                CLEAR_SAVED_FILTERS_HINT,
                "Clear filters",
            ));
            (NO_MATCHING_PAPERS, clear)
        };

        let content = padded(area);
        let Some(control) = control else {
            draw_empty_state(frame, content, message);
            return;
        };

        let width = control_line(control).width();
        if content.height > 1 {
            let action_row = row(below_header(content, 1));
            self.draw_controls(frame, action_row, &[control]);
            draw_empty_state(frame, row(content), message);
        } else if width + message.len() + CONTROL_GAP <= usize::from(content.width) {
            let width = width as u16;
            let bounds = Rect::new(content.right() - width, content.y, width, 1);
            self.draw_controls(frame, bounds, &[control]);
            draw_empty_state(frame, content, message);
        } else {
            self.draw_controls(frame, content, &[control]);
        }
    }

    fn load_warning(&self) -> Option<String> {
        if let Some(error) = &self.load_error {
            return Some(error.clone());
        }

        let unreadable = self.saved.unreadable_records();
        (unreadable > 0).then(|| format!("Unreadable saved records: {unreadable}"))
    }

    pub(in crate::workspace) fn compact_load_warning(&self, area: Rect) -> Option<&'static str> {
        if self.removal_error.is_some()
            || !self.can_filter()
            || area.height >= MIN_ROWS_WITH_LOAD_WARNING
        {
            return None;
        }

        if self.load_error.is_some() {
            return Some("Load failed");
        }

        if self.saved.unreadable_records() == 0 {
            return None;
        }

        if self.browser.counts().0 == 0 {
            return Some("Unreadable saved records");
        }

        // Filter scope can leave only one list row. Keep it and fit the warning beside Open and Retry.
        let has_filter_scope = self.searching() || *self.browser.filters() != Filters::default();
        if has_filter_scope {
            Some("Bad records")
        } else if area.height <= 4 {
            Some("Unreadable saved records")
        } else {
            None
        }
    }

    fn draw_controls(&self, frame: &mut Frame, area: Rect, controls: &[(KeyCode, &str, &str)]) {
        let mut x = area.x;
        let mut hits = self.controls.borrow_mut();

        // Tighten spacing on wrapped rows before shortening a subject code.
        let gap = if controls_width(controls, CONTROL_GAP) > usize::from(area.width) {
            COMPACT_CONTROL_GAP
        } else {
            CONTROL_GAP
        };

        for &(key, binding, label) in controls {
            let available = usize::from(area.right().saturating_sub(x));
            let mut line = control_line((key, binding, label));
            if key == KeyCode::Char('f') && label.is_empty() {
                line = Line::from(theme::keycap(binding));
            } else if key == KeyCode::Enter && line.width() > available {
                line = Line::from(theme::action_label(label, theme::primary_action()));
            }

            if key == KeyCode::Char('f')
                && !label.is_empty()
                && self.browser.filters().subject_count() == 1
                && let Some(code) = self.browser.filters().subjects().next()
                && subject_label_is_code(label, code)
                && let Some(action) = line.spans.last_mut()
            {
                action.style = action.style.fg(theme::ACCENT);
            }

            if area.is_empty() || line.width() > available {
                break;
            }

            let width = line.width() as u16;
            let bounds = Rect::new(x, area.y, width, 1);
            frame.render_widget(line, bounds);
            hits.push((bounds, KeyEvent::from(key)));
            x = bounds.right() + control_gap_after(key, gap) as u16;
        }
    }
}

fn control_gap_after(key: KeyCode, gap: usize) -> usize {
    // In tight rows the picker's trailing padding separates it from Clear.
    if key == KeyCode::Char('f') && gap == COMPACT_CONTROL_GAP {
        return 0;
    }

    gap
}

fn controls_width(controls: &[(KeyCode, &str, &str)], gap: usize) -> usize {
    let mut width = 0;
    let mut spacing = 0;

    for &control in controls {
        width += spacing + control_line(control).width();
        spacing = control_gap_after(control.0, gap);
    }

    width
}

fn control_line((key, binding, label): (KeyCode, &str, &str)) -> Line<'static> {
    match key {
        KeyCode::Enter => theme::keycap_action(binding, label, theme::primary_action()),
        KeyCode::Char('f') => theme::subject_picker(binding, label),
        _ => theme::shortcuts(&[(binding, label)]),
    }
}

pub(in crate::workspace) fn paper_list_heading(area: Rect) -> Rect {
    padded(area)
}

pub(in crate::workspace) fn paper_list_body(area: Rect, header_rows: u16) -> Rect {
    let gap = u16::from(area.height >= HEADER_MIN_HEIGHT_WITH_GAP);
    below_header(area, header_rows + gap)
}

fn padded(area: Rect) -> Rect {
    if area.width > 2 * theme::PANEL_PADDING {
        return area.inner(Margin::new(theme::PANEL_PADDING, 0));
    }

    area
}

fn row(area: Rect) -> Rect {
    Rect {
        height: area.height.min(1),
        ..area
    }
}

pub(super) fn subject_label_is_code(label: &str, code: &str) -> bool {
    label == code && code != UNCATEGORIZED
}

pub(super) fn subject_excerpt(
    text: &str,
    code_ranges: &[Range<usize>],
    width: usize,
    rows: usize,
    style: Style,
) -> Vec<Line<'static>> {
    let mut lines = wrapped_excerpt(text, width, rows);
    if let Some(last) = lines.last_mut()
        && let Some(subject) = last.strip_suffix("|…")
    {
        *last = format!("{}…", subject.trim_end());
    }

    if code_ranges.is_empty() {
        return lines
            .into_iter()
            .map(|line| Line::styled(line, style))
            .collect();
    }

    // Keep the usual wrapping and ellipsis, and map each visible fragment back to its
    // source so only the subject codes receive the accent.
    let mut offset = 0;
    lines
        .into_iter()
        .map(|row| {
            let fragment = row.strip_suffix('…').unwrap_or(&row);
            let Some(start) = text[offset..].find(fragment).map(|start| offset + start) else {
                return Line::styled(row, style);
            };

            offset = start + fragment.len();
            let mut line = Line::default().style(style);
            let mut cursor = 0;
            for code in code_ranges {
                let left = code.start.max(start);
                let right = code.end.min(offset);
                if left >= right {
                    continue;
                }

                line.push_span(Span::raw(row[cursor..left - start].to_owned()));
                line.push_span(Span::styled(
                    row[left - start..right - start].to_owned(),
                    Style::new().fg(theme::ACCENT),
                ));
                cursor = right - start;
            }
            line.push_span(Span::raw(row[cursor..].to_owned()));

            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_subjects_drop_the_separator_before_the_ellipsis() {
        let subjects = "Astrophysics of Galaxies  |  Cosmology and Nongalactic Astrophysics";
        let lines = subject_excerpt(subjects, &[], 36, 1, theme::muted());

        assert_eq!(lines[0].to_string(), "Astrophysics of Galaxies…");
    }
}
