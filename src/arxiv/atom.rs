use std::{fmt, num::NonZeroU32};

use reqwest::Url;
use roxmltree::{Document, Node};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::paper::{Paper, PaperId};

pub(super) const ATOM: &str = "http://www.w3.org/2005/Atom";
const ARXIV: &str = "http://arxiv.org/schemas/atom";

#[derive(Debug)]
pub enum FeedError {
    Invalid(String),
    Rejected(String),
}

impl fmt::Display for FeedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(formatter, "Invalid arXiv feed: {reason}"),
            Self::Rejected(reason) => write!(formatter, "arXiv rejected the query: {reason}"),
        }
    }
}

pub fn parse_feed(xml: &str) -> Result<Vec<Paper>, FeedError> {
    parse_entries(xml, parse_entry)
}

pub(super) fn parse_entries(
    xml: &str,
    parse: impl FnMut(Node<'_, '_>) -> Result<Paper, FeedError>,
) -> Result<Vec<Paper>, FeedError> {
    let document = Document::parse(xml).map_err(|error| FeedError::Invalid(error.to_string()))?;
    let root = document.root_element();
    if !root.has_tag_name((ATOM, "feed")) {
        return Err(FeedError::Invalid("expected an Atom feed".into()));
    }

    root.children()
        .filter(|node| node.has_tag_name((ATOM, "entry")))
        .map(parse)
        .collect()
}

fn parse_entry(entry: Node<'_, '_>) -> Result<Paper, FeedError> {
    let entry_id = required_text(entry, "id")?;
    let entry_url = Url::parse(&entry_id).map_err(|error| FeedError::Invalid(error.to_string()))?;
    let path = entry_url.path();

    if path == "/api/errors" {
        return Err(FeedError::Rejected(required_text(entry, "summary")?));
    }

    let id = path
        .strip_prefix("/abs/")
        .and_then(parse_versioned_id)
        .ok_or_else(|| FeedError::Invalid(format!("invalid versioned ID {entry_id}")))?;
    let title = required_text(entry, "title")?;
    let summary = required_text(entry, "summary")?;
    let publication = required_text(entry, "published")?;
    let published_at = OffsetDateTime::parse(&publication, &Rfc3339)
        .map_err(|error| FeedError::Invalid(error.to_string()))?;

    let authors = entry
        .children()
        .filter(|node| node.has_tag_name((ATOM, "author")))
        .map(|author| required_text(author, "name"))
        .collect::<Result<_, _>>()?;

    let pdf_url = pdf_url(entry, &id)?;

    Ok(Paper {
        id,
        title,
        authors,
        summary,
        categories: categories(entry),
        pdf_url,
        published_at: Some(published_at),
    })
}

pub(super) fn parse_versioned_id(identifier: &str) -> Option<PaperId> {
    let (id, version) = identifier.rsplit_once('v')?;
    let version = version.parse::<NonZeroU32>().ok()?;

    if id.is_empty() {
        return None;
    }

    Some(PaperId::new(id, version))
}

pub(super) fn required_text(entry: Node<'_, '_>, tag: &str) -> Result<String, FeedError> {
    let child = entry
        .children()
        .find(|node| node.has_tag_name((ATOM, tag)))
        .ok_or_else(|| FeedError::Invalid(format!("missing {tag}")))?;

    let text: String = child
        .descendants()
        .filter(Node::is_text)
        .filter_map(|node| node.text())
        .collect();
    Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub(super) fn categories(entry: Node<'_, '_>) -> Vec<String> {
    let primary = entry
        .children()
        .find(|node| node.has_tag_name((ARXIV, "primary_category")))
        .and_then(|node| node.attribute("term"));

    let cross_lists = entry
        .children()
        .filter(|node| node.has_tag_name((ATOM, "category")))
        .filter_map(|node| node.attribute("term"));

    let mut categories = Vec::new();
    for term in primary.into_iter().chain(cross_lists) {
        if !categories.iter().any(|category| category == term) {
            categories.push(term.to_owned());
        }
    }

    categories
}

fn pdf_url(entry: Node<'_, '_>, id: &PaperId) -> Result<String, FeedError> {
    let href = entry
        .children()
        .filter(|node| node.has_tag_name((ATOM, "link")))
        .filter(|link| {
            link.attribute("title") == Some("pdf")
                || link.attribute("type") == Some("application/pdf")
        })
        .find_map(|link| link.attribute("href"))
        .ok_or_else(|| FeedError::Invalid("missing PDF link".into()))?;

    let url = Url::parse(href).map_err(|error| FeedError::Invalid(error.to_string()))?;
    let url = id.pin_arxiv_pdf_url(url);

    let path = url.path().strip_suffix(".pdf").unwrap_or(url.path());
    if !matches!(url.scheme(), "http" | "https") || path != id.pdf_path() {
        return Err(FeedError::Invalid(format!("PDF link does not match {id}")));
    }

    Ok(url.into())
}
