use std::collections::HashSet;

use crossterm::event::KeyCode;

use crate::taxonomy::{Kind, Node, Taxonomy};

pub(super) enum TreeAction {
    Stay,
    Dashboard,
    Browse(usize),
}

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
            cursor: None,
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
        self.cursor = None;

        if !self.filter.is_empty() {
            self.cursor = self
                .visible(&self.filter)
                .into_iter()
                .find(|&index| self.node(index).kind == Kind::Subject);
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) -> TreeAction {
        match key {
            KeyCode::Up => {
                if self.cursor.is_none() {
                    return TreeAction::Dashboard;
                }

                self.move_cursor(false);
            }
            KeyCode::Down => self.move_cursor(true),
            KeyCode::Left => self.collapse_or_go_to_parent(),
            KeyCode::Right => {
                if let Some(index) = self.cursor
                    && self.node(index).kind != Kind::Subject
                {
                    self.expanded.insert(index);
                }
            }
            KeyCode::Enter => {
                if let Some(index) = self.cursor {
                    if self.node(index).kind == Kind::Subject {
                        return TreeAction::Browse(index);
                    }

                    if self.filter.is_empty() && !self.expanded.remove(&index) {
                        self.expanded.insert(index);
                    }
                } else {
                    self.move_cursor(true);
                }
            }
            _ => {}
        }

        TreeAction::Stay
    }

    fn move_cursor(&mut self, down: bool) {
        let visible = self.visible(&self.filter);
        let position = self
            .cursor
            .and_then(|index| visible.iter().position(|&row| row == index));

        self.cursor = match (position, down) {
            (None, true) => visible.first().copied(),
            (Some(position), true) => visible.get(position + 1).copied().or(self.cursor),
            (Some(position), false) => position.checked_sub(1).map(|previous| visible[previous]),
            (None, false) => None,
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
