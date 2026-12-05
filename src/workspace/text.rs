use ratatui::{style::Style, text::Span};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn wrapped_excerpt<'a>(
    text: &str,
    options: impl Into<textwrap::Options<'a>>,
    rows: usize,
) -> Vec<String> {
    let options = options.into();
    let width = options.width;
    if width == 0 || rows == 0 {
        return Vec::new();
    }

    let wrapped = textwrap::wrap(text, options);
    let mut lines: Vec<_> = wrapped.iter().take(rows).map(ToString::to_string).collect();
    if wrapped.len() > rows
        && let Some(last) = lines.last_mut()
    {
        *last = with_ellipsis(last, width);
    }

    lines
}

pub(super) fn truncate(text: &str, width: usize) -> String {
    let span = Span::raw(text);
    if span.width() <= width {
        return text.to_owned();
    }

    with_ellipsis(text, width)
}

pub(super) fn trailing_excerpt(text: &str, width: usize) -> &str {
    let text = text.trim_end();
    let mut start = text.len();
    let mut remaining = width;
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        let columns = Span::raw(grapheme).width();
        let Some(next) = remaining.checked_sub(columns) else {
            break;
        };

        start = index;
        remaining = next;
    }

    let suffix = &text[start..];
    if start == 0 || text[..start].ends_with(char::is_whitespace) {
        return suffix.trim_start();
    }

    // Prefer whole words. If the last word cannot fit, keep its complete graphemes.
    suffix
        .split_once(char::is_whitespace)
        .map_or(suffix, |(_, words)| words.trim_start())
}

fn with_ellipsis(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }

    let mut remaining = width - 1;
    let mut shortened = String::new();
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        let columns = Span::raw(grapheme.symbol).width();
        if columns > remaining {
            break;
        }

        shortened.push_str(grapheme.symbol);
        remaining -= columns;
    }

    format!("{}…", shortened.trim_end())
}

#[cfg(test)]
mod tests {
    use super::{trailing_excerpt, truncate, wrapped_excerpt};

    #[test]
    fn excerpts_use_the_last_available_column_for_the_ellipsis() {
        assert_eq!(wrapped_excerpt("abcdefghijk", 6, 1), ["abcde…"]);
        assert_eq!(truncate("銀河研究", 5), "銀河…");
    }

    #[test]
    fn trailing_excerpts_keep_whole_words_and_respect_terminal_columns() {
        assert_eq!(
            trailing_excerpt("evidence for North cohort", 16),
            "for North cohort"
        );
        assert_eq!(trailing_excerpt("budget e\u{0301}x", 2), "e\u{0301}x");
        assert_eq!(trailing_excerpt("budget 銀河研究", 5), "研究");
    }
}
