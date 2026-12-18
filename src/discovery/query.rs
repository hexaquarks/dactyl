use time::{Date, OffsetDateTime};

use super::Route;

pub(crate) const MAX_RESULTS: usize = 25;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Feed {
    #[default]
    Recent,
    Popular,
    Hot,
}

impl Feed {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Recent => Self::Popular,
            Self::Popular => Self::Hot,
            Self::Hot => Self::Recent,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PublicationWindow {
    #[default]
    Any,
    Week,
    Month,
}

impl PublicationWindow {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Any => Self::Week,
            Self::Week => Self::Month,
            Self::Month => Self::Any,
        }
    }

    pub(crate) fn days(self) -> Option<i64> {
        match self {
            Self::Any => None,
            Self::Week => Some(7),
            Self::Month => Some(30),
        }
    }

    pub(crate) fn label(self) -> String {
        match self.days() {
            Some(days) => format!("{days} days"),
            None => "Any date".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Query {
    pub(crate) start: usize,
    // Only the outgoing request carries the viewport hint. It never enters a provider URL.
    pub(crate) verification_target: Option<usize>,
    primary: Route,
    alternate: Option<Route>,
    pub(crate) terms: Vec<String>,
    pub(crate) feed: Feed,
    pub(crate) today: Date,
    pub(crate) window: PublicationWindow,
}

impl Query {
    pub fn new(route: Route, text: &str) -> Option<Self> {
        Self::for_feed(
            route,
            text,
            Feed::Recent,
            PublicationWindow::Any,
            OffsetDateTime::now_utc().date(),
        )
    }

    pub(crate) fn for_feed(
        route: Route,
        text: &str,
        feed: Feed,
        window: PublicationWindow,
        today: Date,
    ) -> Option<Self> {
        // Quotes and backslashes delimit plain-text terms so pasted API syntax cannot change the scope.
        let terms: Vec<_> = text
            .split(|character: char| character.is_whitespace() || matches!(character, '"' | '\\'))
            .filter(|term| !term.is_empty())
            .map(str::to_owned)
            .collect();

        if !route.provider().supports(feed) {
            return None;
        }

        if matches!(route, Route::Arxiv(None) | Route::OpenAlex(None))
            && terms.is_empty()
            && feed == Feed::Recent
            && window == PublicationWindow::Any
        {
            return None;
        }

        Some(Self {
            start: 0,
            verification_target: None,
            primary: route,
            alternate: None,
            terms,
            feed,
            today,
            window,
        })
    }

    pub fn route(&self) -> Route {
        self.alternate.unwrap_or(self.primary)
    }

    pub(crate) fn recover(&mut self) -> bool {
        if self.start != 0 || self.alternate.is_some() {
            return false;
        }

        self.alternate = crate::catalog::Catalog::bundled().alternate(self.primary, self.feed);
        self.alternate.is_some()
    }

    // Reselecting the current subject keeps its recovered pages. Cache keys,
    // in contrast, must still distinguish the two native routes.
    pub(crate) fn matches_selection(&self, selection: &Self) -> bool {
        self.primary == selection.primary
            && self.terms == selection.terms
            && self.feed == selection.feed
            && self.today == selection.today
            && self.window == selection.window
    }

    pub fn terms(&self) -> &[String] {
        &self.terms
    }

    pub(crate) fn page(&self, start: usize) -> Self {
        Self {
            start,
            ..self.clone()
        }
    }

    pub(crate) fn is_recent(&self) -> bool {
        self.feed == Feed::Recent
    }

    pub(crate) fn announcement_category(&self) -> Option<&str> {
        if self.start == 0
            && self.feed == Feed::Recent
            && self.terms.is_empty()
            && self.window == PublicationWindow::Any
            && let Route::Arxiv(category) = self.route()
        {
            return category;
        }

        None
    }
}
