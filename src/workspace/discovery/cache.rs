use std::{
    collections::VecDeque,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::{Discovery, Fetch, ListPosition, ListScroll, Paper, Query, Results, paging::Paging};
use crate::{discovery::MAX_RESULTS, workspace::workspace_state::profile_path};

const FRESH_FOR: Duration = Duration::from_secs(5 * 60);
pub(super) const MAX_QUERIES: usize = 8;
pub(super) const MAX_CACHED_PAPERS: usize = MAX_RESULTS * 8;
const MAX_FAVORITES: usize = 6;
const MAX_PROFILE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Cache {
    recent: VecDeque<Snapshot>,
    favorites: VecDeque<Favorite>,
    path: Option<PathBuf>,
}

struct Snapshot {
    query: Query,
    papers: Arc<[Paper]>,
    paging: Paging,
    cursor: usize,
    top: ListPosition,
}

#[derive(Serialize, Deserialize)]
struct Favorite {
    code: String,
    papers: Vec<Paper>,
}

impl Cache {
    pub(super) fn with_profile(library: &Path) -> Self {
        let path = profile_path(library, "browse-cache.json");
        let favorites = Self::read(&path).unwrap_or_default();

        Self {
            path: Some(path),
            favorites,
            ..Self::default()
        }
    }

    fn read(path: &Path) -> Option<VecDeque<Favorite>> {
        if fs::metadata(path).ok()?.len() > MAX_PROFILE_BYTES as u64 {
            return None;
        }

        let bytes = fs::read(path).ok()?;
        let mut favorites: VecDeque<Favorite> = serde_json::from_slice(&bytes).ok()?;
        favorites.retain(|entry| (1..=MAX_RESULTS).contains(&entry.papers.len()));
        favorites.truncate(MAX_FAVORITES);
        Some(favorites)
    }

    pub(super) fn forget_favorite(&mut self, code: &str) {
        let count = self.favorites.len();
        self.favorites.retain(|entry| entry.code != code);
        if self.favorites.len() != count {
            let _ = self.save();
        }
    }

    fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };

        let mut bytes = serde_json::to_vec(&self.favorites)?;
        while bytes.len() > MAX_PROFILE_BYTES {
            self.favorites.pop_back();
            bytes = serde_json::to_vec(&self.favorites)?;
        }

        let directory = path.parent().expect("cache has a profile directory");
        fs::create_dir_all(directory)?;
        let mut file = NamedTempFile::new_in(directory)?;
        file.write_all(&bytes)?;
        file.persist(path)?;
        Ok(())
    }
}

impl Discovery {
    fn recent_results(&self) -> Option<(&Query, &Arc<[Paper]>)> {
        let query = self.active_query.as_ref()?;
        match &self.results {
            Results::Loaded {
                papers,
                announcements: false,
            } if query.is_recent() || self.paging.verified => Some((query, papers)),
            _ => None,
        }
    }

    pub(super) fn remember_query(&mut self) {
        let Some((query, papers)) = self.recent_results() else {
            return;
        };
        if papers.len() > MAX_CACHED_PAPERS {
            return;
        }

        let query = query.clone();
        let papers = papers.clone();
        let recent = &mut self.cache.recent;
        recent.retain(|entry| entry.query != query);
        recent.push_front(Snapshot {
            query,
            papers,
            paging: self.paging.clone(),
            cursor: self.result_cursor,
            top: self.hits.get_mut().papers.scroll.position(),
        });
        recent.truncate(MAX_QUERIES);
    }

    pub(super) fn restore_query(&mut self, query: &Query) -> bool {
        let recent = &mut self.cache.recent;
        if let Some(index) = recent.iter().position(|entry| entry.query == *query) {
            let entry = recent.remove(index).expect("found cached query");
            self.paging = entry.paging;
            self.results = Results::Loaded {
                papers: entry.papers,
                announcements: false,
            };
            self.result_cursor = entry.cursor;
            self.hits.get_mut().papers.scroll = ListScroll::at(entry.top);
        } else if let Some(code) = self.followed_subject()
            && let Some(entry) = self.cache.favorites.iter().find(|entry| entry.code == code)
        {
            // A restart always revalidates the saved first page, even when offline.
            self.paging = Paging::first(entry.papers.len(), false);
            self.paging.fetched = None;
            self.results = Results::Loaded {
                papers: entry.papers.clone().into(),
                announcements: false,
            };
        } else {
            return false;
        }

        self.resume_query();
        true
    }

    pub(super) fn resume_query(&mut self) {
        // Wait for the restored list to render before deciding whether it needs more PDFs.
        if self.pending.is_some() || self.paging.verified {
            return;
        }

        let stale = self
            .paging
            .fetched
            .is_none_or(|time| time.elapsed() >= FRESH_FOR);

        if stale && let Some((query, _)) = self.recent_results() {
            self.request(Some((Fetch::Refresh, query.clone())));
        } else {
            self.prefetch();
        }
    }

    fn followed_subject(&self) -> Option<&str> {
        let code = self.active_query.as_ref()?.announcement_category()?;
        self.tree.follows(code).then_some(code)
    }

    pub(super) fn save_favorite(&mut self) {
        if self.cache.path.is_none() {
            return;
        }

        let Some(code) = self.followed_subject().map(str::to_owned) else {
            return;
        };
        let Results::Loaded {
            papers,
            announcements: false,
        } = &self.results
        else {
            return;
        };

        self.cache.favorites.retain(|entry| entry.code != code);
        if !papers.is_empty() {
            self.cache.favorites.push_front(Favorite {
                code,
                papers: papers.iter().take(MAX_RESULTS).cloned().collect(),
            });
            self.cache.favorites.truncate(MAX_FAVORITES);
        }

        // Saving is best effort. A read-only profile can still browse the feed.
        let _ = self.cache.save();
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU32, time::Instant};

    use super::*;
    use crate::{
        arxiv::parse_feed,
        discovery::{Completion, FeedResults, OpenAlexFilter, Route},
        paper::PaperId,
    };

    fn page(first: usize) -> Vec<Paper> {
        let fixture = include_str!("../../../tests/fixtures/arxiv/papers.xml");
        let template = parse_feed(fixture).unwrap().remove(0);

        (first..first + MAX_RESULTS)
            .map(|number| {
                let mut paper = template.clone();
                paper.id = PaperId::new(format!("2501.{number:05}"), NonZeroU32::MIN);
                paper
            })
            .collect()
    }

    fn respond(browse: &mut Discovery, start: usize, papers: Vec<Paper>) {
        let request = browse.take_update().unwrap();
        assert_eq!(
            request.query,
            Some(browse.active_query.as_ref().unwrap().page(start))
        );

        browse.finish(Completion {
            generation: request.generation,
            result: Ok(FeedResults::Papers(papers)),
        });
    }

    #[test]
    fn a_cross_listed_favorite_reopens_its_own_native_cache() {
        let profile = tempfile::tempdir().unwrap();
        let workspace = profile.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("discover-favorites.json"), r#"["stat.ML"]"#).unwrap();

        let mut first = Discovery::with_profile(profile.path());
        first.open_recent_subject("stat.ML");
        respond(&mut first, 0, page(1));
        let selected = first.selected_paper().unwrap().id.clone();
        drop(first);

        let mut browse = Discovery::with_profile(profile.path());
        browse.show_category_list(super::super::tree::CategoryList::Favorites);
        browse.handle_picker_key(crossterm::event::KeyCode::Enter);
        assert_eq!(browse.followed_subject(), Some("stat.ML"));
        assert_eq!(browse.selected_paper().unwrap().id, selected);

        browse.open_recent_subject("cs.LG");
        assert!(browse.followed_subject().is_none());
        assert!(browse.selected_paper().is_none());
    }

    #[test]
    fn subject_identity_survives_reselecting_a_cross_list_in_all_subjects() {
        use crossterm::event::KeyCode;

        let mut browse = Discovery::default();
        let index = browse.tree.index("cs.LG").unwrap();
        browse.tree.toggle_follow(index);

        browse.open_recent_subject("stat.ML");
        assert_eq!(browse.tree.cursor, Some(index));
        browse.tree.toggle_follow(index);
        browse.tree.toggle_favorite(index);

        browse.handle_key(KeyCode::Tab.into());
        browse.handle_key(KeyCode::Enter.into());

        assert_eq!(browse.subject_code(), Some("stat.ML"));
        assert_eq!(browse.tree.follow_category(index), Some("stat.ML"));

        browse.handle_key(KeyCode::Tab.into());
        browse.handle_key(KeyCode::Char('w').into());
        assert!(!browse.tree.follows("stat.ML"));
        assert!(browse.tree.follows("cs.LG"));
        assert!(browse.tree.is_favorite(index));
    }

    #[test]
    fn reopening_a_secondary_category_restores_its_native_route() {
        let mut browse = Discovery::default();
        let index = browse.tree.index("cs.LG").unwrap();
        browse.tree.toggle_favorite(index);
        browse.open_recent_subject("stat.ML");
        let origin = browse.origin();

        browse.open_recent_subject("cs.AI");
        browse.restore(origin);
        assert_eq!(
            browse.active_query.unwrap().route(),
            Route::Arxiv(Some("stat.ML"))
        );
        assert_eq!(
            browse.tree.native_route,
            Some(Route::Arxiv(Some("stat.ML")))
        );
    }

    #[test]
    fn explicit_scopes_replay_the_requested_route_after_a_detour() {
        for (key, route) in [
            ("phySci", Route::OpenAlex(Some(OpenAlexFilter::Domain("3")))),
            ("cs", Route::OpenAlex(Some(OpenAlexFilter::Field("17")))),
            (
                "subfield:1304",
                Route::OpenAlex(Some(OpenAlexFilter::Subfield("1304"))),
            ),
            (
                "subfield:1708",
                Route::OpenAlex(Some(OpenAlexFilter::Subfield("1708"))),
            ),
            (
                "subfield:2207",
                Route::OpenAlex(Some(OpenAlexFilter::Subfield("2207"))),
            ),
            (
                "topic:T11958",
                Route::OpenAlex(Some(OpenAlexFilter::Topic("T11958"))),
            ),
            ("cs.SY", Route::Arxiv(Some("cs.SY"))),
            ("stat.ML", Route::Arxiv(Some("stat.ML"))),
        ] {
            let mut browse = Discovery::default();
            browse.open_recent_subject(key);
            let saved = browse.origin();
            assert_eq!(browse.subject_code(), Some(key));
            assert_eq!(browse.take_update().unwrap().query.unwrap().route(), route);

            browse.open_recent_subject("cs.AI");
            browse.restore(saved);
            assert_eq!(browse.take_update().unwrap().query.unwrap().route(), route);

            browse.text = "control".into();
            browse.queue_query(false);
            let scoped = browse.take_update().unwrap().query.unwrap();
            assert_eq!(scoped.route(), route);
            assert_eq!(scoped.terms(), ["control"]);
        }
    }

    #[test]
    fn cached_browse_pages_belong_to_the_exact_native_route() {
        let mut browse = Discovery::default();
        browse.open_recent_subject("cs.AI");
        respond(&mut browse, 0, vec![page(1).remove(0)]);
        browse.remember_query();

        for route in [
            Route::Arxiv(Some("cs.LG")),
            Route::OpenAlex(Some(OpenAlexFilter::Subfield("1702"))),
        ] {
            let other = Query::new(route, "").unwrap();
            browse.active_query = Some(other.clone());
            assert!(!browse.restore_query(&other));
        }

        let original = Query::new(Route::Arxiv(Some("cs.AI")), "").unwrap();
        browse.active_query = Some(original.clone());
        assert!(browse.restore_query(&original));
    }

    #[test]
    fn restart_refresh_keeps_anchors_and_fills_a_gap_larger_than_one_page() {
        let profile = tempfile::tempdir().unwrap();
        let workspace = profile.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("discover-favorites.json"), r#"["cs.AI"]"#).unwrap();

        let mut first = Discovery::with_profile(profile.path());
        first.open_recent_subject("cs.AI");
        respond(&mut first, 0, page(51));
        drop(first);

        let mut browse = Discovery::with_profile(profile.path());
        browse.open_recent_subject("cs.AI");
        browse.result_cursor = 4;
        let selected = browse.selected_paper().unwrap().id.clone();
        browse.hits.get_mut().papers.scroll = ListScroll::at(ListPosition {
            record: 2,
            skipped_lines: 1,
            detached: true,
        });

        respond(&mut browse, 0, page(1));
        assert_eq!(browse.selected_paper().unwrap().id, selected);
        assert_eq!(browse.result_cursor, 29);

        respond(&mut browse, 25, page(26));
        browse.approach_end(30);
        assert_eq!(browse.selected_paper().unwrap().id, selected);
        assert_eq!(browse.result_cursor, 54);
        let top = browse.hits.get_mut().papers.scroll.position();
        assert_eq!(top.record, 52);
        assert_eq!(top.skipped_lines, 1);
        assert!(top.detached);

        respond(&mut browse, 50, page(51));
        browse.approach_end(55);
        let Results::Loaded { papers, .. } = &browse.results else {
            panic!("expected refreshed papers");
        };
        let expected = [page(1), page(26), page(51)].concat();
        assert_eq!(&**papers, expected);
        assert_eq!(browse.selected_paper().unwrap().id, selected);
    }

    #[test]
    fn terminal_pages_remove_unconfirmed_papers_even_if_no_new_rows_arrive() {
        let short_page = page(26).into_iter().take(5).collect();
        let duplicate = vec![page(1).remove(0)];
        for (terminal, total) in [(short_page, 30), (duplicate, 25), (Vec::new(), 25)] {
            let mut browse = Discovery::default();
            browse.open_recent_subject("cs.AI");
            respond(&mut browse, 0, page(51));
            respond(&mut browse, 25, Vec::new());

            browse.paging.fetched = Some(Instant::now() - FRESH_FOR);
            browse.resume_query();
            respond(&mut browse, 0, page(1));
            browse.approach_end(26);
            respond(&mut browse, 25, terminal);

            let Results::Loaded { papers, .. } = &browse.results else {
                panic!("expected refreshed papers");
            };
            assert_eq!(papers.len(), total);
            assert!(browse.selected_paper().is_some());
            assert!(browse.take_update().is_none());
        }
    }

    #[test]
    fn duplicate_page_advances_once_without_looping_or_losing_later_results() {
        let mut browse = Discovery::default();
        browse.open_recent_subject("cs.AI");
        respond(&mut browse, 0, page(1));
        browse.approach_end(25);
        respond(&mut browse, 25, page(1));
        assert!(browse.take_update().is_none());

        browse.approach_end(25);
        respond(&mut browse, 50, page(26));
        browse.result_cursor = 25;
        assert_eq!(browse.selected_paper().unwrap().id, page(26)[0].id);
    }

    #[test]
    fn stale_text_query_revalidates_without_clearing_the_last_good_results() {
        let mut browse = Discovery {
            text: "stars".into(),
            ..Discovery::default()
        };
        browse.queue_query(false);
        respond(&mut browse, 0, vec![page(1).remove(0)]);
        browse.paging.fetched = Some(Instant::now() - FRESH_FOR);

        browse.open_scope(None);
        let request = browse.take_update().unwrap();
        assert_eq!(request.query, Query::new(Route::OpenAlex(None), "stars"));
        let selected = browse.selected_paper().unwrap().id.clone();
        browse.finish(Completion {
            generation: request.generation,
            result: Err("offline".into()),
        });
        assert_eq!(browse.selected_paper().unwrap().id, selected);
        assert!(browse.take_update().is_none());
    }

    #[test]
    fn returning_from_a_pdf_keeps_the_page_that_arrived_while_reading() {
        let mut browse = Discovery::default();
        browse.open_recent_subject("cs.AI");
        respond(&mut browse, 0, page(1));
        browse.result_cursor = 10;
        let origin = browse.origin();

        respond(&mut browse, 25, page(26));
        browse.restore(origin);
        assert_eq!(browse.result_cursor, 10);
        assert!(browse.take_update().is_none());

        browse.approach_end(25);
        respond(&mut browse, 50, Vec::new());
        browse.result_cursor = 25;
        assert_eq!(browse.selected_paper().unwrap().id, page(26)[0].id);
    }

    #[test]
    fn returning_from_a_pdf_does_not_replay_an_already_appended_page() {
        let mut browse = Discovery::default();
        browse.open_recent_subject("cs.AI");
        respond(&mut browse, 0, page(1));
        browse.result_cursor = 24;
        browse.approach_end(25);
        let origin = browse.origin();

        respond(&mut browse, 25, page(26));
        browse.restore(origin);
        assert_eq!(browse.result_cursor, 24);
        respond(&mut browse, 50, Vec::new());
        browse.result_cursor = 25;
        assert_eq!(browse.selected_paper().unwrap().id, page(26)[0].id);
    }

    #[test]
    fn profile_keeps_only_favorite_first_pages_and_survives_corruption() {
        let profile = tempfile::tempdir().unwrap();
        let workspace = profile.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let codes = [
            "cs.AI", "cs.CL", "cs.CV", "cs.LG", "cs.PL", "cs.SE", "cs.RO",
        ];
        let favorites = serde_json::to_vec(&codes).unwrap();
        fs::write(workspace.join("discover-favorites.json"), favorites).unwrap();

        let mut browse = Discovery::with_profile(profile.path());
        for code in codes {
            browse.open_recent_subject(code);
            respond(&mut browse, 0, page(1));
        }

        let path = workspace.join("browse-cache.json");
        let saved = fs::read(&path).unwrap();
        assert!(saved.len() <= MAX_PROFILE_BYTES);
        assert_eq!(Cache::read(&path).unwrap().len(), MAX_FAVORITES);

        browse.text = "private search".into();
        browse.queue_query(false);
        respond(&mut browse, 0, page(51));
        browse.open_recent_subject("math.CO");
        respond(&mut browse, 0, page(76));
        assert_eq!(fs::read(&path).unwrap(), saved);

        fs::write(&path, "interrupted").unwrap();
        let mut restarted = Discovery::with_profile(profile.path());
        restarted.open_recent_subject("cs.AI");
        assert!(matches!(restarted.results, Results::Loading));
    }

    #[test]
    fn recent_query_eviction_keeps_the_most_recent_visits() {
        let mut browse = Discovery::default();
        for index in 0..=MAX_QUERIES {
            browse.text = format!("query {index}");
            browse.queue_query(false);
            respond(&mut browse, 0, vec![page(index).remove(0)]);
        }

        browse.text = "query 1".into();
        browse.queue_query(false);
        assert!(browse.selected_paper().is_some());
        assert!(browse.take_update().is_none());

        browse.text = "query 0".into();
        browse.queue_query(false);
        assert!(matches!(browse.results, Results::Loading));
    }
}
