use std::{borrow::Cow, collections::HashSet, iter, sync::LazyLock};

use crate::discovery::{OpenAlexFilter, Provider, Route};

const OFFICIAL_TAXONOMY: &str = include_str!("../data/arxiv-taxonomy.tsv");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Group,
    Archive,
    Subject,
}

#[derive(Debug)]
pub struct Node {
    pub(crate) route: Route,
    pub kind: Kind,
    pub name: &'static str,
    pub code: &'static str,
    pub parent: Option<usize>,
}

impl Node {
    pub(crate) fn is_openalex(&self) -> bool {
        self.route.provider() == Provider::OpenAlex
    }

    pub(crate) fn can_follow(&self) -> bool {
        self.kind == Kind::Subject && !self.is_openalex()
    }
}

pub struct Taxonomy {
    nodes: Vec<Node>,
}

impl Taxonomy {
    pub(crate) fn bundled() -> &'static Self {
        static BUNDLED: LazyLock<Taxonomy> = LazyLock::new(Taxonomy::browse);
        &BUNDLED
    }

    fn browse() -> Self {
        let mut tree = Self::official();
        let mut parents = Vec::new();
        for row in include_str!("../data/openalex-topics.tsv").lines().skip(1) {
            let (code, name) = row.split_once('\t').expect("topic name");
            let (level, id) = code.split_once(':').expect("topic level");
            let (depth, kind, filter) = match level {
                "domain" => (0, Kind::Group, OpenAlexFilter::Domain(id)),
                "field" => (1, Kind::Archive, OpenAlexFilter::Field(id)),
                "subfield" => (2, Kind::Archive, OpenAlexFilter::Subfield(id)),
                "topic" => (3, Kind::Subject, OpenAlexFilter::Topic(id)),
                _ => unreachable!("unknown OpenAlex topic level"),
            };

            parents.truncate(depth);
            let parent = parents.last().copied();
            parents.push(tree.nodes.len());
            tree.nodes.push(Node {
                route: Route::OpenAlex(Some(filter)),
                kind,
                name,
                code,
                parent,
            });
        }

        tree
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
                route: Route::Arxiv(Some(code)),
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
        let Some((index, node)) = self
            .nodes
            .iter()
            .enumerate()
            .find(|(_, node)| node.code.eq_ignore_ascii_case(code))
        else {
            return Cow::Borrowed(code);
        };

        let ambiguous = self.nodes.iter().any(|other| {
            other.name == node.name
                && other.code != node.code
                && other.is_openalex() == node.is_openalex()
        });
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
