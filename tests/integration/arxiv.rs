use didakt::arxiv::{Search, parse_feed};
use didakt::discovery::{Query, Route};
use reqwest::Url;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[test]
fn a_subject_feed_sorts_by_first_publication_date() {
    let query = Query::new(Route::Arxiv(Some("astro-ph.GA")), "").unwrap();
    let params = Search::new(&query).unwrap().parameters();

    assert!(params.contains(&("search_query", "cat:astro-ph.GA".into())));
    assert!(params.contains(&("sortBy", "submittedDate".into())));
    assert!(params.contains(&("sortOrder", "descending".into())));
}

#[test]
fn all_words_stay_inside_the_requested_subject() {
    let query = Query::new(Route::Arxiv(Some("astro-ph.GA")), "  galaxy  formation  ").unwrap();

    assert_eq!(
        Search::new(&query).unwrap().parameters()[0],
        (
            "search_query",
            r#"cat:astro-ph.GA AND (all:"galaxy" AND all:"formation")"#.into(),
        )
    );
    assert!(
        Search::new(&query)
            .unwrap()
            .parameters()
            .contains(&("sortBy", "relevance".into()))
    );
}

#[test]
fn global_input_remains_plain_text_and_url_encoding_preserves_plus_signs() {
    let query = Query::new(Route::Arxiv(None), r#"C++ OR "cat:cs.AI""#).unwrap();
    let url = Search::new(&query)
        .unwrap()
        .url(&Url::parse("https://example.test/api/query").unwrap());

    assert!(url.as_str().contains("C%2B%2B"));
    assert_eq!(
        url.query_pairs()
            .find(|(key, _)| key == "search_query")
            .unwrap()
            .1,
        r#"all:"C++" AND all:"OR" AND all:"cat:cs.AI""#
    );
    assert!(Query::new(Route::Arxiv(None), "   ").is_none());
}

#[test]
fn atom_preserves_version_publication_author_and_cross_lists() {
    let entries = parse_feed(include_str!("../fixtures/arxiv/papers.xml")).unwrap();
    let paper = &entries[0];

    assert_eq!(paper.id.to_string(), "2501.01234v3");
    assert_eq!(paper.pdf_url, "https://arxiv.org/pdf/2501.01234v3");
    assert_eq!(paper.title, "Galaxies & their neighbors");
    assert_eq!(paper.authors, ["Ana Example", "Ren Ito"]);
    assert_eq!(paper.summary, "A study of the nearby galaxy population.");
    let first_publication = OffsetDateTime::parse("2025-01-03T12:30:00Z", &Rfc3339).unwrap();
    assert_eq!(paper.published_at, Some(first_publication));
    assert_eq!(paper.categories, ["astro-ph.GA", "astro-ph.CO", "astro-ph"]);
    assert_eq!(entries[1].id.to_string(), "astro-ph/9901234v2");
    assert_eq!(
        entries[1].pdf_url,
        "https://arxiv.org/pdf/astro-ph/9901234v2"
    );
}

#[test]
fn atom_pins_bare_and_mismatched_official_pdf_links_to_the_entry_identity() {
    let fixture = include_str!("../fixtures/arxiv/papers.xml");

    for source in [
        "http://arxiv.org/pdf/2501.01234",
        "http://arxiv.org/pdf/2501.01234v4",
        "http://arxiv.org/pdf/2501.99999v3",
    ] {
        let feed = fixture.replace("http://arxiv.org/pdf/2501.01234v3", source);
        let papers = parse_feed(&feed).unwrap();

        assert_eq!(
            papers[0].pdf_url, "https://arxiv.org/pdf/2501.01234v3",
            "{source}"
        );
    }
}

#[test]
fn atom_rejects_an_unverified_pdf_version_from_another_host() {
    let fixture = include_str!("../fixtures/arxiv/papers.xml");
    let feed = fixture.replace(
        "http://arxiv.org/pdf/2501.01234v3",
        "https://example.test/pdf/2501.01234v4",
    );

    let error = parse_feed(&feed).unwrap_err();
    assert!(error.to_string().contains("2501.01234v3"));
}

#[test]
fn empty_and_invalid_feeds_are_distinct() {
    assert!(
        parse_feed(include_str!("../fixtures/arxiv/empty.xml"))
            .unwrap()
            .is_empty()
    );
    assert!(parse_feed("<html>Unavailable</html>").is_err());
    assert!(parse_feed("<feed").is_err());
}

#[test]
fn an_atom_error_entry_exposes_the_api_message() {
    let error = parse_feed(include_str!("../fixtures/arxiv/error.xml")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "arXiv rejected the query: Invalid search query"
    );
}

#[test]
fn inbox_atom_pages_expose_the_result_set_bounds() {
    let xml = paging_metadata(24, 31);

    let page = didakt::arxiv::parse_search_page(&xml).unwrap();

    assert_eq!(page.start, 24);
    assert_eq!(page.total, 31);
    assert_eq!(page.papers.len(), 2);
}

#[test]
fn inbox_atom_requires_paging_metadata_even_when_discover_can_read_the_feed() {
    let xml = include_str!("../fixtures/arxiv/papers.xml");

    assert_eq!(parse_feed(xml).unwrap().len(), 2);
    assert!(didakt::arxiv::parse_search_page(xml).is_err());
}

fn paging_metadata(start: usize, total: usize) -> String {
    let xml = include_str!("../fixtures/arxiv/papers.xml");
    let metadata = format!(
        r#"<os:startIndex xmlns:os="http://a9.com/-/spec/opensearch/1.1/">{start}</os:startIndex>
<os:totalResults xmlns:os="http://a9.com/-/spec/opensearch/1.1/">{total}</os:totalResults>"#
    );

    xml.replace("</feed>", &format!("{metadata}</feed>"))
}
