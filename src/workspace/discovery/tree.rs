use std::{borrow::Cow, collections::HashSet, path::Path};

use crossterm::event::KeyCode;

use crate::{
    discovery::{Feed, Route},
    taxonomy::{BrowseNode, BrowseTree, Kind, Taxonomy},
};

use super::favorites::{Change, Favorites};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CategoryList {
    #[default]
    All,
    Favorites,
}

impl CategoryList {
    pub(super) fn other(self) -> Self {
        match self {
            Self::All => Self::Favorites,
            Self::Favorites => Self::All,
        }
    }
}

pub(super) struct SubjectTree {
    taxonomy: &'static BrowseTree,
    pub(super) native_route: Option<Route>,
    expanded: HashSet<usize>,
    favorites: Favorites,
    last_browsed_favorite: Option<&'static str>,
    all_cursor: Option<usize>,
    pub(super) list: CategoryList,
    pub(super) filter: String,
    pub(super) cursor: Option<usize>,
}

pub(super) struct Origin {
    native_route: Option<Route>,
    expanded: HashSet<usize>,
    all_cursor: Option<usize>,
    list: CategoryList,
    filter: String,
    cursor: Option<usize>,
}

impl Default for SubjectTree {
    fn default() -> Self {
        let taxonomy = BrowseTree::bundled();

        Self {
            taxonomy,
            native_route: None,
            expanded: HashSet::new(),
            favorites: Favorites::default(),
            last_browsed_favorite: None,
            all_cursor: None,
            list: CategoryList::All,
            filter: String::new(),
            cursor: taxonomy.first_root(),
        }
    }
}

impl SubjectTree {
    pub(super) fn origin(&self) -> Origin {
        Origin {
            native_route: self.native_route,
            expanded: self.expanded.clone(),
            all_cursor: self.all_cursor,
            list: self.list,
            filter: self.filter.clone(),
            cursor: self.cursor,
        }
    }

    pub(super) fn restore(&mut self, origin: Origin) {
        self.native_route = origin.native_route;
        self.expanded = origin.expanded;
        self.all_cursor = origin.all_cursor;
        self.list = origin.list;
        self.filter = origin.filter;

        // Favorites can change while this visit is suspended.
        let visible = self.visible(&self.filter);
        self.cursor = origin
            .cursor
            .filter(|index| visible.contains(index))
            .or_else(|| visible.first().copied());
    }

    pub(super) fn with_profile(library: &Path) -> Self {
        Self {
            favorites: Favorites::with_profile(library),
            ..Self::default()
        }
    }

    pub(super) fn node(&self, index: usize) -> &BrowseNode {
        self.taxonomy.node(index)
    }

    pub(super) fn subject_label(&self, index: usize) -> Cow<'static, str> {
        let node = self.node(index);
        if let Some(Route::Arxiv(Some(code))) = self.native_route
            && node.arxiv.len() > 1
        {
            return Taxonomy::bundled().subject_label(code);
        }

        Cow::Borrowed(node.scope_name(self.native_route))
    }

    pub(super) fn index(&self, key: &str) -> Option<usize> {
        self.taxonomy.index(key)
    }

    pub(super) fn has_children(&self, index: usize) -> bool {
        self.taxonomy.has_children(index)
    }

    pub(super) fn matches_filter(&self, index: usize, words: &[&str]) -> bool {
        self.taxonomy.matches(index, words)
    }

    pub(super) fn depth(&self, index: usize) -> usize {
        self.taxonomy.ancestors(index).count()
    }

    pub(super) fn is_expanded(&self, index: usize) -> bool {
        self.expanded.contains(&index)
    }

    pub(super) fn visible(&self, filter: &str) -> Vec<usize> {
        if self.list == CategoryList::All {
            return self.taxonomy.visible(&self.expanded, filter);
        }

        // Historical stars can point outside the ordinary field tree.
        let mut starred = self.starred_indices();
        let term = filter.trim().to_lowercase();
        if !term.is_empty() {
            let words: Vec<_> = term.split_whitespace().collect();
            starred.retain(|&index| self.taxonomy.matches(index, &words));
        }

        starred
    }

    fn starred_indices(&self) -> Vec<usize> {
        let mut indices: Vec<_> = self
            .favorites
            .starred_ids()
            .filter_map(|id| self.index(id))
            .collect();

        // Keep the previous startup order for imported arXiv shortcuts.
        let official = Taxonomy::bundled().nodes();
        indices.sort_by_cached_key(|&index| {
            let node = self.node(index);
            let route = self.saved_route(index).or_else(|| node.route(Feed::Recent));
            let rank = match route {
                Some(Route::Arxiv(Some(code))) => {
                    official.iter().position(|entry| entry.code == code)
                }
                _ => None,
            };
            (rank.unwrap_or(official.len()), node.name)
        });

        indices
    }

    // Following keeps the original arXiv codes and order, including cross-lists.
    pub(super) fn followed_codes(&self) -> impl Iterator<Item = &'static str> + '_ {
        Taxonomy::bundled()
            .nodes()
            .iter()
            .filter(|node| node.kind == Kind::Subject && self.follows(node.code))
            .map(|node| node.code)
            .chain(
                self.taxonomy
                    .openalex_subscriptions()
                    .filter(|key| self.follows(key)),
            )
    }

    pub(super) fn follows(&self, code: &str) -> bool {
        self.favorites.follows(code)
    }

    fn saved_route(&self, index: usize) -> Option<Route> {
        let node = self.node(index);
        let key = self.favorites.starred_route_key(node.id)?;
        node.native_route(key)
    }

    pub(super) fn requested_route(&self, index: usize) -> Option<Route> {
        let node = self.node(index);
        if let Some(route) = node.native_route(&self.filter) {
            return Some(route);
        }

        if self.list == CategoryList::Favorites && !node.code.eq_ignore_ascii_case(&self.filter) {
            return self.saved_route(index);
        }

        // Re-selecting a shared row opened from Following must keep its
        // exact provider and category until the reader chooses another scope.
        if self.list == CategoryList::All && self.filter.is_empty() {
            let route = self.native_route?;
            return node.subscription_key(route).map(|_| route);
        }

        None
    }

    pub(super) fn follow_category(&self, index: usize) -> Option<&'static str> {
        let node = self.node(index);
        let route = self
            .requested_route(index)
            .or_else(|| node.route(Feed::Recent))?;
        node.subscription_key(route)
    }

    pub(super) fn is_followed(&self, index: usize) -> bool {
        self.follow_category(index)
            .is_some_and(|key| self.follows(key))
    }

    pub(super) fn is_favorite(&self, index: usize) -> bool {
        self.favorites.starred(self.node(index).id)
    }

    pub(super) fn remember_browsed_subject(&mut self, index: usize) {
        if self.is_favorite(index) {
            self.last_browsed_favorite = Some(self.node(index).scope_code(self.native_route));
        }
    }

    pub(super) fn preferred_favorite(&self) -> Option<&'static str> {
        self.last_browsed_favorite.or_else(|| {
            let index = *self.starred_indices().first()?;
            Some(self.node(index).scope_code(self.saved_route(index)))
        })
    }

    pub(super) fn favorites_error(&self) -> Option<&'static str> {
        self.favorites.error
    }

    pub(super) fn take_follow_change(&mut self) -> Option<String> {
        while let Some(change) = self.favorites.changes.pop_front() {
            if let Change::Follow(code) = change {
                return Some(code.to_owned());
            }
        }

        None
    }

    pub(super) fn show_list(&mut self, list: CategoryList) {
        if list == self.list {
            return;
        }

        self.list = list;
        if list == CategoryList::Favorites {
            self.all_cursor = self.cursor;
        } else {
            self.cursor = self.all_cursor.take();
        }

        let visible = self.visible(&self.filter);
        if self.cursor.is_none_or(|index| !visible.contains(&index)) {
            self.cursor = self.taxonomy.preferred_match(&visible, &self.filter);
        }
    }

    pub(super) fn toggle_favorite(&mut self, index: usize) {
        let node = self.node(index);
        let id = node.id;
        let native_key = self
            .requested_route(index)
            .filter(|route| Some(*route) != node.route(Feed::Recent))
            .map(|route| node.scope_code(Some(route)));

        self.update_favorites(|favorites| favorites.toggle(Change::Star { id, native_key }));
    }

    pub(super) fn toggle_follow(&mut self, index: usize) {
        if let Some(code) = self.follow_category(index) {
            self.favorites.toggle(Change::Follow(code));
        }
    }

    pub(super) fn poll_favorites(&mut self) -> bool {
        let mut changed = false;

        while let Some(result) = self.favorites.take_result() {
            self.update_favorites(|favorites| favorites.apply_result(result));
            changed = true;
        }

        changed
    }

    fn update_favorites(&mut self, update: impl FnOnce(&mut Favorites)) {
        let previous_position = self
            .cursor
            .filter(|_| self.list == CategoryList::Favorites)
            .and_then(|cursor| {
                self.visible(&self.filter)
                    .iter()
                    .position(|&index| index == cursor)
            });
        update(&mut self.favorites);

        if self
            .last_browsed_favorite
            .and_then(|key| self.index(key))
            .is_some_and(|index| !self.is_favorite(index))
        {
            self.last_browsed_favorite = None;
        }

        if self.list != CategoryList::Favorites {
            return;
        }

        let visible = self.visible(&self.filter);
        if self.cursor.is_none_or(|cursor| !visible.contains(&cursor)) {
            let position = previous_position.unwrap_or_default();
            self.cursor = visible.get(position).or_else(|| visible.last()).copied();
        }
    }

    pub(super) fn set_filter(&mut self, filter: String) {
        let filter = filter.trim();
        if self.list == CategoryList::Favorites && self.filter != filter {
            self.all_cursor = None;
        }

        self.filter = filter.to_owned();
        let visible = self.visible(&self.filter);

        if self.filter.is_empty() {
            self.cursor = self.cursor.and_then(|index| {
                std::iter::once(index)
                    .chain(self.taxonomy.ancestors(index))
                    .find(|ancestor| visible.contains(ancestor))
            });
        } else {
            self.cursor = self.taxonomy.preferred_match(&visible, &self.filter);
        }

        self.cursor = self.cursor.or_else(|| visible.first().copied());
    }

    pub(super) fn reveal_subject(&mut self, index: usize) {
        // Historical scopes remain active in Papers without introducing hidden rows in All.
        if self.node(index).domain() || self.node(index).folded() {
            let visible = self.visible("");
            if self.cursor.is_none_or(|cursor| !visible.contains(&cursor)) {
                self.cursor = visible.first().copied();
            }
            return;
        }

        self.expanded.extend(self.taxonomy.ancestors(index));
        self.cursor = Some(index);
    }

    pub(super) fn toggle_branch(&mut self, index: usize) {
        if self.filter.is_empty() && self.has_children(index) && !self.expanded.remove(&index) {
            self.expanded.insert(index);
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<usize> {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(false),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(true),
            KeyCode::Home => self.cursor = self.visible(&self.filter).first().copied(),
            KeyCode::End => self.cursor = self.visible(&self.filter).last().copied(),
            KeyCode::Left | KeyCode::Char('h')
                if self.list == CategoryList::All && self.filter.is_empty() =>
            {
                self.collapse_or_go_to_parent();
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(index) = self.cursor
                    && self.list == CategoryList::All
                    && self.filter.is_empty()
                    && self.has_children(index)
                {
                    self.expanded.insert(index);
                }
            }
            KeyCode::Enter => {
                let index = self.cursor?;
                if self.node(index).route(Feed::Recent).is_some() {
                    return Some(index);
                }

                self.toggle_branch(index);
            }
            _ => {}
        }

        None
    }

    fn move_cursor(&mut self, down: bool) {
        let visible = self.visible(&self.filter);
        let position = self
            .cursor
            .and_then(|index| visible.iter().position(|&row| row == index));

        self.cursor = match (position, down) {
            (None, true) => visible.first().copied(),
            (Some(position), true) => visible.get(position + 1).copied().or(self.cursor),
            (Some(position), false) => Some(visible[position.saturating_sub(1)]),
            (None, false) => visible.first().copied(),
        };
    }

    fn collapse_or_go_to_parent(&mut self) {
        let Some(index) = self.cursor else {
            return;
        };

        if self.expanded.remove(&index) {
            return;
        }

        self.cursor = self.node(index).parent.or(Some(index));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_visible_subject_has_an_independent_round_trip_subscription() {
        use crate::taxonomy::subscription_route;

        const VISIBLE_SUBJECTS: usize = 415;

        let mut tree = SubjectTree::default();
        tree.expanded
            .extend(0..crate::catalog::Catalog::bundled().subjects().len());
        let rows = tree.visible("");
        assert_eq!(rows.len(), VISIBLE_SUBJECTS);

        for &index in &rows {
            let node = tree.node(index);
            let key = tree.follow_category(index).expect(node.name);
            assert_eq!(subscription_route(key), node.route(Feed::Recent));
            assert_eq!(tree.index(key), Some(index));

            tree.toggle_follow(index);
            assert!(tree.follows(key));
            assert!(!tree.is_favorite(index));
        }

        assert_eq!(tree.followed_codes().count(), rows.len());
        for index in rows {
            tree.toggle_follow(index);
        }
        assert_eq!(tree.followed_codes().count(), 0);
    }

    #[test]
    fn shared_subjects_keep_explicit_native_follows_separate_after_restart() {
        let library = tempfile::tempdir().unwrap();
        let mut tree = SubjectTree::with_profile(library.path());

        for key in ["field:17", "cs.AI", "subfield:1702", "cs.LG", "stat.ML"] {
            tree.set_filter(key.to_owned());
            let index = tree.cursor.unwrap();
            assert_eq!(tree.follow_category(index), Some(key));
            tree.toggle_follow(index);
        }

        let ai = tree.index("cs.AI").unwrap();
        tree.set_filter("subfield:1702".into());
        tree.toggle_favorite(ai);
        drop(tree);

        let mut tree = SubjectTree::with_profile(library.path());
        assert_eq!(tree.followed_codes().count(), 5);
        tree.show_list(CategoryList::Favorites);
        assert_eq!(tree.visible(""), [ai]);
        assert_eq!(tree.follow_category(ai), Some("subfield:1702"));

        tree.toggle_follow(ai);
        drop(tree);

        let tree = SubjectTree::with_profile(library.path());
        assert!(tree.is_favorite(ai));
        assert!(!tree.follows("subfield:1702"));
        for key in ["field:17", "cs.AI", "cs.LG", "stat.ML"] {
            assert!(tree.follows(key));
        }
    }

    #[test]
    fn restored_domain_stays_reachable_without_becoming_a_field() {
        let mut tree = SubjectTree::default();
        let domain = tree.index("phySci").unwrap();
        tree.toggle_favorite(domain);
        tree.reveal_subject(domain);

        assert!(tree.filter.is_empty());
        assert!(!tree.visible("").contains(&domain));
        assert!(tree.node(tree.cursor.unwrap()).field());
        assert_eq!(tree.follow_category(domain), None);

        tree.show_list(CategoryList::Favorites);
        let saved = tree.origin();
        assert_eq!(tree.visible(""), [domain]);

        tree.show_list(CategoryList::All);
        tree.restore(saved);
        assert_eq!(tree.cursor, Some(domain));
        assert_eq!(tree.visible(&tree.filter)[0], domain);
    }

    #[test]
    fn unfollowing_a_cross_list_respects_the_active_subscription_and_keeps_its_star() {
        let mut tree = SubjectTree::default();
        tree.favorites.toggle(Change::Follow("cs.LG"));
        tree.favorites.toggle(Change::Follow("stat.ML"));
        tree.native_route = Some(Route::Arxiv(Some("stat.ML")));

        let index = tree.index("cs.LG").unwrap();
        tree.toggle_favorite(index);
        tree.toggle_follow(index);

        assert!(tree.follows("cs.LG"));
        assert!(!tree.follows("stat.ML"));
        assert!(tree.is_favorite(index));
    }

    #[test]
    fn restarring_a_secondary_category_retains_the_original_subscription() {
        let mut tree = SubjectTree::default();
        tree.favorites.toggle(Change::Follow("stat.ML"));
        tree.native_route = Some(Route::Arxiv(Some("stat.ML")));
        let index = tree.index("stat.ML").unwrap();

        tree.toggle_favorite(index);
        tree.toggle_favorite(index);
        assert!(!tree.is_favorite(index));

        tree.toggle_favorite(index);
        assert_eq!(tree.followed_codes().collect::<Vec<_>>(), ["stat.ML"]);
    }

    #[test]
    fn changing_the_filter_in_favorites_focuses_the_match_in_all() {
        let mut tree = SubjectTree::default();
        tree.reveal_subject(tree.index("cs.AI").unwrap());
        tree.toggle_favorite(tree.index("cs.LG").unwrap());

        tree.show_list(CategoryList::Favorites);
        tree.set_filter("stat.ML".into());
        tree.show_list(CategoryList::All);

        let chosen = tree.handle_key(KeyCode::Enter).unwrap();
        assert_eq!(
            tree.requested_route(chosen),
            Some(Route::Arxiv(Some("stat.ML")))
        );
    }

    #[test]
    fn exact_native_filters_override_prior_selections_in_favorites() {
        let mut tree = SubjectTree::default();
        for code in ["cs.LG", "cs.AR"] {
            tree.toggle_favorite(tree.index(code).unwrap());
        }
        tree.show_list(CategoryList::Favorites);
        tree.native_route = Some(Route::Arxiv(Some("cs.LG")));

        tree.set_filter("stat.ML".into());
        let learning = tree.cursor.unwrap();
        assert_eq!(
            tree.requested_route(learning),
            Some(Route::Arxiv(Some("stat.ML")))
        );

        tree.set_filter("subfield:1708".into());
        let hardware = tree.cursor.unwrap();
        let filter = crate::discovery::OpenAlexFilter::Subfield("1708");
        assert_eq!(
            tree.requested_route(hardware),
            Some(Route::OpenAlex(Some(filter)))
        );
    }
}
