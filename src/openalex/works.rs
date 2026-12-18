use std::collections::HashMap;

use reqwest::Url;
use serde::Deserialize;
use time::{Date, Duration, format_description::well_known::Iso8601};

use crate::{
    arxiv::{Feed, Query},
    paper::{Paper, PaperId},
    pdf::external_url,
};

pub(super) const PAGE_SIZE: usize = 25;
const MAX_LOCATIONS: usize = 2;
const WORKS: &str = "https://api.openalex.org/works";
const COLUMNS: &str = "id,title,publication_date,authorships,abstract_inverted_index,primary_topic,locations,has_content";

pub(super) fn url(query: &Query) -> Url {
    let mut filters = vec![
        "has_pdf_url:true".to_owned(),
        "has_content.pdf:true".to_owned(),
        format!("to_publication_date:{}", query.today),
    ];
    if let Some(days) = query.window.days() {
        let start = query.today - Duration::days(days - 1);
        filters.push(format!("from_publication_date:{start}"));
    }

    if let Some((level, id)) = query
        .category
        .as_deref()
        .and_then(|code| code.split_once(':'))
    {
        let filter = match level {
            "topic" => "primary_topic.id".to_owned(),
            _ => format!("primary_topic.{level}.id"),
        };
        filters.push(format!("{filter}:{id}"));
    }

    let page = query.start / PAGE_SIZE + 1;
    let mut url = Url::parse(WORKS).unwrap();
    url.query_pairs_mut()
        .append_pair("filter", &filters.join(","))
        .append_pair("select", COLUMNS)
        .append_pair("per_page", &PAGE_SIZE.to_string())
        .append_pair("page", &page.to_string());

    if !query.terms.is_empty() {
        url.query_pairs_mut()
            .append_pair("search", &query.terms.join(" "));
    }
    if query.feed == Feed::Popular {
        url.query_pairs_mut()
            .append_pair("sort", "cited_by_count:desc");
    } else if query.terms.is_empty() {
        url.query_pairs_mut()
            .append_pair("sort", "publication_date:desc");
    }

    url
}

#[derive(Deserialize)]
pub(super) struct Page {
    pub results: Vec<Work>,
    pub meta: Meta,
}

#[derive(Deserialize)]
pub(super) struct Meta {
    pub count: usize,
}

#[derive(Deserialize)]
pub(super) struct Work {
    id: String,
    title: Option<String>,
    publication_date: Option<String>,
    authorships: Option<Vec<Authorship>>,
    abstract_inverted_index: Option<HashMap<String, Vec<usize>>>,
    primary_topic: Option<Topic>,
    locations: Option<Vec<Location>>,
    has_content: Option<Content>,
}

#[derive(Deserialize)]
struct Authorship {
    author: Option<Author>,
    raw_author_name: Option<String>,
}

#[derive(Deserialize)]
struct Author {
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct Topic {
    id: String,
}

#[derive(Deserialize)]
struct Content {
    pdf: Option<bool>,
}

#[derive(Deserialize)]
struct Location {
    is_oa: Option<bool>,
    pdf_url: Option<String>,
}

impl Work {
    pub(super) fn key(&self) -> Option<&str> {
        self.id.strip_prefix("https://openalex.org/")
    }

    pub(super) fn copies(&self) -> Vec<Url> {
        let mut urls = Vec::new();
        if self.has_content.as_ref().and_then(|content| content.pdf) != Some(true) {
            return urls;
        }

        for location in self.locations.iter().flatten() {
            if location.is_oa == Some(true)
                && let Some(url) = location.pdf_url.as_deref().and_then(external_url)
                && !urls.contains(&url)
            {
                urls.push(url);
                if urls.len() == MAX_LOCATIONS {
                    break;
                }
            }
        }

        urls
    }

    pub(super) fn paper(&self, id: PaperId, url: Url) -> Paper {
        let title = self
            .title
            .as_deref()
            .map(clean)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| id.label());

        let authors = self
            .authorships
            .iter()
            .flatten()
            .filter_map(|entry| {
                entry
                    .author
                    .as_ref()
                    .and_then(|author| author.display_name.as_deref())
                    .or(entry.raw_author_name.as_deref())
            })
            .map(clean)
            .filter(|name| !name.is_empty())
            .collect();

        let published_at = self
            .publication_date
            .as_deref()
            .and_then(|value| Date::parse(value, &Iso8601::DEFAULT).ok())
            .map(|date| date.midnight().assume_utc());

        let categories = self
            .primary_topic
            .as_ref()
            .and_then(|topic| topic.id.strip_prefix("https://openalex.org/"))
            .map(|topic| format!("topic:{topic}"))
            .into_iter()
            .collect();

        Paper {
            id,
            title,
            authors,
            summary: self.summary(),
            categories,
            published_at,
            pdf_url: url.into(),
        }
    }

    fn summary(&self) -> String {
        // Sort the supplied positions instead of allocating by an untrusted maximum.
        let mut words = Vec::new();
        for (word, positions) in self.abstract_inverted_index.iter().flatten() {
            for &position in positions {
                words.push((position, word.as_str()));
            }
        }

        words.sort_unstable();
        let text = words
            .into_iter()
            .map(|(_, word)| word)
            .collect::<Vec<_>>()
            .join(" ");
        clean(&text)
    }
}

fn clean(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
