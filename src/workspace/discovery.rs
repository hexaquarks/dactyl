mod cache;
pub(super) mod favorites;
mod findings_view;
mod form;
mod mouse;
mod paging;
pub(super) mod preview;
#[cfg(test)]
mod recovery_tests;
mod tree;
pub(super) mod view;

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::Instant,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use time::OffsetDateTime;

use crate::{
    assistant::Findings,
    discovery::{
        Completion, DiscoveryError, Feed, FeedResults, PublicationWindow, Query, Request, Route,
    },
    paper::{Paper, PaperId},
    scrollbar::{ListPosition, ListScroll, Scroll, clamp_selection},
};

use self::{
    mouse::Target,
    paging::Fetch,
    tree::{CategoryList, SubjectTree},
};

use super::keybindings::ABSTRACT_KEY;

const DEFAULT_BROWSE_SUBJECT: &str = "cs.AI";

#[derive(Default)]
pub(super) struct Discovery {
    scope: Option<&'static str>,
    hidden_scopes: VecDeque<Origin>,
    tree: SubjectTree,
    pub(super) subject_width: Option<u16>,
    pane: Pane,
    subject: Option<usize>,
    manually_chosen_unstarred_subject: bool,
    text: String,
    input: Option<Input>,
    unfiltered_all: Option<TreePosition>,
    feed: Feed,
    publication_window: PublicationWindow,
    active_query: Option<Query>,
    generation: u64,
    update: Option<Request>,
    pending: Option<Fetch>,
    cache: cache::Cache,
    results: Results,
    paging: paging::Paging,
    result_cursor: usize,
    abstract_scroll: Cell<Option<u16>>,
    findings: Option<Findings>,
    hits: RefCell<mouse::HitAreas>,
    pub(super) preview: RefCell<preview::Preview>,
}

pub(super) enum Action {
    Dismiss,
    OpenPaper(Paper),
    RequestFindings(Paper),
}

pub(super) struct Origin {
    scope: Option<&'static str>,
    tree: tree::Origin,
    pane: Pane,
    subject_id: Option<&'static str>,
    manually_chosen_unstarred_subject: bool,
    text: String,
    input: Option<Input>,
    unfiltered_all: Option<TreePosition>,
    feed: Feed,
    publication_window: PublicationWindow,
    query: Option<Query>,
    awaiting_initial: bool,
    results: Results,
    paging: paging::Paging,
    selected: Option<PaperId>,
    categories_top: ListPosition,
    papers_top: ListPosition,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Pane {
    #[default]
    Categories,
    Papers,
}

impl Pane {
    fn other(self) -> Self {
        match self {
            Self::Categories => Self::Papers,
            Self::Papers => Self::Categories,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Categories => "Subjects",
            Self::Papers => "Papers",
        }
    }
}

#[derive(Clone, Copy)]
struct TreePosition {
    cursor: Option<usize>,
    top: ListPosition,
}

#[derive(Clone)]
enum Input {
    Filter {
        draft: String,
        original_top: ListPosition,
    },
    Search(String),
}

#[derive(Clone, Default)]
enum Results {
    #[default]
    Idle,
    Loading,
    Loaded {
        papers: Arc<[Paper]>,
        announcements: bool,
    },
    ScoresUnavailable,
    NoRankedMatches,
    Failed(String),
}

impl Discovery {
    pub(super) fn origin(&self) -> Origin {
        let hits = self.hits.borrow();

        Origin {
            scope: self.scope,
            tree: self.tree.origin(),
            pane: self.pane,
            subject_id: self.subject.map(|index| self.tree.node(index).id),
            manually_chosen_unstarred_subject: self.manually_chosen_unstarred_subject,
            text: self.text.clone(),
            input: self.input.clone(),
            unfiltered_all: self.unfiltered_all,
            feed: self.feed,
            publication_window: self.publication_window,
            query: self.active_query.clone(),
            awaiting_initial: matches!(self.pending, Some(Fetch::Initial)),
            results: self.results.clone(),
            paging: self.paging.clone(),
            selected: self.selected_paper().map(|paper| paper.id.clone()),
            categories_top: hits.categories.scroll.position(),
            papers_top: hits.papers.scroll.position(),
        }
    }

    pub(super) fn restore(&mut self, origin: Origin) {
        if self.scope != origin.scope {
            self.swap_scope(origin.scope);
        }
        self.restore_scope(origin);
    }

    fn restore_scope(&mut self, origin: Origin) {
        // A PDF visit can finish an outstanding page while Browse is hidden.
        let keep_pages = self.scope == origin.scope
            && self.active_query == origin.query
            && matches!(self.results, Results::Loaded { .. });

        self.scope = origin.scope;
        self.tree.restore(origin.tree);
        self.pane = origin.pane;
        self.subject = origin.subject_id.and_then(|id| self.tree.index(id));
        self.manually_chosen_unstarred_subject = origin.manually_chosen_unstarred_subject;
        self.text = origin.text;
        self.input = origin.input;
        self.unfiltered_all = origin.unfiltered_all;
        self.feed = origin.feed;
        self.publication_window = origin.publication_window;
        self.active_query = origin.query;
        self.abstract_scroll.set(None);
        self.clear_findings();

        let mut papers_top = origin.papers_top;
        if keep_pages {
            if let (Results::Loaded { papers: old, .. }, Results::Loaded { papers, .. }) =
                (&origin.results, &self.results)
                && let Some(anchor) = old.get(papers_top.record)
                && let Some(index) = papers.iter().position(|paper| paper.id == anchor.id)
            {
                papers_top.record = index;
            }
        } else {
            if self.pending.is_some() {
                self.request(None);
            }

            self.paging = origin.paging;
            self.results = origin.results;
        }

        self.result_cursor = match (&self.results, origin.selected) {
            (Results::Loaded { papers, .. }, Some(selected)) => papers
                .iter()
                .position(|paper| paper.id == selected)
                .unwrap_or_default(),
            _ => 0,
        };

        let mut hits = mouse::HitAreas::default();
        hits.categories.scroll = ListScroll::at(origin.categories_top);
        hits.papers.scroll = ListScroll::at(papers_top);
        *self.hits.get_mut() = hits;

        if !matches!(self.results, Results::Loading) {
            self.resume_query();
        } else if self.has_more() {
            // An interrupted PDF retry must skip the candidates already checked.
            self.prefetch();
        } else if let Some(query) = self.active_query.clone() {
            // Only a still-unanswered primary can switch. A large history can
            // discard its rows while retaining the route that produced them.
            let fetch = if origin.awaiting_initial {
                Fetch::Initial
            } else {
                Fetch::Resume
            };

            self.request(Some((fetch, query)));
        }
    }

    pub(super) fn with_profile(library: &Path) -> Self {
        Self {
            tree: SubjectTree::with_profile(library),
            cache: cache::Cache::with_profile(library),
            ..Self::default()
        }
    }

    pub(super) fn followed_subjects(&self) -> Vec<&'static str> {
        self.tree.followed_codes().collect()
    }

    pub(super) fn take_follow_change(&mut self) -> Option<String> {
        let code = self.tree.take_follow_change()?;
        if !self.tree.follows(&code) {
            self.cache.forget_favorite(&code);
        }
        Some(code)
    }

    pub(super) fn show_inbox_subjects(&mut self) {
        self.show_category_list(CategoryList::All);
    }

    pub(super) fn focus_papers(&mut self) {
        self.pane = Pane::Papers;
    }

    pub(super) fn close_details(&mut self) {
        self.abstract_scroll.set(None);
        self.clear_findings();
    }

    pub(super) fn open_scope(&mut self, scope: Option<&'static str>) {
        self.select_scope(scope);
        if let Some(code) = scope {
            self.open_recent_subject(code);
        } else {
            self.resume_query();
        }
    }

    pub(super) fn open_general(&mut self, use_default_subject: bool) {
        self.select_scope(None);
        self.resume_query();

        // Keep explicit searches, drafts, and other subjects the user chose to browse.
        if self.input.is_some()
            || !self.text.is_empty()
            || !self.tree.filter.is_empty()
            || self.feed != Feed::default()
            || self.publication_window != PublicationWindow::default()
            || (self.subject.is_some() && self.manually_chosen_unstarred_subject)
        {
            return;
        }

        let subject = self
            .tree
            .preferred_favorite()
            .or(use_default_subject.then_some(DEFAULT_BROWSE_SUBJECT));
        if let Some(code) = subject
            && self.subject_code() != Some(code)
        {
            self.open_recent_subject(code);
        }
    }

    fn open_recent_subject(&mut self, code: &'static str) {
        let Some(index) = self.tree.index(code) else {
            return;
        };

        self.input = None;
        self.unfiltered_all = None;
        self.tree.filter.clear();
        self.tree.show_list(CategoryList::All);
        self.tree.reveal_subject(index);
        self.hits.get_mut().categories.scroll.reveal_selection();

        self.text.clear();
        self.feed = Feed::default();
        self.publication_window = PublicationWindow::default();

        // A historical cross-list can differ from the catalog's preferred filter.
        let native = self.tree.node(index).native_route(code);
        self.choose_subject(index, native);
        self.manually_chosen_unstarred_subject = false;
    }

    fn swap_scope(&mut self, scope: Option<&'static str>) -> Option<Origin> {
        let index = self
            .hidden_scopes
            .iter()
            .position(|entry| entry.scope == scope);
        let previous = index.and_then(|index| self.hidden_scopes.remove(index));

        self.remember_query();
        let mut origin = self.origin();
        if let Results::Loaded { papers, .. } = &origin.results
            && papers.len() > cache::MAX_CACHED_PAPERS
        {
            origin.results = Results::Loading;
            origin.paging = paging::Paging::default();
        }
        self.hidden_scopes.push_front(origin);
        self.hidden_scopes.truncate(cache::MAX_QUERIES);
        previous
    }

    fn select_scope(&mut self, scope: Option<&'static str>) {
        if self.scope == scope {
            return;
        }

        if let Some(origin) = self.swap_scope(scope) {
            self.restore_scope(origin);
            return;
        }

        let mut initial = Self::default().origin();
        initial.scope = scope;
        self.restore_scope(initial);
    }

    fn draft_mut(&mut self) -> Option<&mut String> {
        match self.input.as_mut()? {
            Input::Filter { draft, .. } | Input::Search(draft) => Some(draft),
        }
    }

    pub(super) fn handle_paste(&mut self, text: &str) -> bool {
        let Some(draft) = self.draft_mut() else {
            return false;
        };

        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            if character == '\r' {
                characters.next_if_eq(&'\n');
            }

            if character.is_whitespace() {
                draft.push(' ');
            } else if !character.is_control() {
                draft.push(character);
            }
        }

        true
    }

    fn handle_input(&mut self, key: KeyEvent) -> bool {
        let Some(draft) = self.draft_mut() else {
            return false;
        };

        match (key.code, key.modifiers) {
            (KeyCode::Enter, _) => self.apply_input(),
            (KeyCode::Esc, _) => {
                if let Some(Input::Filter { original_top, .. }) = self.input.take() {
                    self.hits.get_mut().categories.scroll = ListScroll::at(original_top);
                }
            }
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
            Some(Input::Filter {
                draft,
                original_top,
            }) => {
                self.apply_filter(draft, original_top);
            }
            Some(Input::Search(text)) => {
                self.text = text.trim().to_owned();
                self.pane = Pane::Papers;
                self.queue_query(false);
            }
            None => {}
        }
    }

    fn apply_filter(&mut self, draft: String, original_top: ListPosition) {
        self.pane = Pane::Categories;
        self.remember_unfiltered_tree(original_top);
        self.tree.set_filter(draft);
        self.restore_category_scroll();
    }

    fn remember_unfiltered_tree(&mut self, top: ListPosition) {
        if self.tree.list == CategoryList::All && self.tree.filter.is_empty() {
            self.unfiltered_all = Some(TreePosition {
                cursor: self.tree.cursor,
                top,
            });
        }
    }

    fn restore_category_scroll(&mut self) {
        let scroll = &mut self.hits.get_mut().categories.scroll;
        *scroll = ListScroll::default();

        // A filter can be changed or cleared in Favorites before returning to All.
        if self.tree.list == CategoryList::All
            && self.tree.filter.is_empty()
            && let Some(saved) = self.unfiltered_all.take()
        {
            self.tree.cursor = saved.cursor;
            *scroll = ListScroll::at(saved.top);
        }
    }

    fn visible_pane(&self) -> Pane {
        match self.input {
            Some(Input::Filter { .. }) => Pane::Categories,
            Some(Input::Search(_)) => Pane::Papers,
            None => self.pane,
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        self.cancel_drag();
        if self.handle_abstract_key(key) || self.handle_input(key) {
            return None;
        }

        match (key.code, key.modifiers) {
            (KeyCode::Tab, KeyModifiers::NONE | KeyModifiers::SHIFT) | (KeyCode::BackTab, _) => {
                self.pane = self.pane.other();
            }
            (KeyCode::Char('v'), _) if key.kind == KeyEventKind::Repeat => {}
            (KeyCode::Char('i'), _) if key.kind != KeyEventKind::Press => {}
            (KeyCode::Char('s' | 'w'), _)
                if self.pane == Pane::Categories && key.kind == KeyEventKind::Repeat => {}
            (code, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                return self.handle_picker_key(code);
            }
            _ => {}
        }

        None
    }

    pub(super) fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        screen: Rect,
    ) -> (bool, Option<Action>) {
        if self.hits.get_mut().scroll_findings(mouse, screen) {
            return (true, None);
        }
        if self.hits.get_mut().scroll_preview_abstract(mouse, screen) {
            return (true, None);
        }
        if let Some(pane) = self.hits.get_mut().wheel(mouse, screen) {
            if pane == Pane::Papers {
                let panel = &self.hits.get_mut().papers;
                let end = panel.scroll.visible_end(panel.items.len());
                self.approach_end(end);
            }

            return (true, None);
        }

        if self.input.is_none()
            && let Some((pane, scroll)) = self.hits.get_mut().scrollbar(mouse, screen)
        {
            self.pane = pane;
            if let Scroll::To(window) = scroll {
                match pane {
                    Pane::Categories => {
                        let items = &self.hits.get_mut().categories.items;
                        let selected = items
                            .iter()
                            .position(|&index| Some(index) == self.tree.cursor);
                        let index = clamp_selection(selected.unwrap_or(window.start), &window);
                        self.tree.cursor = items.get(index).copied();
                    }
                    Pane::Papers => {
                        self.result_cursor = clamp_selection(self.result_cursor, &window);
                        self.approach_end(window.end);
                    }
                }
            }
            return (true, None);
        }

        let Some(target) = self.hits.get_mut().target(mouse, screen) else {
            return (false, None);
        };

        let direction = if mouse.kind == MouseEventKind::ScrollUp {
            KeyCode::Up
        } else {
            KeyCode::Down
        };

        let action = match target {
            Target::Abstract => {
                self.handle_abstract_key(KeyEvent::new(direction, KeyModifiers::NONE));
                None
            }
            _ if self.input.is_some() => None,
            Target::TogglePane => {
                self.focus_clicked_pane(self.pane.other());
                None
            }
            Target::Focus(pane) => {
                self.focus_clicked_pane(pane);
                None
            }
            Target::Feed => {
                self.cycle_feed();
                None
            }
            Target::Date => self.handle_picker_key(KeyCode::Char('d')),
            Target::ClearQuery => self.handle_picker_key(KeyCode::Char('x')),
            Target::CategoryList(list) => {
                if self.pane != Pane::Categories && list == self.tree.list {
                    self.focus_clicked_pane(Pane::Categories);
                } else {
                    self.show_category_list(list);
                }
                None
            }
            Target::Branch(index) => {
                self.pane = Pane::Categories;
                self.tree.cursor = Some(index);
                self.tree.toggle_branch(index);
                None
            }
            Target::OpenPreview => self.handle_results_key(KeyCode::Enter),
            Target::Star(index) => {
                self.tree.toggle_favorite(index);
                if self.pane != Pane::Categories {
                    self.focus_clicked_pane(Pane::Categories);
                }
                None
            }
            Target::Field(pane) => {
                self.begin_input(pane);
                None
            }
            Target::Choice(Pane::Categories, index) => {
                self.pane = Pane::Categories;
                self.tree.cursor = Some(index);
                self.hits.get_mut().categories.scroll.reveal_selection();
                self.handle_picker_key(KeyCode::Enter)
            }
            Target::Choice(Pane::Papers, index) => {
                self.pane = Pane::Papers;
                if index == self.result_cursor {
                    return (true, self.handle_results_key(KeyCode::Enter));
                }

                self.result_cursor = index;
                self.approach_end(index + 1);
                None
            }
        };

        (true, action)
    }

    fn focus_clicked_pane(&mut self, pane: Pane) {
        self.pane = pane;

        // Wheel scrolling can leave the next keyboard target offscreen.
        let hits = self.hits.get_mut();
        match pane {
            Pane::Categories => hits.categories.scroll.reveal_selection(),
            Pane::Papers => hits.papers.scroll.reveal_selection(),
        }
    }

    fn subject_for_star(&self) -> Option<usize> {
        if self.pane == Pane::Categories {
            self.tree.cursor
        } else {
            None
        }
    }

    fn route(&self, feed: Feed) -> Route {
        match self.subject {
            Some(index) => {
                let node = self.tree.node(index);
                self.tree
                    .native_route
                    .or_else(|| node.route(feed))
                    .or_else(|| node.route(Feed::Recent))
                    .expect("selected subjects support Recent")
            }
            None => Route::global(feed),
        }
    }

    fn cycle_feed(&mut self) {
        let next = self.feed.next();
        self.feed = if self.route(next).provider().supports(next) {
            next
        } else {
            Feed::Recent
        };

        self.pane = Pane::Papers;
        self.queue_query(false);
    }

    fn show_category_list(&mut self, list: CategoryList) {
        self.pane = Pane::Categories;
        if list == self.tree.list {
            return;
        }

        let top = self.hits.get_mut().categories.scroll.position();
        self.remember_unfiltered_tree(top);
        self.tree.show_list(list);
        self.restore_category_scroll();
    }

    pub(super) fn resize_subjects(&mut self, columns: i32) -> bool {
        let Some(split) = self.hits.get_mut().subject_split else {
            return false;
        };

        self.subject_width = Some(split.moved(columns));
        true
    }

    pub(super) fn drag_subjects(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        self.hits
            .get_mut()
            .drag_subjects(mouse, screen, &mut self.subject_width)
    }

    pub(super) fn cancel_drag(&mut self) {
        self.hits.get_mut().cancel_drag();
    }

    fn begin_input(&mut self, pane: Pane) {
        self.clear_findings();
        self.input = Some(match pane {
            Pane::Categories => Input::Filter {
                draft: self.tree.filter.clone(),
                original_top: self.hits.get_mut().categories.scroll.position(),
            },
            Pane::Papers => Input::Search(self.text.clone()),
        });
    }

    fn handle_abstract_key(&mut self, key: KeyEvent) -> bool {
        let scroll = self.abstract_scroll.get_mut();
        let Some(offset) = scroll else {
            return false;
        };

        let hits = self.hits.get_mut();
        let page_rows = hits.abstract_body.height;
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => *scroll = None,
            (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
                *offset = offset.saturating_sub(1)
            }
            (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
                *offset = offset.saturating_add(1).min(hits.abstract_scroll_limit)
            }
            (KeyCode::PageUp, KeyModifiers::NONE) => *offset = offset.saturating_sub(page_rows),
            (KeyCode::PageDown, KeyModifiers::NONE) => *offset = offset.saturating_add(page_rows),
            _ => {}
        }

        true
    }

    fn handle_picker_key(&mut self, key: KeyCode) -> Option<Action> {
        match key {
            KeyCode::Esc if self.findings.is_some() => self.dismiss_findings(),
            KeyCode::Esc if self.pane == Pane::Categories && !self.tree.filter.is_empty() => {
                self.apply_filter(String::new(), ListPosition::default());
            }
            KeyCode::Esc => return Some(Action::Dismiss),
            KeyCode::Char('/') => self.begin_input(Pane::Papers),
            KeyCode::Char('f') => self.begin_input(Pane::Categories),
            KeyCode::Char('v') => self.show_category_list(self.tree.list.other()),
            KeyCode::Char('w') => {
                if let Some(index) = self.subject_for_star() {
                    self.tree.toggle_follow(index);
                }
            }
            KeyCode::Char('s') => {
                if let Some(index) = self.subject_for_star() {
                    self.tree.toggle_favorite(index);
                } else {
                    self.cycle_feed();
                }
            }
            KeyCode::Char('d') => {
                self.publication_window = self.publication_window.next();
                self.pane = Pane::Papers;
                self.queue_query(false);
            }
            KeyCode::Char('g') => {
                self.subject = None;
                self.tree.native_route = None;
                self.pane = Pane::Papers;
                self.queue_query(false);
            }
            KeyCode::Char('x') => {
                self.text.clear();
                self.queue_query(false);
            }
            KeyCode::Char('r') if self.can_retry() => {
                self.pane = Pane::Papers;
                if self.has_more() {
                    self.retry_page();
                } else {
                    self.queue_query(true);
                }
            }
            KeyCode::PageUp | KeyCode::PageDown if self.pane == Pane::Categories => {
                self.page_categories(key == KeyCode::PageDown);
            }
            _ if self.pane == Pane::Categories => {
                if matches!(
                    key,
                    KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::Home
                        | KeyCode::End
                        | KeyCode::Left
                        | KeyCode::Right
                        | KeyCode::Enter
                        | KeyCode::Char('h' | 'j' | 'k' | 'l')
                ) {
                    self.hits.get_mut().categories.scroll.reveal_selection();
                }
                if let Some(index) = self.tree.handle_key(key) {
                    let native = self.tree.requested_route(index);
                    self.choose_subject(index, native);
                }
            }
            _ => return self.handle_results_key(key),
        }

        None
    }

    fn choose_subject(&mut self, index: usize, native: Option<Route>) {
        self.tree.native_route = native;
        self.tree.remember_browsed_subject(index);
        self.subject = Some(index);

        self.manually_chosen_unstarred_subject = !self.tree.is_favorite(index);

        if !self.route(self.feed).provider().supports(self.feed) {
            self.feed = Feed::Recent;
        }

        self.pane = Pane::Papers;
        self.queue_query(false);
    }

    fn page_categories(&mut self, forward: bool) {
        let categories = &mut self.hits.get_mut().categories;
        let selected = categories
            .items
            .iter()
            .position(|&index| Some(index) == self.tree.cursor)
            .unwrap_or_default();

        if let Some(next) = categories.scroll.page(selected, forward) {
            self.tree.cursor = categories.items.get(next).copied();
        }
    }

    fn handle_results_key(&mut self, key: KeyCode) -> Option<Action> {
        let Results::Loaded { papers, .. } = &self.results else {
            return None;
        };
        if matches!(
            key,
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End | KeyCode::Char('j' | 'k')
        ) {
            self.hits.get_mut().papers.scroll.reveal_selection();
        }

        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                self.result_cursor = self.result_cursor.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.result_cursor = (self.result_cursor + 1).min(papers.len().saturating_sub(1));
            }
            KeyCode::Home => self.result_cursor = 0,
            KeyCode::End => self.result_cursor = papers.len().saturating_sub(1),
            KeyCode::Char(ABSTRACT_KEY) if self.selected_paper().is_some() => {
                self.clear_findings();
                self.abstract_scroll.set(Some(0));
            }
            KeyCode::Char('i') => return self.request_findings(),
            KeyCode::PageUp | KeyCode::PageDown if self.findings.is_some() => {
                self.hits.get_mut().findings.page(key == KeyCode::PageDown);
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let scroll = &mut self.hits.get_mut().papers.scroll;
                if let Some(next) = scroll.page(self.result_cursor, key == KeyCode::PageDown) {
                    self.result_cursor = next;
                }
            }
            KeyCode::Enter => return self.selected_paper().cloned().map(Action::OpenPaper),
            _ => {}
        }

        if matches!(
            key,
            KeyCode::Down | KeyCode::Up | KeyCode::Char('j' | 'k') | KeyCode::Home | KeyCode::End
        ) || (matches!(key, KeyCode::PageUp | KeyCode::PageDown) && self.findings.is_none())
        {
            self.approach_end(self.result_cursor + 1);
        }

        None
    }

    fn subject_code(&self) -> Option<&'static str> {
        self.subject
            .map(|index| self.tree.node(index).scope_code(self.tree.native_route))
    }

    fn queue_query(&mut self, retry: bool) {
        let query = Query::for_feed(
            self.route(self.feed),
            &self.text,
            self.feed,
            self.publication_window,
            OffsetDateTime::now_utc().date(),
        );

        let same_selection = match (&self.active_query, &query) {
            (Some(active), Some(selection)) => active.matches_selection(selection),
            (None, None) => true,
            _ => false,
        };

        if !retry && same_selection {
            self.resume_query();
            return;
        }

        self.remember_query();
        self.clear_findings();
        if self.pending.is_some() {
            self.request(None);
        }

        self.paging = paging::Paging::default();
        self.active_query = query.clone();
        self.results = if query.is_some() {
            Results::Loading
        } else {
            Results::Idle
        };
        self.result_cursor = 0;
        self.hits.get_mut().papers.choices.clear();
        self.hits.get_mut().preview_bounds = Rect::default();
        self.hits.get_mut().papers.scroll = ListScroll::default();

        if !retry
            && let Some(query) = &query
            && self.restore_query(query)
        {
            return;
        }

        self.request(query.map(|query| (Fetch::Initial, query)));
    }

    pub(super) fn take_update(&mut self) -> Option<Request> {
        let mut request = self.update.take()?;
        if let Some(query) = &mut request.query
            && query.route().provider().verifies_pdfs()
        {
            query.verification_target = self.begin_verification();
        }
        Some(request)
    }

    pub(super) fn finish(&mut self, completion: Completion) -> bool {
        if completion.generation != self.generation {
            return false;
        }

        match self.pending.take() {
            None => return false,
            Some(Fetch::Next) => {
                let changed =
                    self.finish_page(completion.result.map_err(DiscoveryError::into_message));
                // Even a timeout or an empty page removes the visible tail loader.
                return changed || self.pending.is_none();
            }
            Some(Fetch::Refresh) => {
                match completion.result {
                    Ok(FeedResults::Papers(page)) => self.refresh_page(page, false),
                    Ok(FeedResults::LastPage(page)) => self.refresh_page(page, true),
                    _ => {
                        self.prefetch();
                        return false;
                    }
                }
                return true;
            }
            Some(Fetch::Initial) => {
                if matches!(completion.result, Err(DiscoveryError::Unavailable(_)))
                    && let Some(query) = &mut self.active_query
                    && query.recover()
                {
                    let alternate = query.clone();
                    self.request(Some((Fetch::Resume, alternate)));
                    return true;
                }
            }
            Some(Fetch::Resume) => {}
        }

        self.results = match completion.result {
            Ok(FeedResults::Verified { next: None }) => Results::Loaded {
                papers: Arc::default(),
                announcements: false,
            },
            Ok(FeedResults::Skipped { next } | FeedResults::Verified { next }) => {
                self.finish_verification(next);
                return true;
            }
            Ok(FeedResults::Readable(paper)) => return self.add_readable(*paper),
            Ok(FeedResults::Papers(papers)) => {
                self.load_first_page(papers, false);
                return true;
            }
            Ok(FeedResults::LastPage(papers)) => {
                self.load_first_page(papers, true);
                return true;
            }
            Ok(FeedResults::Announcements(papers)) => Results::Loaded {
                papers: papers.into(),
                announcements: true,
            },
            Ok(FeedResults::ScoresUnavailable) => Results::ScoresUnavailable,
            Ok(FeedResults::NoRankedMatches) => Results::NoRankedMatches,
            Err(error) => Results::Failed(error.into_message()),
        };
        true
    }

    pub(super) fn selected_paper(&self) -> Option<&Paper> {
        match &self.results {
            Results::Loaded { papers, .. } => papers.get(self.result_cursor),
            _ => None,
        }
    }

    pub(super) fn paper_has_focus(&self) -> bool {
        self.pane == Pane::Papers && self.input.is_none()
    }

    pub(super) fn actions_available(&self) -> bool {
        self.paper_has_focus() && self.abstract_scroll.get().is_none()
    }

    fn request_findings(&self) -> Option<Action> {
        // Legacy terminals report held keys as presses. Keep the reply open until dismissed.
        if self.pane != Pane::Papers || self.findings.is_some() {
            return None;
        }

        self.selected_paper().cloned().map(Action::RequestFindings)
    }

    pub(super) fn findings_pending(&self) -> bool {
        self.findings.as_ref().is_some_and(Findings::is_pending)
    }

    fn dismiss_findings(&mut self) {
        if self.findings.as_mut().is_some_and(Findings::cancel) {
            self.hits.get_mut().findings = findings_view::Viewport::default();
        } else {
            self.clear_findings();
        }
    }

    pub(super) fn clear_findings(&mut self) {
        self.findings = None;
        self.hits.get_mut().findings = findings_view::Viewport::default();
    }

    pub(super) fn discard_mismatched_findings(&mut self) {
        if let Some(findings) = &self.findings
            && self
                .selected_paper()
                .is_none_or(|paper| paper.id != findings.paper_id)
        {
            self.clear_findings();
        }
    }

    pub(super) fn set_findings(&mut self, findings: Findings) {
        self.findings = Some(findings);
        self.hits.get_mut().findings = findings_view::Viewport::default();
    }

    pub(super) fn poll_findings(&mut self, now: Instant) -> bool {
        self.findings
            .as_mut()
            .is_some_and(|findings| findings.poll(now))
    }

    pub(super) fn poll_favorites(&mut self) -> bool {
        let changed = self.tree.poll_favorites();
        if changed {
            self.save_favorite();
        }
        changed
    }

    pub(super) fn page_error(&self) -> Option<&str> {
        self.paging.failure.as_deref()
    }

    fn can_retry(&self) -> bool {
        matches!(self.results, Results::Failed(_)) || self.paging.failure.is_some()
    }
}
