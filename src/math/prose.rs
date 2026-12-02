use std::borrow::Cow;

use super::{MathMode, render};

/// Typeset only delimited math in plain text, before the view measures or wraps it.
pub(crate) fn render_prose(source: &str) -> Cow<'_, str> {
    let mut markers = tex_markers(source);
    let mut output = String::new();
    let mut copied_to = 0;

    while let Some((start, opening)) = markers.next() {
        if opening == r"\$" {
            output.push_str(&source[copied_to..start]);
            output.push('$');
            copied_to = start + opening.len();
            continue;
        }

        let closing = match opening {
            "$" | "$$" => opening,
            r"\(" => r"\)",
            r"\[" => r"\]",
            _ => continue,
        };
        let body_start = start + opening.len();
        let mut lookahead = markers.clone();
        let Some((end, next)) = lookahead.find(|(_, marker)| *marker != r"\$") else {
            continue;
        };
        if next != closing {
            continue;
        }

        let body = &source[body_start..end];
        let after = end + closing.len();
        if opening == "$" && !is_inline_dollar_math(body, &source[after..]) {
            continue;
        }

        // Consume a complete pair even when unsupported, preserving its source as a unit.
        markers = lookahead;
        if let Some(formula) = render(body, MathMode::Inline) {
            output.push_str(&source[copied_to..start]);
            output.push_str(&formula.text);
            copied_to = after;
        }
    }

    if copied_to == 0 {
        return Cow::Borrowed(source);
    }

    output.push_str(&source[copied_to..]);
    Cow::Owned(output)
}

fn is_inline_dollar_math(body: &str, following: &str) -> bool {
    if body.starts_with(char::is_whitespace) || body.ends_with(char::is_whitespace) {
        return false;
    }

    // In “$5 to $10”, the second dollar sign opens another price.
    if following.starts_with(|ch: char| ch.is_ascii_digit()) {
        return false;
    }

    // In “$5+$x_1$”, the arithmetic sign separates the price from a formula.
    let starts_with_number = body.starts_with(|ch: char| ch.is_ascii_digit());
    let ends_with_operator = body.ends_with(['+', '-', '=', '/']);
    let followed_by_body = following.starts_with(|ch: char| !ch.is_whitespace());

    !(starts_with_number && ends_with_operator && followed_by_body)
}

/// Return whole dollar runs and unescaped TeX delimiters with their byte offsets.
fn tex_markers(source: &str) -> impl Iterator<Item = (usize, &str)> + Clone {
    let mut cursor = 0;

    std::iter::from_fn(move || {
        loop {
            let offset = source[cursor..].find(['$', '\\'])?;
            let start = cursor + offset;
            let tail = &source[start..];

            if tail.starts_with('$') {
                cursor = start + tail.bytes().take_while(|&byte| byte == b'$').count();
                return Some((start, &source[start..cursor]));
            }

            let escaped = tail[1..].chars().next()?;
            cursor = start + 1 + escaped.len_utf8();
            if matches!(escaped, '$' | '(' | ')' | '[' | ']') {
                return Some((start, &source[start..cursor]));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_the_problem_statement_from_discover() {
        let source = concat!(
            r"In the 1-out-of-$k$ problem $\mathrm{choose}^k_F$ ",
            r"for a function $F\colon A\times B\to\{0,1\}$, ",
            r"Alice gets $k$ distinct inputs $x_1,\ldots,x_k\in A$."
        );

        assert_eq!(
            render_prose(source),
            "In the 1-out-of-k problem (choose)ᵏ_F for a function F: A× B→{0,1}, Alice gets k distinct inputs x₁,…,xₖ∈ A."
        );
    }

    #[test]
    fn preserves_prose_currency_and_recovers_after_broken_expressions() {
        let source =
            r"A_*B*, $5 to $10, \$8. $\unknown{x}$, $x^{}$, $$$y$$$, $unfinished and $x_2$.";
        let expected = r"A_*B*, $5 to $10, $8. $\unknown{x}$, $x^{}$, $$$y$$$, $unfinished and x₂.";

        assert_eq!(render_prose(source), expected);
        assert_eq!(render_prose(r"Escape \\$x_1$"), r"Escape \\x₁");
    }

    #[test]
    fn distinguishes_currency_from_numeric_math() {
        assert_eq!(
            render_prose(r"Cost $5+$x_1$ or $2^n$ dollars."),
            "Cost $5+x₁ or 2ⁿ dollars."
        );
    }

    #[test]
    fn fits_display_delimiters_and_fractions_on_metadata_lines() {
        let source = r"\[\alpha^2\] versus $$y_2$$ and \(\frac{a+b}{c}\).";
        assert_eq!(render_prose(source), "α² versus y₂ and ((a+b)/(c)).");
    }
}
