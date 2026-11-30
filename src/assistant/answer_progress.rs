use tokio::sync::watch;

use super::provider::{AssistantError, terminal_text};

pub(super) const MAX_ANSWER_BYTES: usize = 1024 * 1024;
// A JSON-escaped Unicode scalar can span two consecutive six-byte UTF-16 escapes.
const MAX_PARTIAL_ESCAPE_BYTES: usize = 12;

/// Receives the native text deltas of a structured paper answer.
pub struct AnswerProgress(watch::Sender<String>);

impl AnswerProgress {
    pub(super) fn channel() -> (Self, watch::Receiver<String>) {
        let (sender, receiver) = watch::channel(String::new());

        (Self(sender), receiver)
    }

    pub(super) fn clear(&self) {
        self.0.send_if_modified(|text| {
            if text.is_empty() {
                return false;
            }

            text.clear();
            true
        });
    }

    pub fn push(&self, delta: &str) -> Result<(), AssistantError> {
        if self.0.borrow().len() + delta.len() > MAX_ANSWER_BYTES {
            return Err(AssistantError::InvalidReply);
        }

        if !delta.is_empty() {
            self.0.send_modify(|text| text.push_str(delta));
        }

        Ok(())
    }
}

// The preview only projects strings from the structured response. The provider's final
// response is parsed and validated independently before it can become a conversation turn.
pub(super) fn preview_markdown(source: &str) -> String {
    let mut output = String::new();
    let mut remaining = source.trim_start();
    if !remaining.starts_with('{') {
        return output;
    }

    while let Some(start) = remaining.find('"') {
        let token = &remaining[start..];
        let Some(end) = string_end(token) else {
            break;
        };
        remaining = &token[end..];

        let key = serde_json::from_str::<String>(&token[..end]).ok();
        let evidence_limit = key.as_deref() == Some("evidence_limit");
        if key.as_deref() != Some("text") && !evidence_limit {
            continue;
        }

        let Some(value) = remaining.trim_start().strip_prefix(':') else {
            continue;
        };
        let value = value.trim_start();
        if !value.starts_with('"') {
            continue;
        }

        let text = match string_end(value) {
            Some(end) => {
                remaining = &value[end..];
                serde_json::from_str::<String>(&value[..end]).unwrap_or_default()
            }
            None => {
                remaining = "";
                decode_unfinished_string(value)
            }
        };
        let text = terminal_text(text);
        if text.trim().is_empty() {
            continue;
        }

        if !output.is_empty() {
            output.push_str("\n\n");
        }
        if evidence_limit {
            output.push_str("Evidence limit\n");
        }
        output.push_str(&text);
    }

    output
}

fn string_end(token: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, byte) in token.bytes().enumerate().skip(1) {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return Some(index + 1);
        }
    }

    None
}

fn decode_unfinished_string(value: &str) -> String {
    let mut quoted = value.to_owned();
    let earliest_end = value.len().saturating_sub(MAX_PARTIAL_ESCAPE_BYTES).max(1);

    for end in (earliest_end..=value.len()).rev() {
        if !value.is_char_boundary(end) {
            continue;
        }

        quoted.truncate(end);
        quoted.push('"');

        if let Ok(text) = serde_json::from_str(&quoted) {
            return text;
        }
    }

    String::new()
}

#[cfg(test)]
mod tests {
    use super::preview_markdown;

    #[test]
    fn incomplete_escapes_wait_for_the_next_delta() {
        let prefix = r#"{"passages":[{"text":"A quoted \"value\" and \uD83D\u"#;
        assert_eq!(preview_markdown(prefix), r#"A quoted "value" and "#);

        let resumed = format!("{prefix}DD2D");
        assert_eq!(preview_markdown(&resumed), r#"A quoted "value" and 🔭"#);
    }

    #[test]
    fn the_preview_omits_structured_pages_and_strips_controls() {
        let reply = r#"{
            "passages": [{"text": "From the\u001b passage", "pages": [3,4]}],
            "evidence_limit": "The next passage is incomplete"#;

        assert_eq!(
            preview_markdown(reply),
            "From the passage\n\nEvidence limit\nThe next passage is incomplete"
        );
    }
}
