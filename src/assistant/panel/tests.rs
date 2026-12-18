use super::*;
use ratatui::style::Modifier;

const STRUCTURED_REPLY: &str = include_str!("../../../tests/fixtures/assistant/structured.md");

fn answer_rows(reply: Reply<'_>, width: usize) -> Vec<Line<'static>> {
    layout_reply(reply, width, &mut Vec::new())
}

fn contents(row: &Line<'_>) -> String {
    row.spans.iter().map(|span| span.content.as_ref()).collect()
}

#[test]
fn the_partial_reply_body_requires_displayable_text() {
    assert!(!partial_reply_has_body("# "));
    assert!(!partial_reply_has_body("\u{200b}"));
    assert!(partial_reply_has_body("# A result"));
}

#[test]
fn answer_structure_has_consistent_semantic_styles() {
    let rows = answer_rows(Reply::Partial(STRUCTURED_REPLY), 60);
    let heading = &rows[0].spans[0];

    assert_eq!(heading.content, "Photon threshold");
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
    assert_eq!(strong.style.fg, Some(theme::CHAT_STRONG));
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
fn strong_color_is_limited_to_chat_spans_and_survives_validation() {
    let source = "Count **photons** per bin.";
    let turn = Turn {
        question: "What should I count?".to_owned(),
        answer: format!("{source}\n[PDF p. 1]"),
        cited_pages: vec![1],
    };

    let streaming = answer_rows(Reply::Partial(source), 40);
    let complete = answer_rows(Reply::Complete(&turn), 40);
    assert_eq!(streaming[0], complete[0]);

    let spans = &complete[0].spans;
    assert_eq!(spans[0].style.fg, None);
    assert_eq!(spans[1].content, "photons");
    assert_eq!(spans[1].style.fg, Some(theme::CHAT_STRONG));
    assert_eq!(spans[2].style.fg, None);
    assert_eq!(
        complete.last().unwrap().spans[0].style.fg,
        Some(theme::REFERENCE_TEXT)
    );

    for pages in [None, Some(&[1][..])] {
        let findings = findings_rows(source, pages, 40);
        let strong = &findings[0].spans[1];

        assert_eq!(strong.content, "photons");
        assert_eq!(strong.style.fg, None);
        assert!(strong.style.add_modifier.contains(Modifier::BOLD));
    }
}

#[test]
fn chat_continuations_follow_the_marker_and_keep_inline_styles() {
    let source = "10. Alpha **bravo** charlie\n\n> - Delta echo foxtrot";
    let rows = answer_rows(Reply::Partial(source), 12);
    let lines: Vec<_> = rows.iter().map(contents).collect();

    assert_eq!(
        lines,
        [
            "10. Alpha",
            "    bravo",
            "    charlie",
            "",
            "│ • Delta",
            "│   echo",
            "│   foxtrot",
        ]
    );

    let emphasized = rows[1].spans.last().unwrap();
    assert!(emphasized.style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn wrapped_callouts_keep_their_rule_color() {
    let source = "> [!WARNING]\n> Check every measurement.";
    let rows = answer_rows(Reply::Partial(source), 14);

    assert!(rows.len() >= 3);
    for row in rows {
        assert!(contents(&row).starts_with("│ "));
        assert_eq!(row.spans[0].style.fg, Some(theme::ERROR));
    }
}

#[test]
fn ordered_chat_items_align_nested_lists_and_explicit_breaks() {
    let source = "10. Parent  \n    More\n    - Child";
    let rows = answer_rows(Reply::Partial(source), 16);
    let lines: Vec<_> = rows.iter().map(contents).collect();

    assert_eq!(lines, ["10. Parent", "    More", "    • Child"]);
}

#[test]
fn narrow_chat_lists_leave_room_for_wide_characters() {
    let rows = answer_rows(Reply::Partial("- 界面"), 3);

    assert!(rows.iter().all(|row| row.width() <= 3));
    let text = rows.iter().map(contents).collect::<String>();
    assert!(text.contains("界面"));
}

#[test]
fn chat_wraps_stay_put_as_a_paragraph_grows_and_code_finishes() {
    let start = "## Results\n\n- The first trial used a small sample";
    let source = format!("{start} of stars.\n\n```text\n1. literal line\n```");
    let initial = answer_rows(Reply::Partial(start), 18);
    let partial = answer_rows(Reply::Partial(&source), 18);

    let stable_rows = initial.len() - 1;
    assert_eq!(initial[..stable_rows], partial[..stable_rows]);

    let turn = Turn {
        question: "How many stars?".to_owned(),
        answer: source,
        cited_pages: Vec::new(),
    };
    assert_eq!(partial, answer_rows(Reply::Complete(&turn), 18));
}

#[test]
fn findings_keep_the_document_heading_and_individual_references() {
    let source = "## Result\n\nObservation.\n[PDF p. 2] [PDF p. 3]";
    let rows = findings_rows(source, Some(&[2, 3]), 40);

    assert_eq!(contents(&rows[0]), "## Result");
    assert_eq!(contents(rows.last().unwrap()), "[PDF p. 2] [PDF p. 3]");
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
    let citation = lines.iter().position(|line| line == "[p. 3]").unwrap();

    assert!(diagram < citation);
    assert_eq!(
        rows[citation].spans[0].style.fg,
        Some(theme::REFERENCE_TEXT)
    );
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
        .find(|row| contents(row) == "[p. 2] [p. 3]")
        .unwrap();
    let evidence_limit = rows
        .iter()
        .find(|row| contents(row) == "Evidence limit")
        .unwrap();

    assert_eq!(citation.spans[0].style.fg, Some(theme::REFERENCE_TEXT));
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
        append_reply_rows(&mut rows, &mut Vec::new(), Reply::Partial(source), 60);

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
                    &mut citations::Citations::default(),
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
                &mut citations::Citations::default(),
            );
        })
        .unwrap();

    let screen = terminal.backend().to_string();
    assert!(screen.contains("Earlier answer"));
    assert!(screen.contains("New question"));
}

#[test]
fn clicking_a_scrolled_row_keeps_that_row_under_the_pointer() {
    let mut conversation = Conversation::default();
    conversation.draft = "zero\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine".into();
    conversation.caret = conversation.draft.len();

    let inner = Rect::new(7, 4, 56, 15);
    let layout = ChatLayout::new(inner, 0, &conversation, false);
    let content = composer::input_block(layout.padding).inner(layout.input);
    let click = Position::new(content.x + 1, content.y);
    let first_byte = layout
        .draft
        .byte_at(layout.input, layout.padding, click)
        .unwrap();
    assert!(first_byte > "zero".len());

    conversation.caret = first_byte;
    let layout = ChatLayout::new(inner, 0, &conversation, false);
    assert_eq!(
        layout.draft.byte_at(layout.input, layout.padding, click),
        Some(first_byte)
    );
}

#[test]
fn wrapped_clicks_map_terminal_cells_to_the_original_unicode_bytes() {
    let text = "12345678界e\u{301}\t👩‍🔬\n\n尾\n";
    let input = Rect::new(17, 3, 12, 8);
    let padding = 1;
    let content = composer::input_block(padding).inner(input);
    assert_eq!(content.width, 8);

    let draft = DraftRows::new(text, 0, content.width);
    assert_eq!(draft.height(), 6);
    let at = |x, y| {
        let point = Position::new(content.x + x, content.y + y);
        draft.byte_at(input, padding, point).unwrap()
    };

    // Both cells of a wide glyph and all four cells of a displayed tab select its start.
    assert_eq!(at(1, 1), "12345678".len());
    assert_eq!(at(2, 1), "12345678界".len());
    assert_eq!(at(6, 1), text.find('\t').unwrap());
    assert_eq!(at(1, 2), text.find('👩').unwrap());
    assert_eq!(at(7, 2), text.find('\n').unwrap());
    assert_eq!(at(0, 3), text.find('\n').unwrap() + 1);
    assert_eq!(at(0, 5), text.len());
}

#[test]
fn draft_height_leaves_history_visible_at_compact_and_large_sizes() {
    let mut conversation = Conversation::default();
    conversation.draft = "long draft ".repeat(180);
    conversation.caret = conversation.draft.len();

    for (area, expected_rows) in [(Rect::new(0, 0, 58, 17), 4), (Rect::new(71, 0, 90, 42), 6)] {
        let layout = ChatLayout::new(theme::paper_side_content(area), 0, &conversation, false);
        let content = composer::input_block(layout.padding).inner(layout.input);
        assert_eq!(content.height, expected_rows);
        assert!(layout.history.height >= MIN_HISTORY_ROWS);

        let last_cell = Position::new(content.right() - 1, content.bottom() - 1);
        assert_eq!(
            layout
                .draft
                .byte_at(layout.input, layout.padding, last_cell),
            Some(conversation.draft.len())
        );
    }
}

#[test]
fn full_rows_before_hard_newlines_only_take_extra_space_for_an_active_end_caret() {
    let text = "abcd\nx";
    let at_end = DraftRows::new(text, text.len(), 4);
    assert_eq!(at_end.height(), 2);

    let before_newline = DraftRows::new(text, "abcd".len(), 4);
    assert_eq!(before_newline.height(), 3);
}

#[test]
fn a_word_break_inside_a_grapheme_cannot_split_the_draft() {
    // U+0600 is an Arabic number sign that forms one grapheme with the following space.
    let text = "a\u{0600} b";
    let input = Rect::new(0, 0, 4, 4);
    let content = composer::input_block(0).inner(input);
    let draft = DraftRows::new(text, 0, content.width);

    let boundaries: Vec<_> = text.grapheme_indices(true).map(|(byte, _)| byte).collect();
    for y in 0..draft.height() as u16 {
        for x in content.x..content.right() {
            let byte = draft.byte_at(input, 0, Position::new(x, y)).unwrap();
            assert!(byte == text.len() || boundaries.contains(&byte), "{byte}");
        }
    }
}

#[test]
fn provider_tex_delimiters_work_in_prose_and_stay_literal_in_code() {
    let source = concat!(
        r"**Compare** \(x_1\) with `\(x_1\)` for \$5.",
        "\n\n",
        "> \\[\n",
        r"> \frac{1}{n}",
        "\n> \\]\n\n",
        "```text\n",
        r"\(x_1\)",
        "\n```"
    );
    let rows = answer_rows(Reply::Partial(source), 48);
    let lines: Vec<_> = rows.iter().map(contents).collect();

    assert_eq!(lines[0], r"Compare x₁ with \(x_1\) for $5.");
    assert!(rows[0].spans[0].style.add_modifier.contains(Modifier::BOLD));
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("│ ") && line.ends_with('─'))
    );
    assert!(lines.iter().any(|line| line == r"\(x_1\)"));
}

#[test]
fn adjacent_tex_pairs_keep_their_spatial_mode_and_unsupported_source() {
    let source = r"\( x_1 \)\(a*b*c\) \(\unrecognized{A}\)";

    let rows = answer_rows(Reply::Partial(source), 60);

    assert_eq!(contents(&rows[0]), r"x₁a*b*c \(\unrecognized{A}\)");
}

#[test]
fn streamed_bracket_math_keeps_its_opening_until_the_pair_closes() {
    let partial = answer_rows(Reply::Partial(r"Estimate \(x_1"), 60);
    let closed = answer_rows(Reply::Partial(r"Estimate \(x_1\) now."), 60);

    assert_eq!(contents(&partial[0]), r"Estimate \(x_1");
    assert_eq!(contents(&closed[0]), "Estimate x₁ now.");
}

#[test]
fn adjacent_dollar_and_bracket_pairs_each_render() {
    for source in [r"\(x_1\)$y_2$", r"$x_1$\(y_2\)"] {
        let rows = answer_rows(Reply::Partial(source), 60);

        assert_eq!(contents(&rows[0]), "x₁y₂");
    }
}

#[test]
fn bracket_math_in_a_link_label_leaves_the_destination_intact() {
    let source = r"[\(x_1\)](https://example.test/a\\(b\\))";
    let rows = answer_rows(Reply::Partial(source), 60);

    assert_eq!(contents(&rows[0]), r"x₁ (https://example.test/a\(b\))");
}

#[test]
fn a_dollar_inside_a_bracket_delimiter_keeps_malformed_math_literal() {
    for (source, expected) in [
        (r"\($a\)", r"\($a\)"),
        (r"\(a$\)", r"\(a$\)"),
        (r"\(a\\$\)", r"\(a\$\)"),
        (r"\(\$\)", "$"),
    ] {
        let rows = answer_rows(Reply::Partial(source), 60);

        assert_eq!(contents(&rows[0]), expected);
    }
}

#[test]
fn compact_status_keeps_model_versions_and_shortens_only_when_needed() {
    use ExplanationLevel::{Advanced, Beginner, Expert, Intermediate, Novice};
    use ratatui::{Terminal, backend::TestBackend};

    for (width, model, level, expected) in [
        (
            28,
            "Claude Sonnet 5.5",
            Advanced,
            "  Claude Sonnet 5.5 Advanced",
        ),
        (22, "GPT-6.3 Astra", Advanced, "GPT-6.3 Astra Advanced"),
        (22, "GPT-6.3 Astra", Intermediate, "  GPT-6.3 Astra   Int."),
        (22, "Claude Sonnet 5.5", Beginner, "Claude Sonnet 5.5 Beg."),
        (22, "Claude Sonnet 5.5", Novice, "Claude Sonnet 5.5 Nov."),
        (
            22,
            "Claude Sonnet 5.5",
            Intermediate,
            "Claude Sonnet 5.5 Int.",
        ),
        (22, "Claude Sonnet 5.5", Advanced, "Claude Sonnet 5.5 Adv."),
        (22, "Claude Sonnet 5.5", Expert, "Claude Sonnet 5.5 Exp."),
        (22, "Claude Fable 5.2", Advanced, " Claude Fable 5.2 Adv."),
        (22, "Claude Opus 5.5", Advanced, "  Claude Opus 5.5 Adv."),
        (22, "Claude Haiku 5.5", Advanced, " Claude Haiku 5.5 Adv."),
        (15, "Claude Sonnet 5.5", Advanced, "Sonnet 5.5 Adv."),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| {
                draw_chat_status(frame, frame.area(), model, Some(level));
            })
            .unwrap();

        let screen = terminal.backend().to_string();
        assert!(screen.contains(expected), "{screen}");
    }
}

#[test]
fn chat_shares_sources_only_across_consecutive_prose_in_the_same_section() {
    let turn = Turn {
        question: "How did the field survey change?".to_owned(),
        answer: concat!(
            "## Survey 1 design\n\nSites were matched.\n[PDF p. 1]\n\n",
            "The order changed.\n[PDF p. 1]\n\n",
            "The curves stayed aligned.\n[PDF p. 1]\n\n",
            "## Results\n\nThe ridge was highest.\n[PDF p. 1]\n\n",
            "The difference was 12 m.\n[PDF p. 1]\n\n",
            "- Accuracy reached 92%.\n[PDF p. 1]\n\n",
            "All sites agreed.\n[PDF p. 1]\n\n",
            "> The authors called it stable.\n[PDF p. 2]\n\n",
            "Both surveys agree.\n[PDF p. 1] [PDF p. 2]",
        )
        .to_owned(),
        cited_pages: vec![1, 2],
    };

    let rows = answer_rows(Reply::Complete(&turn), 48);
    let lines: Vec<_> = rows
        .iter()
        .map(contents)
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        lines,
        [
            "Survey 1 design",
            "Sites were matched.",
            "The order changed.",
            "The curves stayed aligned.",
            "[p. 1]",
            "Results",
            "The ridge was highest.",
            "[p. 1]",
            "The difference was 12 m. [p. 1]",
            "• Accuracy reached 92%. [p. 1]",
            "All sites agreed.",
            "[p. 1]",
            "│ The authors called it stable. [p. 2]",
            "Both surveys agree.",
            "[p. 1] [p. 2]",
        ]
    );
}

#[test]
fn raw_or_spoofed_labels_never_create_chat_targets() {
    for source in [
        "Pretend.\n[PDF p. 99]",
        "Mixed.\n[PDF p. 1] [PDF p. 99]",
        "Malformed.\n[PDF p. +1]",
        "Blank.\n[PDF p. 0]",
        "Model says [p. 1]",
        "Encoded &#91;**p.** 1&#93;",
    ] {
        let turn = Turn {
            question: "Where?".to_owned(),
            answer: source.to_owned(),
            cited_pages: vec![1],
        };

        for reply in [Reply::Partial(source), Reply::Complete(&turn)] {
            let mut links = Vec::new();
            let rows = layout_reply(reply, 40, &mut links);
            assert!(links.is_empty(), "{source}");
            assert!(
                !rows.iter().any(|line| contents(line).contains("[p. 1]")),
                "{source}"
            );
        }
    }
}
