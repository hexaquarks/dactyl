use std::{borrow::Cow, collections::HashSet, path::Path};

use crossterm::event::KeyCode;

use crate::{
    discovery::{Feed, Route},
    taxonomy::{BrowseNode, BrowseTree, Kind, Taxonomy},
};

use super::favorites::Favorites;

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

        // Following can change while this visit is suspended.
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

        if !filter.trim().is_empty() {
            return self
                .taxonomy
                .visible(&self.expanded, filter)
                .into_iter()
                .filter(|&index| self.is_favorite(index))
                .collect();
        }

        let mut seen = HashSet::new();
        self.favorite_codes()
            .filter_map(|code| self.index(code))
            .filter(|index| seen.insert(*index))
            .collect()
    }

    // Following keeps the original arXiv codes and order, including cross-lists.
    pub(super) fn favorite_codes(&self) -> impl Iterator<Item = &'static str> + '_ {
        Taxonomy::bundled()
            .nodes()
            .iter()
            .filter(|node| node.kind == Kind::Subject && self.favorites.contains(node.code))
            .map(|node| node.code)
    }

    pub(super) fn follows(&self, code: &str) -> bool {
        self.favorites.contains(code)
    }

    fn native_category(&self, index: usize) -> Option<&'static str> {
        let node = self.node(index);
        let route = node.native_route(&self.filter).or(self.native_route);
        match route {
            Some(Route::Arxiv(Some(code))) if node.arxiv.contains(&code) => Some(code),
            _ => None,
        }
    }

    fn followed_code(&self, index: usize) -> Option<&'static str> {
        if let Some(code) = self.native_category(index)
            && self.follows(code)
        {
            return Some(code);
        }

        self.node(index)
            .arxiv
            .iter()
            .copied()
            .find(|code| self.follows(code))
    }

    pub(super) fn requested_route(&self, index: usize) -> Option<Route> {
        if let Some(route) = self.node(index).native_route(&self.filter) {
            return Some(route);
        }

        if self.list == CategoryList::Favorites {
            return self
                .followed_code(index)
                .map(|code| Route::Arxiv(Some(code)));
        }

        None
    }

    pub(super) fn is_favorite(&self, index: usize) -> bool {
        self.node(index).arxiv.iter().any(|code| self.follows(code))
    }

    pub(super) fn remember_browsed_subject(&mut self, index: usize) {
        if let Some(code) = self.followed_code(index) {
            self.last_browsed_favorite = Some(code);
        }
    }

    pub(super) fn preferred_favorite(&self) -> Option<&'static str> {
        self.last_browsed_favorite
            .or_else(|| self.favorite_codes().next())
    }

    pub(super) fn favorites_error(&self) -> Option<&'static str> {
        self.favorites.error
    }

    pub(super) fn take_follow_change(&mut self) -> Option<String> {
        self.favorites.changes.pop_front()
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
            self.cursor = visible.first().copied();
        }
    }

    pub(super) fn toggle_favorite(&mut self, index: usize) {
        let Some(Route::Arxiv(Some(default))) = self.node(index).route(Feed::Recent) else {
            return;
        };

        let code = self
            .followed_code(index)
            .or_else(|| self.native_category(index))
            .unwrap_or(default);
        self.update_favorites(|favorites| favorites.toggle(code));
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
            .is_some_and(|code| !self.follows(code))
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
        self.filter = filter.trim().to_owned();
        let visible = self.visible(&self.filter);

        if self.filter.is_empty() {
            self.cursor = self.cursor.and_then(|index| {
                std::iter::once(index)
                    .chain(self.taxonomy.ancestors(index))
                    .find(|ancestor| visible.contains(ancestor))
            });
        } else {
            self.cursor = visible.first().copied();
        }

        self.cursor = self.cursor.or_else(|| visible.first().copied());
    }

    pub(super) fn reveal_subject(&mut self, index: usize) {
        self.expanded.extend(self.taxonomy.ancestors(index));
        self.cursor = if self.filter.is_empty() && self.node(index).folded() {
            self.node(index).parent
        } else {
            Some(index)
        };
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
                    // The chosen subject stays reachable after clearing a filter.
                    self.reveal_subject(index);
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
    fn removing_a_cross_listed_star_respects_the_active_subscription() {
        let mut tree = SubjectTree::default();
        tree.favorites.toggle("cs.LG");
        tree.favorites.toggle("stat.ML");
        tree.native_route = Some(Route::Arxiv(Some("stat.ML")));

        let index = tree.index("cs.LG").unwrap();
        tree.toggle_favorite(index);

        assert!(tree.follows("cs.LG"));
        assert!(!tree.follows("stat.ML"));
        assert!(tree.is_favorite(index));
    }

    #[test]
    fn restarring_a_secondary_category_retains_the_original_subscription() {
        let mut tree = SubjectTree::default();
        tree.favorites.toggle("stat.ML");
        tree.native_route = Some(Route::Arxiv(Some("stat.ML")));
        let index = tree.index("stat.ML").unwrap();

        tree.toggle_favorite(index);
        assert!(!tree.is_favorite(index));

        tree.toggle_favorite(index);
        assert_eq!(tree.favorite_codes().collect::<Vec<_>>(), ["stat.ML"]);
    }

    #[test]
    fn exact_native_filters_override_prior_selections_in_favorites() {
        let mut tree = SubjectTree::default();
        for code in ["cs.LG", "stat.ML", "cs.AR"] {
            tree.favorites.toggle(code);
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
