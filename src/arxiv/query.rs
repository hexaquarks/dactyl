use reqwest::Url;
use time::{Date, Duration, OffsetDateTime};

pub(crate) const MAX_RESULTS: usize = 25;
pub(crate) const RANKING_SAMPLE_SIZE: usize = 100;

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

    fn clause(self, today: Date) -> Option<String> {
        let start = today - Duration::days(self.days()? - 1);
        let start = compact_date(start);
        let end = compact_date(today);

        Some(format!("submittedDate:[{start}0000 TO {end}2359]"))
    }
}

fn compact_date(date: Date) -> String {
    let (year, month, day) = date.to_calendar_date();
    format!("{year:04}{:02}{day:02}", u8::from(month))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Query {
    pub(crate) start: usize,
    // Only the outgoing request carries the viewport hint. It never enters a provider URL.
    pub(crate) verification_target: Option<usize>,
    pub(crate) category: Option<String>,
    pub(crate) terms: Vec<String>,
    pub(crate) feed: Feed,
    pub(crate) today: Date,
    pub(crate) window: PublicationWindow,
}

impl Query {
    pub fn new(category: Option<&str>, text: &str) -> Option<Self> {
        Self::for_feed(
            category,
            text,
            Feed::Recent,
            PublicationWindow::Any,
            OffsetDateTime::now_utc().date(),
        )
    }

    pub(crate) fn for_feed(
        category: Option<&str>,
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

        if category.is_none()
            && terms.is_empty()
            && feed == Feed::Recent
            && window == PublicationWindow::Any
        {
            return None;
        }

        Some(Self {
            start: 0,
            verification_target: None,
            category: category.map(str::to_owned),
            terms,
            feed,
            today,
            window,
        })
    }

    pub(crate) fn page(&self, start: usize) -> Self {
        Self {
            start,
            ..self.clone()
        }
    }

    pub(crate) fn uses_openalex(&self) -> bool {
        match self.category.as_deref() {
            Some(code) => code.contains(':'),
            None => self.feed == Feed::Recent,
        }
    }

    pub(crate) fn is_recent(&self) -> bool {
        self.feed == Feed::Recent
    }

    fn search_expression(&self) -> String {
        let mut clauses = Vec::new();
        if let Some(category) = &self.category {
            clauses.push(format!("cat:{category}"));
        }

        if !self.terms.is_empty() {
            let terms: Vec<_> = self
                .terms
                .iter()
                .map(|term| format!("all:\"{term}\""))
                .collect();
            let text = terms.join(" AND ");
            if self.category.is_some() {
                clauses.push(format!("({text})"));
            } else {
                clauses.push(text);
            }
        }

        if let Some(range) = self.window.clause(self.today) {
            clauses.push(range);
        }

        clauses.join(" AND ")
    }

    pub(super) fn has_scope(&self) -> bool {
        self.category.is_some() || !self.terms.is_empty() || self.window != PublicationWindow::Any
    }

    pub(crate) fn announcement_category(&self) -> Option<&str> {
        if self.start == 0
            && self.feed == Feed::Recent
            && self.terms.is_empty()
            && self.window == PublicationWindow::Any
        {
            return self.category.as_deref();
        }

        None
    }

    pub(super) fn probe_url(&self, endpoint: &Url) -> Url {
        let mut url = endpoint.clone();
        url.query_pairs_mut()
            .append_pair("search_query", &self.search_expression())
            .append_pair("max_results", "1");

        url
    }

    pub fn parameters(&self) -> [(&'static str, String); 4] {
        let sort_by = if self.terms.is_empty() {
            "submittedDate"
        } else {
            "relevance"
        };
        // Fetch every matching candidate before applying the display limit in ranked feeds.
        let limit = if self.feed == Feed::Recent {
            MAX_RESULTS
        } else {
            RANKING_SAMPLE_SIZE
        };

        [
            ("search_query", self.search_expression()),
            ("sortBy", sort_by.to_owned()),
            ("sortOrder", "descending".to_owned()),
            ("max_results", limit.to_string()),
        ]
    }

    pub fn url(&self, endpoint: &Url) -> Url {
        let mut url = endpoint.clone();
        url.query_pairs_mut().extend_pairs(self.parameters());
        if self.start > 0 {
            url.query_pairs_mut()
                .append_pair("start", &self.start.to_string());
        }

        url
    }
}

pub(super) fn coverage_page_url(
    endpoint: &Url,
    subject: &str,
    start_minute: OffsetDateTime,
    end_minute: OffsetDateTime,
    offset: usize,
) -> Url {
    let start = compact_minute(start_minute);
    let end = compact_minute(end_minute);
    let expression = format!("cat:{subject} AND submittedDate:[{start} TO {end}]");

    let mut url = endpoint.clone();
    url.query_pairs_mut()
        .append_pair("search_query", &expression)
        .append_pair("sortBy", "submittedDate")
        .append_pair("sortOrder", "descending")
        .append_pair("start", &offset.to_string())
        .append_pair("max_results", &MAX_RESULTS.to_string());

    url
}

fn compact_minute(utc: OffsetDateTime) -> String {
    let date = compact_date(utc.date());
    let (hour, minute, _) = utc.time().as_hms();

    format!("{date}{hour:02}{minute:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Month;

    #[test]
    fn publication_windows_include_today_and_cross_month_and_year_boundaries() {
        let today = Date::from_calendar_date(2024, Month::March, 2).unwrap();
        assert_eq!(
            PublicationWindow::Week.clause(today).unwrap(),
            "submittedDate:[202402250000 TO 202403022359]"
        );

        let today = Date::from_calendar_date(2025, Month::January, 1).unwrap();
        assert_eq!(
            PublicationWindow::Month.clause(today).unwrap(),
            "submittedDate:[202412030000 TO 202501012359]"
        );
    }
}
