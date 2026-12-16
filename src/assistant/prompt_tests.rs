use std::collections::HashSet;

use super::prompt::{Action, ExplanationLevel, PaperEvidence, build_findings_prompt, build_prompt};
use crate::paper::PaperId;

fn pages_for(
    pages: &[String],
    current_page: usize,
    level: ExplanationLevel,
    action: Action<'_>,
) -> (String, serde_json::Value) {
    let id = PaperId::new("2611.01234", 2.try_into().unwrap());
    let paper = PaperEvidence {
        id: &id,
        title: "Synthetic observations",
        current_page,
        pages,
    };

    let prompt = build_prompt(paper, level, action, &[]).unwrap();
    let input = serde_json::from_str(&prompt.input).unwrap();

    (prompt.instructions, input)
}

#[test]
fn retrieves_the_relevant_passage_after_a_long_preamble() {
    let mut pages = vec!["Generic material about observations.".to_owned(); 12];
    pages[10] = format!(
        "{}\nThe calibration rejects observations below the photon threshold.",
        "A long preamble. ".repeat(900)
    );

    let (_, input) = pages_for(
        &pages,
        3,
        ExplanationLevel::Intermediate,
        Action::Question("Which photon threshold does the calibration apply?"),
    );
    let excerpts = input["excerpts"].as_array().unwrap();

    assert_eq!(input["paper_version"], "2611.01234v2");
    assert_eq!(excerpts[0]["pdf_page"], 3);
    assert_eq!(excerpts[1]["pdf_page"], 11);
    assert!(
        excerpts[1]["text"]
            .as_str()
            .unwrap()
            .contains("photon threshold")
    );
}

#[test]
fn preserves_physical_page_numbers_and_reports_unavailable_requested_pages() {
    let pages = [
        "First page".to_owned(),
        String::new(),
        "Last page".to_owned(),
    ];

    let (_, input) = pages_for(
        &pages,
        2,
        ExplanationLevel::Novice,
        Action::Question("Compare page 2 with PDF p. 3 and page 99."),
    );
    let excerpts = input["excerpts"].as_array().unwrap();

    assert_eq!(input["current_pdf_page"], 2);
    assert_eq!(input["current_page_has_text"], false);
    assert_eq!(
        input["unavailable_requested_pages"],
        serde_json::json!([2, 99])
    );
    assert_eq!(excerpts[0]["pdf_page"], 3);
    assert_eq!(excerpts[1]["pdf_page"], 1);
}

#[test]
fn bounds_large_unicode_excerpts() {
    let pages = vec!["λ".repeat(30_000); 20];

    let (_, input) = pages_for(&pages, 10, ExplanationLevel::Advanced, Action::Explain);
    let excerpts = input["excerpts"].as_array().unwrap();

    assert!(excerpts.len() <= 6);
    for excerpt in excerpts {
        let text = excerpt["text"].as_str().unwrap();
        assert!(!text.is_empty());
        assert!(text.len() <= 2_400);
    }
}

#[test]
fn explanation_skills_supply_five_distinct_teaching_tasks() {
    let pages = ["Measured photon counts".to_owned()];
    let markers = [
        (ExplanationLevel::Beginner, "everyday question"),
        (ExplanationLevel::Novice, "worked example"),
        (
            ExplanationLevel::Intermediate,
            "method, evidence, and assumptions",
        ),
        (ExplanationLevel::Advanced, "design choices"),
        (ExplanationLevel::Expert, "alternative interpretations"),
    ];
    let mut instructions_seen = HashSet::new();

    for (level, marker) in markers {
        let (instructions, input) = pages_for(&pages, 1, level, Action::Explain);

        assert!(instructions.contains(marker), "skill for {}", level.label());
        assert!(instructions.contains("physical PDF"));
        assert!(instructions.contains("current page's main point"));
        assert!(instructions.contains("narrow terminal pane"));
        assert_eq!(input["task"], "explain_current_page");
        assert!(instructions_seen.insert(instructions));
    }
}

#[test]
fn explanations_and_questions_share_narrow_pane_guidance() {
    let pages = ["Measured photon counts".to_owned()];

    for action in [Action::Explain, Action::Question("What was measured?")] {
        let (instructions, _) = pages_for(&pages, 1, ExplanationLevel::Intermediate, action);

        assert!(instructions.contains("one short sentence"));
        assert!(instructions.contains("simple question, stop there"));
        assert!(instructions.contains("one or two short sentences"));
        assert!(instructions.contains("descriptive ## headings"));
        assert!(instructions.contains("numbered steps"));
        assert!(instructions.contains("bullets"));
        assert!(instructions.contains("Never bold a whole sentence"));
        assert!(instructions.contains("same pages in one passage"));
        assert!(instructions.contains("when the supporting pages change"));
    }
}

#[test]
fn quick_findings_quote_wrapped_results_with_physical_pages() {
    let papers =
        crate::arxiv::parse_feed(include_str!("../../tests/fixtures/arxiv/papers.xml")).unwrap();
    let pages = [
        "Background.".to_owned(),
        String::new(),
        "Results showed star formation rates\nwere 18% higher in pairs.".to_owned(),
        "Methods.".to_owned(),
        "Appendix.".to_owned(),
    ];
    let prepared = build_findings_prompt(&papers[0], &pages).unwrap();
    let quote = prepared.quote.unwrap();

    assert_eq!(
        quote,
        "Results showed star formation rates were 18% higher in pairs."
    );
    assert_eq!(prepared.prompt.supplied_pages.len(), 3);
    assert!(prepared.prompt.supplied_pages.contains(&3));

    let instructions = prepared.prompt.instructions;
    assert!(!instructions.contains("narrow terminal pane"));
    assert!(instructions.contains("everyday language"));
    assert!(instructions.contains("what the researchers wanted"));
    assert!(instructions.contains("main finding"));
    assert!(instructions.contains("why that result matters"));
}

#[test]
fn quick_findings_skip_incomplete_or_spoofed_quotes() {
    let mut papers =
        crate::arxiv::parse_feed(include_str!("../../tests/fixtures/arxiv/papers.xml")).unwrap();
    let paper = &mut papers[0];
    for summary in [
        "We find a signal [PDF p. 7].",
        "We find no association unless",
    ] {
        paper.summary = summary.to_owned();
        assert!(build_findings_prompt(paper, &[]).unwrap().quote.is_none());
    }
}
