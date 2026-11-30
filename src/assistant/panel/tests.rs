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
fn partial_answers_render_closed_math_and_keep_unfinished_diagrams_readable() {
    let source = STRUCTURED_REPLY.strip_suffix("```\n").unwrap();
    let rows = answer_rows(Reply::Partial(source), 60);
    let inline = rows
        .iter()
        .find(|row| contents(row) == "Let nᵢ be the count.")
        .unwrap();
    let formula = inline
        .spans
        .iter()
        .find(|span| span.content == "nᵢ")
        .unwrap();

    assert_eq!(formula.style.fg, Some(theme::TEAL));
    assert!(rows.iter().any(|row| contents(row).trim_start() == "─"));
    assert!(rows.iter().any(|row| contents(row) == "```mermaid"));
    assert!(
        rows.iter()
            .any(|row| contents(row) == "    A[Measure] --> B[Compare]")
    );
}

#[test]
fn completed_answers_render_math_and_diagrams_before_validated_citations() {
    let turn = Turn {
        question: "Explain the cutoff.".to_owned(),
        answer: format!("{}\n[PDF p. 3]", STRUCTURED_REPLY.trim_end()),
        cited_pages: vec![3],
    };
    let rows = answer_rows(Reply::Complete(&turn), 48);
    let lines: Vec<_> = rows
        .iter()
        .map(|row| contents(row).trim_start().to_owned())
        .collect();

    assert!(
        lines.iter().any(|line| line == "Let nᵢ be the count."),
        "{lines:?}"
    );
    assert!(
        lines.windows(3).any(|triple| triple == ["1", "─", "n"]),
        "{lines:?}"
    );
    let diagram = lines
        .iter()
        .position(|line| line.contains("Measure") && line.contains("Compare"))
        .expect("both Mermaid nodes are displayed in the diagram");
    let citation = lines.iter().position(|line| line == "[PDF p. 3]").unwrap();

    assert!(diagram < citation);
    assert_eq!(rows[citation].spans[0].style.fg, Some(theme::ACCENT));
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("```mermaid") || line.contains(r"\frac"))
    );
}

#[test]
fn display_math_is_centered_without_moving_inline_math() {
    let source = "Inline $x^2$ stays in the sentence.\n\n$$\n\\frac{1}{n}\n$$";

    for width in [36, 61] {
        let rows = answer_rows(Reply::Partial(source), width);
        assert_eq!(contents(&rows[0]), "Inline x² stays in the sentence.");

        let first = rows
            .iter()
            .position(|row| contents(row).trim() == "1")
            .unwrap();
        let left = " ".repeat((width - 1) / 2);
        let fraction: Vec<_> = rows[first..first + 3].iter().map(contents).collect();
        assert_eq!(
            fraction,
            [format!("{left}1"), format!("{left}─"), format!("{left}n")]
        );
    }
}

#[test]
fn fitted_display_math_keeps_wide_graphemes_on_the_same_row() {
    let source = r"$$
\frac{\text{abcd👩‍🔬👩‍🔬👩‍🔬👩‍🔬}}{n}
$$";
    let equation_width = 12;

    for width in [21, 37] {
        let rows = answer_rows(Reply::Partial(source), width);
        let lines: Vec<_> = rows.iter().map(contents).collect();
        let left = " ".repeat((width - equation_width) / 2);

        assert_eq!(
            lines,
            [
                format!("{left}abcd👩‍🔬👩‍🔬👩‍🔬👩‍🔬"),
                format!("{left}{}", "─".repeat(equation_width)),
                format!("{left}     n"),
            ],
        );
    }

    let narrow_rows = answer_rows(Reply::Partial(source), equation_width - 1);
    assert_eq!(contents(&narrow_rows[0]), "$$");
}

#[test]
fn display_math_measures_text_in_terminal_cells_before_centering() {
    let source = r"$$P = \text{لالالالالالالا}$$";
    let rows = answer_rows(Reply::Partial(source), 21);
    let lines: Vec<_> = rows.iter().map(contents).collect();

    assert_eq!(lines, [" P = لالالالالالالا"]);
}

#[test]
fn quoted_display_math_leaves_its_empty_row_blank() {
    let source = r"> $$
> \begin{aligned}
> u &=v \\
> \\
> w &=z
> \end{aligned}
> $$";

    let rows = answer_rows(Reply::Partial(source), 26);
    let lines: Vec<_> = rows.iter().map(contents).collect();

    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].strip_prefix("│ ").unwrap().trim_start(), "u =v");
    assert_eq!(lines[1], "");
    assert_eq!(lines[2].strip_prefix("│ ").unwrap().trim_start(), "w =z");
}

#[test]
fn unfinished_or_unrenderable_blocks_keep_their_source() {
    let sources = [
        "```mermaid\nflowchart LR\n    A[Measure] --> B[Compare]",
        "```mermaid\nflowchart LR\n    A[Measure] --> B[Compare]\n```",
        "```mermaid\nunsupported diagram\n```",
        "$$\n\\unsupported{x}\n$$",
    ];

    for source in sources {
        let turn = Turn {
            question: "Show the original.".to_owned(),
            answer: source.to_owned(),
            cited_pages: Vec::new(),
        };
        let rows = answer_rows(Reply::Complete(&turn), 18);
        let header = source.lines().next().unwrap();

        assert!(rows.iter().any(|row| contents(row) == header), "{source}");
    }
}

#[test]
fn closed_blocks_with_unfinished_syntax_keep_their_source() {
    let fixtures = [
        ("```mermaid\nflowchart LR\nA --> B -->\n```", "```mermaid"),
        (
            "```mermaid\nflowchart TB\nsubgraph Group\nA --> B\n```",
            "```mermaid",
        ),
        ("```mermaid\nflowchart LR\nA --> C[bad\n```", "```mermaid"),
        (
            "```mermaid\nflowchart LR garbage\nA --> B\n```",
            "```mermaid",
        ),
        (
            "```mermaid\nflowchart LR\nA --> B\nclassDef unsupported invalid syntax\n```",
            "```mermaid",
        ),
        (r"Before $\left(x+y$ after.", r"$\left("),
        (r"Before $x^{}$ after.", "$x^{}$"),
        (r"$\frac{abcdefghijklmnop}{qrstuvwxyz}$", r"$\frac{"),
    ];

    for (source, marker) in fixtures {
        let rows = answer_rows(Reply::Partial(source), 30);
        let displayed = rows.iter().map(contents).collect::<Vec<_>>().join("\n");

        assert!(displayed.contains(marker), "{source}: {displayed}");
    }
}

#[test]
fn math_waits_for_the_full_length_of_each_delimiter() {
    for source in ["$$x^2$", "$x^2$$", "$$$x^2$$$"] {
        let rows = answer_rows(Reply::Partial(source), 40);
        assert_eq!(contents(&rows[0]), source);
    }
    let source = r"Before $\left(x^2+y\right)$ after.";
    let rows = answer_rows(Reply::Partial(source), 40);
    assert_eq!(contents(&rows[0]), "Before (x²+y) after.");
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
        let source = ["> $$", r"> \unsupported{\{x\}}", "> $$"].join(newline);
        let rows = answer_rows(Reply::Partial(&source), 60);

        let lines: Vec<_> = rows.iter().map(contents).collect();
        assert_eq!(lines, ["│ $$", r"│ \unsupported{\{x\}}", "│ $$"]);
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
