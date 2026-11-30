use std::collections::HashSet;

use crossterm::event::KeyCode;

use crate::taxonomy::{Kind, Node, Taxonomy};

pub(super) struct SubjectTree {
    taxonomy: Taxonomy,
    expanded: HashSet<usize>,
    pub(super) filter: String,
    pub(super) cursor: Option<usize>,
}

impl Default for SubjectTree {
    fn default() -> Self {
        Self {
            taxonomy: Taxonomy::official(),
            expanded: HashSet::new(),
            filter: String::new(),
            cursor: Some(0),
        }
    }
}

impl SubjectTree {
    pub(super) fn node(&self, index: usize) -> &Node {
        &self.taxonomy.nodes()[index]
    }

    pub(super) fn depth(&self, index: usize) -> usize {
        self.taxonomy.ancestors(index).count()
    }

    pub(super) fn is_expanded(&self, index: usize) -> bool {
        self.expanded.contains(&index)
    }

    pub(super) fn visible(&self, filter: &str) -> Vec<usize> {
        self.taxonomy.visible(&self.expanded, filter)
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

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<usize> {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(false),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(true),
            KeyCode::Home => self.cursor = self.visible(&self.filter).first().copied(),
            KeyCode::End => self.cursor = self.visible(&self.filter).last().copied(),
            KeyCode::Left | KeyCode::Char('h') => self.collapse_or_go_to_parent(),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(index) = self.cursor
                    && self.node(index).kind != Kind::Subject
                {
                    self.expanded.insert(index);
                }
            }
            KeyCode::Enter => {
                let index = self.cursor?;
                if self.node(index).kind == Kind::Subject {
                    // The chosen subject stays reachable after clearing a filter.
                    self.expanded.extend(self.taxonomy.ancestors(index));
                    return Some(index);
                }

                if self.filter.is_empty() && !self.expanded.remove(&index) {
                    self.expanded.insert(index);
                }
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
