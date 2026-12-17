use ratatui::{style::Style, text::Span};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn search_paste(text: &str) -> String {
    let printable: String = text
        .chars()
        .filter(|character| !character.is_control() || character.is_whitespace())
        .collect();

    printable.split_whitespace().collect::<Vec<_>>().join(" ")
}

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
        *last = with_suffix(last, width, "…");
    }

    lines
}

pub(super) fn truncate(text: &str, width: usize) -> String {
    truncate_with_suffix(text, width, "…")
}

pub(super) fn project_label(name: &str, width: usize) -> String {
    if Span::raw(name).width() <= width {
        return name.to_owned();
    }

    let ending = trailing_excerpt(name, width / 2);
    with_suffix(name, width, &format!("…{ending}"))
}

pub(super) fn truncate_with_suffix(text: &str, width: usize, suffix: &str) -> String {
    if Span::raw(text).width() <= width {
        return text.to_owned();
    }

    with_suffix(text, width, suffix)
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

fn with_suffix(text: &str, width: usize, suffix: &str) -> String {
    let suffix_width = Span::raw(suffix).width();
    if width < suffix_width {
        return fitted_prefix(suffix, width);
    }

    let prefix = fitted_prefix(text, width - suffix_width);
    format!("{}{suffix}", prefix.trim_end())
}

fn fitted_prefix(text: &str, mut remaining: usize) -> String {
    let mut shortened = String::new();
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        let columns = Span::raw(grapheme.symbol).width();
        if columns > remaining {
            break;
        }

        shortened.push_str(grapheme.symbol);
        remaining -= columns;
    }

    shortened
}

#[cfg(test)]
mod tests {
    use super::{project_label, trailing_excerpt, truncate, truncate_with_suffix, wrapped_excerpt};

    #[test]
    fn long_project_labels_keep_distinct_endings() {
        for ending in ["Bay", "Ridge"] {
            let name = format!("Comparative observations of coastal elevation at {ending}");
            let label = project_label(&name, 22);
            assert!(label.starts_with("Comparative"));
            assert!(label.ends_with(ending));
            assert!(ratatui::text::Span::raw(label).width() <= 22);
        }
    }

    #[test]
    fn excerpts_use_the_last_available_column_for_the_ellipsis() {
        assert_eq!(wrapped_excerpt("abcdefghijk", 6, 1), ["abcde…"]);
        assert_eq!(truncate("銀河研究", 5), "銀河…");
    }

    #[test]
    fn ascii_suffix_uses_terminal_columns_without_splitting_names() {
        assert_eq!(truncate_with_suffix("銀河研究", 6, "..."), "銀...");
        assert_eq!(truncate_with_suffix("銀河研究", 2, "..."), "..");
        assert_eq!(truncate_with_suffix("銀河", 4, "..."), "銀河");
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
