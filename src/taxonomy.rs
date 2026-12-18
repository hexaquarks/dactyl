use std::{borrow::Cow, collections::HashSet, iter, sync::LazyLock};

use crate::discovery::Route;

mod browse;

pub(crate) use browse::{BrowseNode, BrowseTree};

/// Only canonical membership keys can schedule a check. Browse also accepts
/// aliases, folded topics and case-insensitive input for navigation.
fn subscription(key: &str) -> Option<(&'static BrowseNode, Route)> {
    let node = BrowseTree::bundled().lookup(key)?;
    let route = node.native_route(key)?;
    (node.subscription_key(route)? == key).then_some((node, route))
}

pub(crate) fn subscription_route(key: &str) -> Option<Route> {
    subscription(key).map(|(_, route)| route)
}

pub(crate) fn subscription_label(key: &str) -> String {
    match subscription(key) {
        Some((_, Route::Arxiv(Some(code)))) => code.to_owned(),
        Some((node, route @ Route::OpenAlex(_))) => node.scope_name(Some(route)).to_owned(),
        _ => "Unknown subject".to_owned(),
    }
}

/// Shared rows need a source label to distinguish their OpenAlex subscription
/// from the arXiv category that uses the same Browse code.
pub(crate) fn subscription_details(key: &str) -> (&str, String) {
    if let Some((node, Route::OpenAlex(_))) = subscription(key) {
        let code = if node.arxiv.is_empty() {
            node.code
        } else {
            "OpenAlex"
        };

        return (code, subscription_label(key));
    }

    (key, Taxonomy::bundled().subject_label(key).into_owned())
}

const OFFICIAL_TAXONOMY: &str = include_str!("../data/arxiv-taxonomy.tsv");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Group,
    Archive,
    Subject,
}

#[derive(Debug)]
pub struct Node {
    pub kind: Kind,
    pub name: &'static str,
    pub code: &'static str,
    pub parent: Option<usize>,
}

pub struct Taxonomy {
    nodes: Vec<Node>,
}

impl Taxonomy {
    pub(crate) fn bundled() -> &'static Self {
        static BUNDLED: LazyLock<Taxonomy> = LazyLock::new(Taxonomy::official);
        &BUNDLED
    }

    pub fn official() -> Self {
        let mut nodes = Vec::new();
        let mut group = None;
        let mut archive = None;

        for line in OFFICIAL_TAXONOMY
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let mut fields = line.splitn(3, '\t');
            let (kind, parent) = match fields.next() {
                Some("group") => {
                    group = Some(nodes.len());
                    archive = None;
                    (Kind::Group, None)
                }
                Some("archive") => {
                    archive = Some(nodes.len());
                    (Kind::Archive, group)
                }
                Some("subject") => (Kind::Subject, archive.or(group)),
                _ => unreachable!("unknown node kind in bundled arXiv taxonomy"),
            };

            let code = fields.next().expect("taxonomy node has a code");
            let name = fields.next().expect("taxonomy node has a name");
            nodes.push(Node {
                kind,
                code,
                name,
                parent,
            });
        }

        Self { nodes }
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// A subject displayed outside its taxonomy branch may need its group to distinguish it.
    pub(crate) fn subject_label<'a>(&self, code: &'a str) -> Cow<'a, str> {
        if let Some(node) = BrowseTree::bundled().lookup(code)
            && !node.arxiv.contains(&code)
        {
            return Cow::Borrowed(node.name);
        }

        let Some((index, node)) = self
            .nodes
            .iter()
            .enumerate()
            .find(|(_, node)| node.code.eq_ignore_ascii_case(code))
        else {
            return Cow::Borrowed(code);
        };

        let ambiguous = self
            .nodes
            .iter()
            .any(|other| other.name == node.name && other.code != node.code);
        if ambiguous && let Some(group) = self.ancestors(index).last() {
            return Cow::Owned(format!("{} ({})", node.name, self.nodes[group].name));
        }

        Cow::Borrowed(node.name)
    }

    pub fn visible(&self, expanded: &HashSet<usize>, filter: &str) -> Vec<usize> {
        let words: Vec<_> = filter.split_whitespace().map(str::to_lowercase).collect();

        if words.is_empty() {
            let mut visible = Vec::new();
            for (index, node) in self.nodes.iter().enumerate() {
                if node.parent.is_none_or(|parent| {
                    expanded.contains(&parent) && visible.binary_search(&parent).is_ok()
                }) {
                    visible.push(index);
                }
            }

            return visible;
        }

        let mut matches = HashSet::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if node.kind == Kind::Subject && self.matches_path(index, &words) {
                matches.insert(index);
                matches.extend(self.ancestors(index));
            }
        }

        (0..self.nodes.len())
            .filter(|index| matches.contains(index))
            .collect()
    }

    fn matches_path(&self, index: usize, words: &[String]) -> bool {
        let path: Vec<_> = iter::once(index)
            .chain(self.ancestors(index))
            .map(|index| {
                let node = &self.nodes[index];
                (node.name.to_lowercase(), node.code.to_lowercase())
            })
            .collect();

        words.iter().all(|word| {
            path.iter()
                .any(|(name, code)| name.contains(word) || code.contains(word))
        })
    }

    pub fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> {
        iter::successors(self.nodes[index].parent, |&parent| {
            self.nodes[parent].parent
        })
    }
}
