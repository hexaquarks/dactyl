mod tree;
pub(super) mod view;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    arxiv::{Completion, Query, Request},
    paper::Paper,
};

use self::tree::{SubjectTree, TreeAction};
use super::Focus;

#[derive(Default)]
pub(super) struct Discovery {
    tree: SubjectTree,
    subject: Option<usize>,
    text: String,
    input: Option<Input>,
    active_query: Option<Query>,
    generation: u64,
    update: Option<Request>,
    results: Results,
    result_cursor: usize,
}

pub(super) enum Action {
    ShowDashboard,
    OpenPaper(Paper),
}

enum Input {
    Filter(String),
    Search(String),
}

#[derive(Default)]
enum Results {
    #[default]
    Idle,
    Loading,
    Loaded(Vec<Paper>),
    Failed(String),
}

impl Discovery {
    pub(super) fn handle_input(&mut self, key: KeyEvent) -> bool {
        let Some(input) = &mut self.input else {
            return false;
        };

        let draft = match input {
            Input::Filter(draft) | Input::Search(draft) => draft,
        };

        match (key.code, key.modifiers) {
            (KeyCode::Enter, _) => self.apply_input(),
            (KeyCode::Esc, _) => self.input = None,
            (KeyCode::Backspace, _) => {
                draft.pop();
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => draft.clear(),
            (KeyCode::Char(character), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if !character.is_control() =>
            {
                draft.push(character);
            }
            _ => {}
        }

        true
    }

    fn apply_input(&mut self) {
        match self.input.take() {
            Some(Input::Filter(filter)) => self.tree.set_filter(filter),
            Some(Input::Search(text)) => {
                self.text = text.trim().to_owned();
                self.queue_query(false);
            }
            None => {}
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyCode, focus: &mut Focus) -> Option<Action> {
        match key {
            KeyCode::Char('/') => {
                self.input = Some(Input::Search(self.text.clone()));
                *focus = Focus::Content;
            }
            KeyCode::Char('f') => {
                self.input = Some(Input::Filter(self.tree.filter.clone()));
                *focus = Focus::Navigation;
            }
            KeyCode::Char('g') => {
                self.subject = None;
                self.queue_query(false);
            }
            KeyCode::Char('x') => {
                self.text.clear();
                self.queue_query(false);
            }
            KeyCode::Char('r') if self.can_retry() => self.queue_query(true),
            _ if *focus == Focus::Navigation => match self.tree.handle_key(key) {
                TreeAction::Dashboard => return Some(Action::ShowDashboard),
                TreeAction::Browse(index) => {
                    self.subject = Some(index);
                    self.queue_query(false);
                }
                TreeAction::Stay => {}
            },
            _ if *focus == Focus::Content => return self.handle_results_key(key),
            _ => {}
        }

        None
    }

    fn handle_results_key(&mut self, key: KeyCode) -> Option<Action> {
        let Results::Loaded(papers) = &self.results else {
            return None;
        };

        match key {
            KeyCode::Up => self.result_cursor = self.result_cursor.saturating_sub(1),
            KeyCode::Down if self.result_cursor + 1 < papers.len() => self.result_cursor += 1,
            KeyCode::Enter => return self.selected_paper().cloned().map(Action::OpenPaper),
            _ => {}
        }

        None
    }

    fn queue_query(&mut self, retry: bool) {
        let category = self.subject.map(|index| self.tree.node(index).code);
        let query = Query::new(category, &self.text);
        if !retry && self.active_query == query {
            return;
        }

        self.generation += 1;
        self.active_query = query.clone();
        self.results = if query.is_some() {
            Results::Loading
        } else {
            Results::Idle
        };
        self.result_cursor = 0;
        self.update = Some(Request {
            generation: self.generation,
            query,
        });
    }

    pub(super) fn take_update(&mut self) -> Option<Request> {
        self.update.take()
    }

    pub(super) fn finish(&mut self, completion: Completion) -> bool {
        if completion.generation != self.generation || !matches!(self.results, Results::Loading) {
            return false;
        }

        self.results = match completion.result {
            Ok(papers) => Results::Loaded(papers),
            Err(error) => Results::Failed(error),
        };
        true
    }

    pub(super) fn selected_paper(&self) -> Option<&Paper> {
        match &self.results {
            Results::Loaded(papers) => papers.get(self.result_cursor),
            _ => None,
        }
    }

    pub(super) fn can_retry(&self) -> bool {
        matches!(self.results, Results::Failed(_))
    }

    pub(super) fn is_editing(&self) -> bool {
        self.input.is_some()
    }
}
