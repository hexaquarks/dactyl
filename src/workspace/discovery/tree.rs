use std::{borrow::Cow, collections::HashSet, path::Path};

use crossterm::event::KeyCode;

use crate::taxonomy::{Kind, Node, Taxonomy};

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
    taxonomy: &'static Taxonomy,
    expanded: HashSet<usize>,
    favorites: Favorites,
    last_browsed_favorite: Option<usize>,
    all_cursor: Option<usize>,
    pub(super) list: CategoryList,
    pub(super) filter: String,
    pub(super) cursor: Option<usize>,
}

pub(super) struct Origin {
    expanded: HashSet<usize>,
    all_cursor: Option<usize>,
    list: CategoryList,
    filter: String,
    cursor: Option<usize>,
}

impl Default for SubjectTree {
    fn default() -> Self {
        Self {
            taxonomy: Taxonomy::bundled(),
            expanded: HashSet::new(),
            favorites: Favorites::default(),
            last_browsed_favorite: None,
            all_cursor: None,
            list: CategoryList::All,
            filter: String::new(),
            cursor: Some(0),
        }
    }
}

impl SubjectTree {
    pub(super) fn origin(&self) -> Origin {
        Origin {
            expanded: self.expanded.clone(),
            all_cursor: self.all_cursor,
            list: self.list,
            filter: self.filter.clone(),
            cursor: self.cursor,
        }
    }

    pub(super) fn restore(&mut self, origin: Origin) {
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

    pub(super) fn node(&self, index: usize) -> &Node {
        &self.taxonomy.nodes()[index]
    }

    pub(super) fn subject_label(&self, index: usize) -> Cow<'static, str> {
        self.taxonomy.subject_label(self.node(index).code)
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

        let candidates = if filter.trim().is_empty() {
            (0..self.taxonomy.nodes().len()).collect()
        } else {
            self.taxonomy.visible(&self.expanded, filter)
        };

        candidates
            .into_iter()
            .filter(|&index| self.is_favorite(index))
            .collect()
    }

    pub(super) fn favorite_codes(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.taxonomy
            .nodes()
            .iter()
            .enumerate()
            .filter(|(index, _)| self.is_favorite(*index))
            .map(|(_, node)| node.code)
    }

    pub(super) fn is_favorite(&self, index: usize) -> bool {
        let node = self.node(index);
        node.can_follow() && self.favorites.contains(node.code)
    }

    pub(super) fn remember_browsed_subject(&mut self, index: usize) {
        if self.is_favorite(index) {
            self.last_browsed_favorite = Some(index);
        }
    }

    pub(super) fn preferred_favorite(&self) -> Option<&'static str> {
        self.last_browsed_favorite
            .map(|index| self.node(index).code)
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
        let node = self.node(index);
        if !node.can_follow() {
            return;
        }

        let code = node.code;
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
        self.filter = filter.trim().to_owned();
        let visible = self.visible(&self.filter);

        if self.filter.is_empty() {
            self.cursor = self.cursor.and_then(|index| {
                std::iter::once(index)
                    .chain(self.taxonomy.ancestors(index))
                    .find(|ancestor| visible.contains(ancestor))
            });
        } else {
            self.cursor = visible
                .iter()
                .copied()
                .find(|&index| self.node(index).kind == Kind::Subject);
        }

        self.cursor = self.cursor.or_else(|| visible.first().copied());
    }

    pub(super) fn reveal_subject(&mut self, index: usize) {
        self.expanded.extend(self.taxonomy.ancestors(index));
        self.cursor = Some(index);
    }

    pub(super) fn toggle_branch(&mut self, index: usize) {
        if self.filter.is_empty() && !self.expanded.remove(&index) {
            self.expanded.insert(index);
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<usize> {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(false),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(true),
            KeyCode::Home => self.cursor = self.visible(&self.filter).first().copied(),
            KeyCode::End => self.cursor = self.visible(&self.filter).last().copied(),
            KeyCode::Left | KeyCode::Char('h') if self.list == CategoryList::All => {
                self.collapse_or_go_to_parent();
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(index) = self.cursor
                    && self.node(index).kind != Kind::Subject
                {
                    self.expanded.insert(index);
                }
            }
            KeyCode::Enter => {
                let index = self.cursor?;
                if self.node(index).kind == Kind::Subject || self.node(index).is_openalex() {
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

        if self.filter.is_empty() && self.expanded.remove(&index) {
            return;
        }

        self.cursor = self.node(index).parent;
    }
}
