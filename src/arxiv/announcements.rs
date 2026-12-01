use reqwest::Url;
use roxmltree::Node;

use crate::paper::{Paper, PaperId};

use super::atom::{ATOM, FeedError, categories, parse_entries, parse_versioned_id, required_text};

pub(super) const ENDPOINT: &str = "https://rss.arxiv.org/atom";
const DUBLIN_CORE: &str = "http://purl.org/dc/elements/1.1/";

pub(super) fn parse_feed(xml: &str) -> Result<Vec<Paper>, FeedError> {
    parse_entries(xml, parse_entry)
}

fn parse_entry(entry: Node<'_, '_>) -> Result<Paper, FeedError> {
    let identifier = required_text(entry, "id")?;
    let id = identifier
        .strip_prefix("oai:arXiv.org:")
        .and_then(parse_versioned_id)
        .ok_or_else(|| {
            FeedError::Invalid(format!("invalid versioned announcement ID {identifier}"))
        })?;
    validate_abstract_link(entry, &id)?;

    let title = required_text(entry, "title")?;
    let announcement = required_text(entry, "summary")?;
    let (_, summary) = announcement
        .strip_prefix(&format!("arXiv:{id} Announce Type:"))
        .and_then(|description| description.split_once(" Abstract:"))
        .ok_or_else(|| FeedError::Invalid(format!("missing announcement abstract for {id}")))?;

    let authors = entry
        .children()
        .filter(|node| node.has_tag_name((DUBLIN_CORE, "creator")))
        .filter_map(|node| node.text())
        .flat_map(|creators| creators.split(','))
        .map(str::trim)
        .filter(|creator| !creator.is_empty())
        .map(str::to_owned)
        .collect();

    Ok(Paper {
        pdf_url: format!("https://arxiv.org{}", id.pdf_path()),
        id,
        title,
        authors,
        summary: summary.trim().to_owned(),
        categories: categories(entry),
        // The feed reports the announcement date, which can be years after first publication.
        published_at: None,
    })
}

fn validate_abstract_link(entry: Node<'_, '_>, id: &PaperId) -> Result<(), FeedError> {
    let bare_path = format!("/abs/{}", id.arxiv_id());
    let versioned_path = format!("/abs/{id}");
    let matches_id = entry
        .children()
        .filter(|node| node.has_tag_name((ATOM, "link")))
        .filter_map(|link| link.attribute("href"))
        .filter_map(|href| Url::parse(href).ok())
        .any(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("arxiv.org")
                && (url.path() == bare_path || url.path() == versioned_path)
        });

    if !matches_id {
        return Err(FeedError::Invalid(format!(
            "abstract link does not match {id}"
        )));
    }

    Ok(())
}
