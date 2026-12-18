use reqwest::Url;
use time::{Date, Duration, OffsetDateTime};

pub(super) use crate::discovery::MAX_RESULTS;
use crate::discovery::{Feed, PublicationWindow, Query, Route};

pub(crate) const RANKING_SAMPLE_SIZE: usize = 100;

impl PublicationWindow {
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

pub struct Search<'a> {
    pub(super) query: &'a Query,
    category: Option<&'static str>,
}

impl<'a> Search<'a> {
    pub fn new(query: &'a Query) -> Option<Self> {
        let Route::Arxiv(category) = query.route() else {
            return None;
        };

        Some(Self { query, category })
    }

    fn search_expression(&self) -> String {
        let mut clauses = Vec::new();
        if let Some(category) = self.category {
            clauses.push(format!("cat:{category}"));
        }

        if !self.query.terms.is_empty() {
            let terms: Vec<_> = self
                .query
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

        if let Some(range) = self.query.window.clause(self.query.today) {
            clauses.push(range);
        }

        clauses.join(" AND ")
    }

    pub(super) fn has_scope(&self) -> bool {
        self.category.is_some()
            || !self.query.terms.is_empty()
            || self.query.window != PublicationWindow::Any
    }

    pub(super) fn probe_url(&self, endpoint: &Url) -> Url {
        let mut url = endpoint.clone();
        url.query_pairs_mut()
            .append_pair("search_query", &self.search_expression())
            .append_pair("max_results", "1");

        url
    }

    pub fn parameters(&self) -> [(&'static str, String); 4] {
        let sort_by = if self.query.terms.is_empty() {
            "submittedDate"
        } else {
            "relevance"
        };
        // Fetch every matching candidate before applying the display limit in ranked feeds.
        let limit = if self.query.feed == Feed::Recent {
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
        if self.query.start > 0 {
            url.query_pairs_mut()
                .append_pair("start", &self.query.start.to_string());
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
