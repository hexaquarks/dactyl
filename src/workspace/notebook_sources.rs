use std::{
    collections::HashSet,
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
};

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use time::Month;

use crate::markdown;
use crate::paper::PaperId;

const OPENALEX_PREFIX: &str = "didakt://openalex/";
const SOURCE_PREFIX: &str = "didakt://arxiv/";
const PAGE_QUERY_PREFIX: &str = "?p=";
// A validated identifier needs only its legacy archive slash escaped.
const ID_PATH_ENCODING: &AsciiSet = &CONTROLS.add(b'/');

const YEAR_DIGITS: usize = 2;
const YEAR_MONTH_DIGITS: usize = 4;
const LEGACY_SEQUENCE_DIGITS: usize = 3;
const EARLY_MODERN_SEQUENCE_DIGITS: usize = 4;
const CURRENT_SEQUENCE_DIGITS: usize = 5;
const LEGACY_SUBJECT_LETTERS: usize = 2;

// arXiv records the submission month as YYMM in both identifier formats.
const FIRST_LEGACY_MONTH: &str = "9107";
const LAST_LEGACY_MONTH: &str = "0703";
const FIRST_MODERN_MONTH: &str = "0704";
const FIRST_FIVE_DIGIT_MONTH: &str = "1501";

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct SourceLink {
    paper_id: PaperId,
    page: Option<NonZeroUsize>,
}

impl SourceLink {
    pub(super) fn new(paper_id: PaperId, page: Option<NonZeroUsize>) -> Option<Self> {
        if paper_id.version().is_some() && !valid_arxiv_id(paper_id.work_id()) {
            return None;
        }

        Some(Self { paper_id, page })
    }

    pub(super) fn paper_id(&self) -> &PaperId {
        &self.paper_id
    }

    pub(super) fn page(&self) -> Option<NonZeroUsize> {
        self.page
    }

    pub(super) fn markdown_link(&self) -> String {
        let mut label = self.paper_id.label();
        if let Some(page) = self.page {
            label.push_str(&format!(", p. {page}"));
        }

        format!("[{label}]({})", self.destination())
    }

    fn destination(&self) -> String {
        let mut destination = match &self.paper_id {
            PaperId::Arxiv { arxiv_id, version } => {
                let encoded_id = utf8_percent_encode(arxiv_id, ID_PATH_ENCODING);
                format!("{SOURCE_PREFIX}{encoded_id}/v{version}")
            }
            PaperId::OpenAlex {
                openalex_id,
                pdf_digest,
            } => {
                format!("{OPENALEX_PREFIX}{openalex_id}/{pdf_digest}")
            }
        };

        if let Some(page) = self.page {
            destination.push_str(&format!("{PAGE_QUERY_PREFIX}{page}"));
        }

        destination
    }

    pub(super) fn parse_destination(destination: &str) -> Option<Self> {
        let (edition, page) = match destination.split_once(PAGE_QUERY_PREFIX) {
            Some((edition, page)) => (edition, Some(page.parse::<NonZeroUsize>().ok()?)),
            None => (destination, None),
        };

        let id = if let Some(path) = edition.strip_prefix(OPENALEX_PREFIX) {
            let (work, digest) = path.split_once('/')?;
            PaperId::openalex(work, digest)?
        } else {
            let path = edition.strip_prefix(SOURCE_PREFIX)?;
            let (encoded_id, version) = path.rsplit_once("/v")?;
            let id = percent_decode_str(encoded_id).decode_utf8().ok()?;
            PaperId::new(id.as_ref(), version.parse::<NonZeroU32>().ok()?)
        };
        let source = Self::new(id, page)?;

        // Require the written form so URL normalization can't admit alternate paths or queries.
        if source.destination() != destination {
            return None;
        }

        Some(source)
    }
}

pub(super) fn extract(markdown: &str) -> Vec<SourceLink> {
    let mut seen = HashSet::new();
    links(markdown)
        .map(|(_, source)| source)
        .filter(|source| seen.insert(source.clone()))
        .collect()
}

pub(super) fn links(markdown: &str) -> impl Iterator<Item = (Range<usize>, SourceLink)> + '_ {
    let mut image_depth = 0;

    // Markdown can emit link events inside an image's alternate text.
    Parser::new_ext(markdown, markdown::parser_options())
        .into_offset_iter()
        .filter_map(move |(event, range)| {
            match event {
                Event::Start(Tag::Image { .. }) => image_depth += 1,
                Event::End(TagEnd::Image) => image_depth -= 1,
                Event::Start(Tag::Link { dest_url, .. }) if image_depth == 0 => {
                    let source = SourceLink::parse_destination(&dest_url)?;
                    return Some((range, source));
                }
                _ => {}
            }

            None
        })
}

fn valid_arxiv_id(id: &str) -> bool {
    if let Some((archive, number)) = id.split_once('/') {
        if !valid_archive(archive) || number.len() != YEAR_MONTH_DIGITS + LEGACY_SEQUENCE_DIGITS {
            return false;
        }

        let Some(year_month) = number.get(..YEAR_MONTH_DIGITS) else {
            return false;
        };
        let sequence = &number[YEAR_MONTH_DIGITS..];

        // Legacy identifiers span the rollover from 1999 to 2000.
        let legacy_month = year_month >= FIRST_LEGACY_MONTH || year_month <= LAST_LEGACY_MONTH;

        return legacy_month && valid_year_month(year_month) && valid_sequence(sequence);
    }

    let Some((year_month, sequence)) = id.split_once('.') else {
        return false;
    };

    if !valid_year_month(year_month) || year_month < FIRST_MODERN_MONTH {
        return false;
    }

    let sequence_digits = if year_month < FIRST_FIVE_DIGIT_MONTH {
        EARLY_MODERN_SEQUENCE_DIGITS
    } else {
        CURRENT_SEQUENCE_DIGITS
    };

    sequence.len() == sequence_digits && valid_sequence(sequence)
}

fn valid_archive(archive: &str) -> bool {
    let name = if let Some((name, subject)) = archive.split_once('.') {
        if subject.len() != LEGACY_SUBJECT_LETTERS
            || !subject.bytes().all(|byte| byte.is_ascii_uppercase())
        {
            return false;
        }

        name
    } else {
        archive
    };

    name.split('-')
        .all(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_lowercase()))
}

fn valid_year_month(value: &str) -> bool {
    if value.len() != YEAR_MONTH_DIGITS || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }

    let month = &value[YEAR_DIGITS..];
    month
        .parse::<u8>()
        .is_ok_and(|month| Month::try_from(month).is_ok())
}

fn valid_sequence(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit()) && value.parse::<NonZeroU32>().is_ok()
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn paper(id: &str, version: u32) -> PaperId {
        PaperId::new(id, NonZeroU32::new(version).unwrap())
    }

    fn source(id: &str, version: u32, page: Option<usize>) -> SourceLink {
        SourceLink {
            paper_id: paper(id, version),
            page: page.map(|page| NonZeroUsize::new(page).unwrap()),
        }
    }

    #[test]
    fn writes_readable_links_that_round_trip_exact_editions_and_optional_pages() {
        let cases = [
            (
                "2611.34934",
                1,
                Some(6),
                "[arXiv 2611.34934v1, p. 6](didakt://arxiv/2611.34934/v1?p=6)",
            ),
            (
                "2611.34934",
                2,
                None,
                "[arXiv 2611.34934v2](didakt://arxiv/2611.34934/v2)",
            ),
            (
                "hep-th/9901001",
                3,
                Some(9),
                "[arXiv hep-th/9901001v3, p. 9](didakt://arxiv/hep-th%2F9901001/v3?p=9)",
            ),
            (
                "math.GT/0309136",
                1,
                None,
                "[arXiv math.GT/0309136v1](didakt://arxiv/math.GT%2F0309136/v1)",
            ),
            (
                "0706.0001",
                2,
                Some(1),
                "[arXiv 0706.0001v2, p. 1](didakt://arxiv/0706.0001/v2?p=1)",
            ),
            (
                "hep-th/0703001",
                1,
                None,
                "[arXiv hep-th/0703001v1](didakt://arxiv/hep-th%2F0703001/v1)",
            ),
            (
                "0704.0001",
                1,
                None,
                "[arXiv 0704.0001v1](didakt://arxiv/0704.0001/v1)",
            ),
            (
                "1412.0001",
                1,
                None,
                "[arXiv 1412.0001v1](didakt://arxiv/1412.0001/v1)",
            ),
            (
                "1501.00001",
                1,
                None,
                "[arXiv 1501.00001v1](didakt://arxiv/1501.00001/v1)",
            ),
        ];

        for (id, version, page, expected_markdown) in cases {
            let expected = source(id, version, page);
            let link = SourceLink::new(expected.paper_id.clone(), expected.page).unwrap();

            assert_eq!(link.markdown_link(), expected_markdown);
            assert_eq!(extract(expected_markdown), [expected]);
        }
    }

    #[test]
    fn finds_notebook_citations_in_first_appearance_order() {
        let markdown = r#"
[Older answer, p. 7][previous]
[Older answer, p. 2](didakt://arxiv/2610.90001/v1?p=2)
[Same target and a different label](didakt://arxiv/2610.90001/v1?p=7)

| Finding |
| ------- |
| [A revised edition, p. 7](didakt://arxiv/2610.90001/v2?p=7) |

[Uncited answer](didakt://arxiv/2610.90001/v1)
<didakt://arxiv/hep-th%2F9901001/v1?p=9>

[previous]: didakt://arxiv/2610.90001/v1?p=7 "Older answer"
"#;

        assert_eq!(
            extract(markdown),
            [
                source("2610.90001", 1, Some(7)),
                source("2610.90001", 1, Some(2)),
                source("2610.90001", 2, Some(7)),
                source("2610.90001", 1, None),
                source("hep-th/9901001", 1, Some(9)),
            ],
        );
    }

    #[test]
    fn ignores_markdown_that_does_not_create_a_source_link() {
        let markdown = r#"
Plain [p. 9] and [PDF p. 9]
didakt://arxiv/2611.34934/v1?p=9
`[inline code](didakt://arxiv/2611.34934/v1?p=9)`
\[escaped](didakt://arxiv/2611.34934/v1?p=9)
$[math](didakt://arxiv/2611.34934/v1?p=9)$
![image](didakt://arxiv/2611.34934/v1?p=9)
![image [alt text](didakt://arxiv/2611.34934/v1?p=9)](picture.png)
<a href="didakt://arxiv/2611.34934/v1?p=9">raw HTML</a>
[Missing definition][missing]

```md
[fenced code](didakt://arxiv/2611.34934/v1?p=9)
```

[Real link](didakt://arxiv/2611.34934/v1?p=1)
"#;

        assert_eq!(extract(markdown), [source("2611.34934", 1, Some(1))]);
    }

    #[test]
    fn rejects_invalid_notebook_destinations_written_by_external_editors() {
        let invalid = [
            "https://arxiv.org/abs/2611.34934v1",
            "didakt://example/2611.34934/v1",
            "didakt://arxiv.evil/2611.34934/v1",
            "didakt://arxiv@evil/2611.34934/v1",
            "didakt://arxiv:443/2611.34934/v1",
            "didakt://arxiv/2611.34934",
            "didakt://arxiv/2611.34934/v0",
            "didakt://arxiv/2611.34934/v4294967296",
            "didakt://arxiv/2611.34934/v01",
            "didakt://arxiv/2611.34934/v1?p=0",
            "didakt://arxiv/2611.34934/v1?p=-2",
            "didakt://arxiv/2611.34934/v1?p=18446744073709551616",
            "didakt://arxiv/2611.34934/v1?p=2&p=7",
            "didakt://arxiv/2611.34934/v1?p=2&extra=7",
            "didakt://arxiv/2611.34934/v1?p=",
            "didakt://arxiv/2611.34934/v1?",
            "didakt://arxiv/2611.34934/v1#p=2",
            "didakt://arxiv/2611.34934/v1?p=2#fragment",
            "didakt://arxiv/hep-th/9901001/v1",
            "didakt://arxiv/hep-th%252F9901001/v1",
            "didakt://arxiv/%2E%2E%2F2611.34934/v1",
            "didakt://arxiv/hep-th%5C9901001/v1",
            "didakt://arxiv/hep-th%ZZ9901001/v1",
            "didakt://arxiv/hep-th%2F9901001%2Fextra/v1",
            "didakt://arxiv/%FF/v1",
            "didakt://arxiv/hep-th%2F9901001%00/v1",
            "didakt://arxiv/2613.34934/v1",
            "didakt://arxiv/0703.0001/v1",
            "didakt://arxiv/0706.00001/v1",
            "didakt://arxiv/1501.0001/v1",
            "didakt://arxiv/hep-th%2F9106001/v1",
            "didakt://arxiv/hep-th%2F0704001/v1",
            "didakt://arxiv/some-paper/v1",
        ];

        for destination in invalid {
            let markdown = format!("[External edit]({destination})");
            assert!(extract(&markdown).is_empty(), "{markdown}");
        }
    }

    #[test]
    fn refuses_to_write_links_for_malformed_paper_ids() {
        for id in [
            "",
            "some-paper",
            "../2611.34934",
            "hep-th%2F9901001",
            "2611.34934v2",
        ] {
            assert!(SourceLink::new(paper(id, 1), None).is_none(), "{id}");
        }

        assert!(SourceLink::new(paper("2611.34934", 1), None).is_some());
    }

    #[test]
    fn openalex_source_pins_the_full_pdf_digest_and_page() {
        let digest = blake3::hash(b"original").to_hex();
        let destination = format!("didakt://openalex/W123/{digest}?p=4");
        let source = SourceLink::parse_destination(&destination).unwrap();

        assert_eq!(source.paper_id().version(), None);
        assert_eq!(source.page().unwrap().get(), 4);
        assert_eq!(extract(&source.markdown_link()), vec![source]);
        assert!(SourceLink::parse_destination("didakt://openalex/W123/short").is_none());
    }
}
