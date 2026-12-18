use std::collections::{HashMap, HashSet};

use super::*;
use crate::discovery::Query;
use crate::taxonomy::{Kind, Taxonomy};

const VISIBLE_SUBJECTS: usize = 419;
const FOLDED_TOPICS: usize = 4516;
const ARXIV_CATEGORIES: usize = 155;
const OPENALEX_KEYS: usize = 4796;
const SEARCHABLE_CODES: usize = 529;
const MAX_DEPTH: usize = 4;
const MAX_CODE_LENGTH: usize = 8;

#[test]
fn visible_rows_are_unique_parent_first_and_searchable() {
    let catalog = Catalog::bundled();
    assert_eq!(catalog.subjects().len(), VISIBLE_SUBJECTS);

    let mut depths = HashMap::new();
    let mut codes = HashSet::new();
    let mut names = HashSet::new();

    for subject in catalog.subjects() {
        let depth = subject.parent.map_or(1, |parent| depths[parent] + 1);
        assert!(depth <= MAX_DEPTH);
        assert!(depths.insert(subject.id, depth).is_none());
        assert_eq!(catalog.by_id(subject.id).unwrap().id, subject.id);
        assert!(!subject.name.trim().is_empty());
        assert!(names.insert(subject.name.to_lowercase()));
        assert!(subject.code.len() <= MAX_CODE_LENGTH);

        for code in std::iter::once(&subject.code).chain(&subject.aliases) {
            assert!(!code.is_empty());
            assert!(codes.insert(code.to_ascii_lowercase()), "{code}");
            let found = catalog.by_code(&code.to_ascii_uppercase()).unwrap();
            assert_eq!(found.id, subject.id);
        }

        let mut related = HashSet::new();
        for &id in &subject.related {
            assert_ne!(id, subject.id);
            assert!(related.insert(id));
            let other = catalog.visible(id).unwrap();
            assert!(other.related.contains(&subject.id));
        }
    }

    assert_eq!(codes.len(), SEARCHABLE_CODES);
    for retired in include_str!("../../data/catalog/retired.txt").lines() {
        assert!(catalog.by_code(retired).is_none());
    }
}

#[test]
fn every_arxiv_category_keeps_its_exact_filter_including_secondary_codes() {
    let catalog = Catalog::bundled();
    let official = Taxonomy::official();
    let mut remaining: HashSet<_> = official
        .nodes()
        .iter()
        .filter(|node| node.kind == Kind::Subject)
        .map(|node| node.code)
        .collect();
    assert_eq!(remaining.len(), ARXIV_CATEGORIES);

    for subject in catalog.subjects() {
        for &code in &subject.arxiv {
            assert!(remaining.remove(code), "{code}");
            assert_eq!(catalog.by_code(code).unwrap().id, subject.id);

            let route = Route::Arxiv(Some(code));
            assert_eq!(catalog.by_route(route).unwrap().id, subject.id);
            assert_eq!(Query::new(route, "waves").unwrap().route(), route);
        }
    }

    assert!(remaining.is_empty());

    // Pin both the default and secondary scopes independently of the registry order.
    let cross_listings = [
        ("d004", "cs.LG", "stat.ML"),
        ("d170", "eess.SY", "cs.SY"),
        ("d206", "math-ph", "math.MP"),
        ("d208", "math.NA", "cs.NA"),
        ("d300", "cs.IT", "math.IT"),
        ("d350", "stat.TH", "math.ST"),
    ];

    for (id, primary, secondary) in cross_listings {
        let subject = catalog.by_id(id).unwrap();
        assert_eq!(
            subject.route(Feed::Recent),
            Some(Route::Arxiv(Some(primary)))
        );
        assert_eq!(subject.arxiv.len(), 2);
        assert!(subject.arxiv.contains(&secondary));
    }
}

#[test]
fn openalex_hierarchy_and_folded_topic_filters_match_the_native_snapshot() {
    let catalog = Catalog::bundled();
    assert_eq!(catalog.topics().len(), FOLDED_TOPICS);

    let mut ids: HashSet<_> = catalog
        .subjects()
        .iter()
        .map(|subject| subject.id)
        .collect();

    let mut native = HashMap::new();
    for subject in catalog.subjects() {
        if let Some(key) = subject.openalex_key {
            let entry = (subject.id, subject.parent, subject.openalex.unwrap());
            assert!(native.insert(key, entry).is_none());
        }
    }

    for topic in catalog.topics() {
        assert!(ids.insert(topic.id));
        let entry = (topic.id, Some(topic.parent), topic.filter);
        assert!(native.insert(topic.code, entry).is_none());
        assert_eq!(catalog.by_id(topic.id).unwrap().id, topic.parent);

        let route = Route::OpenAlex(Some(topic.filter));
        assert_eq!(Query::new(route, "waves").unwrap().route(), route);
        assert_eq!(catalog.alternate(route, Feed::Recent), None);
    }
    assert_eq!(native.len(), OPENALEX_KEYS);

    let mut parents = Vec::new();
    for row in include_str!("../../data/openalex-topics.tsv")
        .lines()
        .skip(1)
    {
        let (key, name) = row.split_once('\t').unwrap();
        let (level, value) = key.split_once(':').unwrap();
        let (id, parent, filter) = native.remove(key).unwrap();

        let (depth, expected) = match level {
            "domain" => (0, OpenAlexFilter::Domain(value)),
            "field" => (1, OpenAlexFilter::Field(value)),
            "subfield" => (2, OpenAlexFilter::Subfield(value)),
            "topic" => (3, OpenAlexFilter::Topic(value)),
            _ => panic!("unexpected level {level}"),
        };
        parents.truncate(depth);
        assert_eq!(parents.len(), depth);
        assert_eq!(parent, parents.last().copied(), "{key}");
        assert_eq!(filter, expected);
        parents.push(id);

        let visible_id = if level == "topic" {
            let topic = catalog.topic_by_id(id).unwrap();
            assert_eq!(topic.name, name);
            topic.parent
        } else {
            id
        };

        let route = Route::OpenAlex(Some(filter));
        assert_eq!(catalog.by_route(route).unwrap().id, visible_id);
        assert_eq!(catalog.by_code(key).unwrap().id, visible_id);
    }

    assert!(native.is_empty());
}

#[test]
fn only_reviewed_pairs_can_switch_in_either_direction() {
    let catalog = Catalog::bundled();
    let pairs = [
        ("cs.AI", "1702", true),
        ("physics.bio-ph", "1304", false),
        ("cs.CV", "1707", true),
        ("cs.AR", "1708", false),
        ("cs.HC", "1709", true),
        ("eess.SP", "1711", true),
        ("physics.geo-ph", "1908", true),
        ("eess.SY", "2207", false),
        ("math-ph", "2610", true),
        ("math.NA", "2612", true),
    ];

    let dual_count = catalog
        .subjects()
        .iter()
        .filter(|subject| subject.openalex.is_some() && !subject.arxiv.is_empty())
        .count();
    assert_eq!(dual_count, pairs.len());

    for (code, subfield, approved) in pairs {
        let arxiv = Route::Arxiv(Some(code));
        let openalex = Route::OpenAlex(Some(OpenAlexFilter::Subfield(subfield)));
        let subject = catalog.by_route(arxiv).unwrap();
        assert_eq!(catalog.by_route(openalex).unwrap().id, subject.id);

        for feed in [Feed::Recent, Feed::Popular] {
            assert_eq!(subject.route(feed), Some(arxiv));
            let fallback = subject.route_with(feed, |provider| provider != Provider::Arxiv);
            assert_eq!(fallback, approved.then_some(openalex));
            assert_eq!(catalog.alternate(openalex, feed), approved.then_some(arxiv));

            for &category in &subject.arxiv {
                let native = Route::Arxiv(Some(category));
                assert_eq!(catalog.alternate(native, feed), fallback);
            }
        }

        assert_eq!(catalog.alternate(arxiv, Feed::Hot), None);
        assert_eq!(catalog.alternate(openalex, Feed::Hot), None);
    }
}

#[test]
fn disabled_or_unavailable_providers_never_widen_scope() {
    let catalog = Catalog::bundled();
    for subject in catalog.subjects() {
        for feed in [Feed::Recent, Feed::Popular, Feed::Hot] {
            let preferred = subject.route(feed);
            assert_eq!(subject.route_with(feed, |_| false), None);

            let arxiv_only = subject.route_with(feed, |provider| provider == Provider::Arxiv);
            let openalex_only = subject.route_with(feed, |provider| provider == Provider::OpenAlex);
            assert_eq!(preferred, arxiv_only.or(openalex_only));
            assert_eq!(arxiv_only.is_some(), !subject.arxiv.is_empty());

            if feed == Feed::Hot {
                assert_eq!(openalex_only, None);
            } else {
                assert!(preferred.is_some());
                if subject.arxiv.is_empty() {
                    assert_eq!(openalex_only, Some(Route::OpenAlex(subject.openalex)));
                }
            }

            for route in [arxiv_only, openalex_only].into_iter().flatten() {
                assert_eq!(catalog.by_route(route).unwrap().id, subject.id);
                if subject.arxiv.is_empty() || subject.openalex.is_none() {
                    assert_eq!(catalog.alternate(route, feed), None);
                }
            }
        }
    }
}

#[test]
fn display_codes_and_unknown_routes_cannot_be_used_as_native_filters() {
    let catalog = Catalog::bundled();
    let accelerator = catalog.by_code("phys.ACC").unwrap();
    assert_eq!(accelerator.id, "d377");
    assert_eq!(
        accelerator.route(Feed::Recent),
        Some(Route::Arxiv(Some("physics.acc-ph")))
    );

    assert!(catalog.by_code("missing").is_none());
    assert!(catalog.by_id("missing").is_none());

    for route in [
        Route::Arxiv(None),
        Route::OpenAlex(None),
        Route::Arxiv(Some("phys.ACC")),
        Route::OpenAlex(Some(OpenAlexFilter::Field("1702"))),
        Route::OpenAlex(Some(OpenAlexFilter::Topic("T0"))),
    ] {
        assert!(catalog.by_route(route).is_none());
        assert_eq!(catalog.alternate(route, Feed::Recent), None);
    }
}
