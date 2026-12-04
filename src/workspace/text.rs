use ratatui::{style::Style, text::Span};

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
    use super::{truncate, wrapped_excerpt};

    #[test]
    fn excerpts_use_the_last_available_column_for_the_ellipsis() {
        assert_eq!(wrapped_excerpt("abcdefghijk", 6, 1), ["abcde…"]);
        assert_eq!(truncate("銀河研究", 5), "銀河…");
    }
}
