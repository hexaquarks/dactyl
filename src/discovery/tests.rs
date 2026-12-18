use super::*;
use time::OffsetDateTime;

// Test-only approvals. The live tree still has one route per selectable node.
fn subject_route(id: &str, feed: Feed, enabled: &[Provider]) -> Option<Route> {
    let approved = match (id, feed) {
        ("d003", Feed::Popular) => Route::OpenAlex(Some(OpenAlexFilter::Subfield("1702"))),
        ("d003", _) => Route::Arxiv(Some("cs.AI")),
        ("d377", _) => Route::Arxiv(Some("physics.acc-ph")),
        ("d010", _) => Route::OpenAlex(Some(OpenAlexFilter::Subfield("2730"))),
        _ => return None,
    };

    let provider = approved.provider();
    (enabled.contains(&provider) && provider.supports(feed)).then_some(approved)
}

#[test]
fn global_routes_keep_recent_search_and_daily_papers_separate() {
    assert_eq!(Route::global(Feed::Recent), Route::OpenAlex(None));
    assert_eq!(Route::global(Feed::Popular), Route::Arxiv(None));
    assert_eq!(Route::global(Feed::Hot), Route::Arxiv(None));
}

#[test]
fn display_codes_never_replace_native_filters_on_search_or_paging() {
    let enabled = [Provider::Arxiv, Provider::OpenAlex];
    for (id, display, native) in [
        ("d003", "cs.AI", "cs.AI"),
        ("d377", "phys.ACC", "physics.acc-ph"),
    ] {
        let route = subject_route(id, Feed::Recent, &enabled).unwrap();
        let recent = Query::new(route, "").unwrap();
        assert_eq!(recent.announcement_category(), Some(native), "{display}");

        let search = Query::new(route, "beam").unwrap();
        let page = search.page(MAX_RESULTS);
        assert_eq!(page.route(), route);
        assert_eq!(page.announcement_category(), None);

        let parameters = arxiv::Search::new(&page).unwrap().parameters();
        assert_eq!(parameters[0].1, format!(r#"cat:{native} AND (all:"beam")"#));
    }

    let popular = subject_route("d003", Feed::Popular, &enabled).unwrap();
    assert_eq!(
        popular,
        Route::OpenAlex(Some(OpenAlexFilter::Subfield("1702")))
    );
}

#[test]
fn disabled_and_unsupported_routes_do_not_broaden_scope() {
    let arxiv_only = [Provider::Arxiv];
    let openalex_only = [Provider::OpenAlex];
    assert_eq!(subject_route("d003", Feed::Popular, &arxiv_only), None);
    assert_eq!(subject_route("d003", Feed::Recent, &openalex_only), None);
    assert_eq!(subject_route("d377", Feed::Recent, &[]), None);
    assert_eq!(subject_route("d010", Feed::Hot, &openalex_only), None);
    assert_eq!(subject_route("unmapped", Feed::Recent, &arxiv_only), None);

    let oncology = subject_route("d010", Feed::Recent, &openalex_only).unwrap();
    let today = OffsetDateTime::now_utc().date();
    let hot = Query::for_feed(oncology, "", Feed::Hot, PublicationWindow::Any, today);
    assert!(hot.is_none());
}

#[test]
fn cancelling_an_idle_client_leaves_discovery_and_inbox_empty() {
    let directory = tempfile::tempdir().unwrap();
    let cache = PdfCache::new(directory.path().to_owned());
    let client = Client::start(Some(cache)).unwrap();

    client
        .submit(Request {
            generation: 1,
            query: None,
        })
        .unwrap();

    assert!(client.try_completion().is_none());
    assert!(client.arxiv().try_coverage_completion().is_none());
}

#[test]
fn switching_providers_cancels_the_previous_search_and_dispatches_only_to_the_new_source() {
    // Observe the real queues without starting either network worker.
    let (arxiv, next_arxiv) = arxiv::Client::capture_requests();
    let (openalex, mut updates) = openalex::Client::capture_requests();
    let client = Client {
        arxiv,
        openalex: Some(openalex),
    };

    let global = Request {
        generation: 1,
        query: Query::new(Route::OpenAlex(None), "botany"),
    };
    client.submit(global.clone()).unwrap();

    let cancellation = next_arxiv();
    assert_eq!(cancellation.generation, global.generation);
    assert!(cancellation.query.is_none());

    let dispatched = updates.borrow_and_update().clone().unwrap();
    assert_eq!(dispatched.generation, global.generation);
    assert_eq!(dispatched.query, global.query);

    let scoped = Request {
        generation: 2,
        query: Query::new(Route::Arxiv(Some("cs.AI")), "planning"),
    };
    client.submit(scoped.clone()).unwrap();

    assert!(updates.has_changed().unwrap());
    assert!(updates.borrow().is_none());

    let dispatched = next_arxiv();
    assert_eq!(dispatched.generation, scoped.generation);
    assert_eq!(dispatched.query, scoped.query);
}

#[test]
fn missing_verifier_rejects_the_request_instead_of_using_arxiv() {
    let client = Client::start(None).unwrap();
    let request = Request {
        generation: 1,
        query: Query::new(Route::OpenAlex(None), "botany"),
    };
    let failed = client.submit(request).unwrap_err();
    assert_eq!(failed.generation, 1);
    assert!(failed.result.unwrap_err().contains("PDF cache"));
}
