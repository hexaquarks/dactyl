use super::*;
use ratatui::style::Modifier;

const STRUCTURED_REPLY: &str = include_str!("../../../tests/fixtures/assistant/structured.md");

fn contents(row: &Line<'_>) -> String {
    row.spans.iter().map(|span| span.content.as_ref()).collect()
}

#[test]
fn answer_structure_has_consistent_semantic_styles() {
    let rows = answer_rows(Reply::Partial(STRUCTURED_REPLY), 60);
    let heading = &rows[0].spans[0];

    assert_eq!(heading.content, "Photon threshold");
    assert_eq!(heading.style.fg, Some(theme::ACCENT));
    assert!(heading.style.add_modifier.contains(Modifier::BOLD));

    let prose = rows
        .iter()
        .find(|row| contents(row).starts_with("The authors"))
        .unwrap();
    let strong = prose
        .spans
        .iter()
        .find(|span| span.content == "ten photons")
        .unwrap();
    assert_eq!(strong.style.fg, None);
    assert!(strong.style.add_modifier.contains(Modifier::BOLD));

    let note = rows.iter().find(|row| contents(row) == "│ Note").unwrap();
    assert_eq!(note.spans[0].style.fg, Some(theme::ACCENT));
    assert!(
        rows.iter()
            .any(|row| contents(row) == "1. Measure the count.")
    );
    assert!(
        rows.iter()
            .any(|row| contents(row) == "2. Compare it with the cutoff.")
    );
}

#[test]
fn math_and_mermaid_source_remains_readable() {
    let rows = answer_rows(Reply::Partial(STRUCTURED_REPLY), 60);
    let inline = rows
        .iter()
        .find(|row| contents(row) == "Let $n_i$ be the count.")
        .unwrap();
    let formula = inline
        .spans
        .iter()
        .find(|span| span.content == "$n_i$")
        .unwrap();

    assert_eq!(formula.style.fg, Some(theme::TEAL));
    assert!(rows.iter().any(|row| contents(row) == r"\frac{1}{n}"));
    assert!(rows.iter().any(|row| contents(row) == "```mermaid"));
    assert!(
        rows.iter()
            .any(|row| contents(row) == "    A[Measure] --> B[Compare]")
    );
}

#[test]
fn citation_stays_outside_an_unclosed_fence() {
    let source = "## Details\n\n```text\n**literal**\n[PDF p. 2] [PDF p. 3]\n\nEvidence limit\nOnly two excerpts.";
    let turn = Turn {
        question: "Explain the cutoff.".to_owned(),
        answer: source.to_owned(),
        cited_pages: vec![2, 3],
    };
    let rows = answer_rows(Reply::Complete(&turn), 60);
    let citation = rows
        .iter()
        .find(|row| contents(row) == "[PDF p. 2] [PDF p. 3]")
        .unwrap();
    let evidence_limit = rows
        .iter()
        .find(|row| contents(row) == "Evidence limit")
        .unwrap();

    assert_eq!(citation.spans[0].style.fg, Some(theme::ACCENT));
    assert_eq!(citation.spans[0].style.bg, None);
    assert_eq!(evidence_limit.spans[0].style.fg, Some(theme::MUTED));
    assert!(
        evidence_limit.spans[0]
            .style
            .add_modifier
            .contains(Modifier::BOLD)
    );
}

#[test]
fn an_open_fence_keeps_its_header_while_the_reply_grows() {
    let chunks = [
        ("## Method\n\nUse **ten", "Use **ten"),
        ("## Method\n\nUse **ten** photons.", "Use ten photons."),
        ("## Method\n\n```mer", "```mer"),
        ("## Method\n\n```mermaid\nflowchart LR", "flowchart LR"),
        ("## Method\n\n```mermaid\nflowchart LR\n``", "``"),
    ];

    for (source, visible) in chunks {
        let rows = answer_rows(Reply::Partial(source), 60);

        assert_eq!(contents(&rows[0]), "Method");
        assert!(rows.iter().any(|row| contents(row) == visible), "{source}");
    }
}

#[test]
fn an_unvalidated_reply_cannot_display_a_physical_citation() {
    for source in [
        "Model says [PDF p. 99].",
        "Model says &#91;**PDF** p. 99&#93;.",
    ] {
        let rows = answer_rows(Reply::Partial(source), 60);
        let displayed = contents(&rows[0]);

        assert!(displayed.contains("99"));
        assert!(!displayed.contains("[PDF p. 99]"), "{displayed}");
    }
}

#[test]
fn display_math_inside_a_quote_keeps_tex_escapes_and_one_quote_prefix() {
    for newline in ["\n", "\r\n"] {
        let source = ["> $$", r"> \frac{1}{n} + \{x\}", "> $$"].join(newline);
        let rows = answer_rows(Reply::Partial(&source), 60);

        let lines: Vec<_> = rows.iter().map(contents).collect();
        assert_eq!(lines, ["│ $$", r"│ \frac{1}{n} + \{x\}", "│ $$"]);
    }
}

#[test]
fn a_partial_code_fence_header_survives_blank_lines() {
    let chunks = ["```rust\n", "```rust\n\n", "```rust\n\nlet value ="];

    for source in chunks {
        let mut rows = Vec::new();
        append_reply_rows(&mut rows, Reply::Partial(source), 60);

        assert!(rows.iter().any(|row| contents(row) == " • ```rust"));
    }
}

#[test]
fn the_first_chunk_is_visible_after_a_pending_question_draws() {
    use ratatui::{Terminal, backend::TestBackend};

    let conversation = Conversation::default();
    let older_turn = Turn {
        question: "What did they measure?".to_owned(),
        answer: "An older answer.\n".repeat(12),
        cited_pages: Vec::new(),
    };
    let turns = [older_turn];
    let mut terminal = Terminal::new(TestBackend::new(35, 5)).unwrap();

    for partial in [None, Some("## First result\n\nStill **typing")] {
        terminal
            .draw(|frame| {
                draw_transcript(
                    frame,
                    frame.area(),
                    &conversation,
                    &turns,
                    Some(("What changed?", partial)),
                    true,
                );
            })
            .unwrap();
    }

    let screen = terminal.backend().to_string();
    assert!(screen.contains("What changed?"));
    assert!(screen.contains("First result"));
    assert!(screen.contains("Still **typing"));
}

#[test]
fn a_pending_question_leaves_short_history_visible_in_a_tall_pane() {
    use ratatui::{Terminal, backend::TestBackend};

    let conversation = Conversation::default();
    let turns = [Turn {
        question: "Earlier question".to_owned(),
        answer: "Earlier answer".to_owned(),
        cited_pages: Vec::new(),
    }];
    let mut terminal = Terminal::new(TestBackend::new(52, 18)).unwrap();

    terminal
        .draw(|frame| {
            draw_transcript(
                frame,
                frame.area(),
                &conversation,
                &turns,
                Some(("New question", None)),
                true,
            );
        })
        .unwrap();

    let screen = terminal.backend().to_string();
    assert!(screen.contains("Earlier answer"));
    assert!(screen.contains("New question"));
}
