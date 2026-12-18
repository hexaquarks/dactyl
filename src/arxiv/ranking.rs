use std::collections::{HashMap, HashSet};

use reqwest::{Url, blocking::Client};
use serde::Deserialize;
use time::{Date, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use super::query::{MAX_RESULTS, RANKING_SAMPLE_SIZE};
use crate::{
    discovery::{DiscoveryError, Feed, Query},
    paper::Paper,
};

const PAGE_SIZE: usize = 50;

pub(super) const DAILY_PAPERS_ENDPOINT: &str = "https://huggingface.co/api/daily_papers";

#[derive(Deserialize)]
struct DailyEntry {
    paper: Option<DailyPaper>,
}

#[derive(Deserialize)]
struct DailyPaper {
    id: Option<String>,
    upvotes: Option<u32>,
    #[serde(rename = "submittedOnDailyAt")]
    featured_at: Option<String>,
}

pub(super) struct Ranking {
    ids: Vec<String>,
}

impl Ranking {
    pub(super) fn fetch(
        http: &Client,
        endpoint: &Url,
        query: &Query,
        mut superseded: impl FnMut() -> bool,
    ) -> Result<Option<Self>, DiscoveryError> {
        let (period_key, period) = match query.feed {
            Feed::Popular => (
                "month",
                format!(
                    "{:04}-{:02}",
                    query.today.year(),
                    u8::from(query.today.month())
                ),
            ),
            Feed::Hot => {
                let (year, week, _) = query.today.to_iso_week_date();
                ("week", format!("{year:04}-W{week:02}"))
            }
            Feed::Recent => unreachable!("Recent is supplied directly by arXiv"),
        };

        let mut entries = Vec::new();
        for page in 0..RANKING_SAMPLE_SIZE.div_ceil(PAGE_SIZE) {
            if superseded() {
                return Ok(None);
            }

            let rows = fetch_page(http, endpoint, period_key, &period, page)?;
            let last_page = rows.len() < PAGE_SIZE;
            entries.extend(rows.into_iter().take(PAGE_SIZE));
            if last_page {
                break;
            }
        }

        Ok(Some(Self::from_entries(entries, query.feed, query.today)))
    }

    fn from_entries(entries: Vec<DailyEntry>, feed: Feed, today: Date) -> Self {
        let mut scored = Vec::new();
        for entry in entries.into_iter().take(RANKING_SAMPLE_SIZE) {
            let Some(paper) = entry.paper else { continue };
            if let Some(candidate) = paper.score(feed, today) {
                scored.push(candidate);
            }
        }

        // A stable ID tie-break keeps selection predictable across source ordering changes.
        scored.sort_by(|(id_a, score_a), (id_b, score_b)| {
            score_b.total_cmp(score_a).then_with(|| id_a.cmp(id_b))
        });
        let mut seen = HashSet::new();
        let ids = scored
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| seen.insert(id.clone()))
            .collect();

        Self { ids }
    }

    pub(super) fn metadata_url(&self, search: &super::Search<'_>, endpoint: &Url) -> Option<Url> {
        if self.ids.is_empty() {
            return None;
        }

        let mut url = search.url(endpoint);
        url.query_pairs_mut()
            .append_pair("id_list", &self.ids.join(","));
        Some(url)
    }

    pub(super) fn order(&self, papers: Vec<Paper>) -> Vec<Paper> {
        let mut by_id: HashMap<_, _> = papers
            .into_iter()
            .map(|paper| (paper.id.work_id().to_owned(), paper))
            .collect();

        self.ids
            .iter()
            .filter_map(|id| by_id.remove(id))
            .take(MAX_RESULTS)
            .collect()
    }
}

fn fetch_page(
    http: &Client,
    endpoint: &Url,
    period_key: &str,
    period: &str,
    page: usize,
) -> Result<Vec<DailyEntry>, DiscoveryError> {
    let response = http
        .get(endpoint.clone())
        .query(&[
            (period_key, period.to_owned()),
            ("limit", PAGE_SIZE.to_string()),
            ("p", page.to_string()),
        ])
        .send()
        .map_err(|error| {
            let error = error.without_url();
            let message = format!("Could not request Hugging Face Daily Papers: {error}");
            DiscoveryError::transport(&error, message)
        })?;

    if !response.status().is_success() {
        let status = response.status();
        let message = format!("Hugging Face Daily Papers returned HTTP {status}");
        return Err(DiscoveryError::http(status, message));
    }

    response.json().map_err(|error| {
        DiscoveryError::transport(&error, "Invalid Hugging Face Daily Papers response".into())
    })
}

impl DailyPaper {
    fn score(self, feed: Feed, today: Date) -> Option<(String, f64)> {
        let id = self.id?;
        let votes = self.upvotes?;
        if votes == 0 || id.is_empty() || id.contains(',') {
            return None;
        }

        let featured = OffsetDateTime::parse(self.featured_at.as_deref()?, &Rfc3339)
            .ok()?
            .to_offset(UtcOffset::UTC)
            .date();
        if featured > today {
            return None;
        }

        let score = match feed {
            Feed::Popular
                if (featured.year(), featured.month()) == (today.year(), today.month()) =>
            {
                f64::from(votes)
            }
            Feed::Hot if iso_week(featured) == iso_week(today) => {
                // Count the feature day itself, so a paper listed today has one day of exposure.
                let days_featured = (today - featured).whole_days() + 1;
                f64::from(votes) / days_featured as f64
            }
            _ => return None,
        };

        Some((id, score))
    }
}

fn iso_week(date: Date) -> (i32, u8) {
    let (year, week, _) = date.to_iso_week_date();
    (year, week)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Month;

    #[test]
    fn weekly_coverage_crosses_year_boundaries_and_monthly_coverage_starts_on_day_one() {
        let rows = r#"[
            {"paper":{"id":"2412.11111","upvotes":31,"submittedOnDailyAt":"2024-12-31T00:00:00Z"}},
            {"paper":{"id":"2501.11111","upvotes":20,"submittedOnDailyAt":"2025-01-01T00:00:00Z"}},
            {"paper":{"id":"2501.22222","upvotes":1000,"submittedOnDailyAt":"2025-01-02T00:00:00Z"}},
            {"paper":{"id":"2412.22222","upvotes":900,"submittedOnDailyAt":"2024-12-29T00:00:00Z"}},
            {"paper":{"id":"2501.33333","upvotes":0,"submittedOnDailyAt":"2025-01-01T00:00:00Z"}},
            {"paper":{"id":"2501.44444","upvotes":500}}
        ]"#;
        let today = Date::from_calendar_date(2025, Month::January, 1).unwrap();

        let hot = Ranking::from_entries(serde_json::from_str(rows).unwrap(), Feed::Hot, today);
        assert_eq!(hot.ids, ["2501.11111", "2412.11111"]);

        let popular =
            Ranking::from_entries(serde_json::from_str(rows).unwrap(), Feed::Popular, today);
        assert_eq!(popular.ids, ["2501.11111"]);
    }
}
