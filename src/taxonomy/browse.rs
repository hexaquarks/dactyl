use std::{
    collections::{HashMap, HashSet},
    iter,
    sync::LazyLock,
};

use crate::{
    catalog::{Catalog, Subject},
    discovery::{Feed, OpenAlexFilter, Provider, Route},
};

use super::Taxonomy;

pub(crate) struct BrowseTree {
    nodes: Vec<BrowseNode>,
    by_id: HashMap<&'static str, usize>,
    by_code: HashMap<String, usize>,
    branches: HashSet<usize>,
    alphabetical: Vec<usize>,
    tree_order: Vec<usize>,
}

pub(crate) struct BrowseNode {
    pub id: &'static str,
    pub code: &'static str,
    pub name: &'static str,
    pub parent: Option<usize>,
    pub arxiv: &'static [&'static str],
    scope: Scope,
    openalex_name: Option<&'static str>,
    terms: String,
}

enum Scope {
    Subject(&'static Subject),
    Topic(OpenAlexFilter),
}

impl BrowseNode {
    pub fn can_follow(&self) -> bool {
        !self.arxiv.is_empty()
    }

    fn openalex_filter(&self) -> Option<OpenAlexFilter> {
        match self.scope {
            Scope::Subject(subject) => subject.openalex,
            Scope::Topic(filter) => Some(filter),
        }
    }

    pub fn domain(&self) -> bool {
        matches!(self.openalex_filter(), Some(OpenAlexFilter::Domain(_)))
    }

    pub fn field(&self) -> bool {
        matches!(self.openalex_filter(), Some(OpenAlexFilter::Field(_)))
    }

    pub fn folded(&self) -> bool {
        matches!(self.scope, Scope::Topic(_))
    }

    pub fn scope_code(&self, native: Option<Route>) -> &'static str {
        if native == self.route(Feed::Recent) {
            return self.code;
        }

        match (&self.scope, native) {
            (_, Some(Route::Arxiv(Some(code)))) => code,
            (Scope::Subject(subject), Some(Route::OpenAlex(_))) => {
                subject.openalex_key.unwrap_or(self.code)
            }
            _ => self.code,
        }
    }

    pub fn scope_name(&self, native: Option<Route>) -> &'static str {
        // Native field names can duplicate their parent domain's title.
        if self.field() || self.domain() {
            return self.name;
        }

        if matches!(native, Some(Route::OpenAlex(_))) {
            return self.openalex_name.unwrap_or(self.name);
        }

        self.name
    }

    // Native keys can specify a different request from the shared row's default.
    pub fn native_route(&self, key: &str) -> Option<Route> {
        match self.scope {
            Scope::Subject(subject) => {
                if subject
                    .openalex_key
                    .is_some_and(|code| code.eq_ignore_ascii_case(key))
                {
                    return Some(Route::OpenAlex(subject.openalex));
                }

                self.arxiv
                    .iter()
                    .copied()
                    .find(|code| code.eq_ignore_ascii_case(key))
                    .map(|code| Route::Arxiv(Some(code)))
            }
            Scope::Topic(filter) => Some(Route::OpenAlex(Some(filter))),
        }
    }

    pub fn route(&self, feed: Feed) -> Option<Route> {
        match self.scope {
            Scope::Subject(subject) => subject.route(feed),
            Scope::Topic(filter) if Provider::OpenAlex.supports(feed) => {
                Some(Route::OpenAlex(Some(filter)))
            }
            Scope::Topic(_) => None,
        }
    }
}

impl BrowseTree {
    pub fn bundled() -> &'static Self {
        static TREE: LazyLock<BrowseTree> = LazyLock::new(BrowseTree::load);
        &TREE
    }

    fn load() -> Self {
        let catalog = Catalog::bundled();
        let mut nodes = Vec::new();
        let mut by_id = HashMap::new();
        let mut by_code = HashMap::new();
        let mut children = HashMap::<_, Vec<usize>>::new();
        let native_names = native_labels();

        for subject in catalog.subjects() {
            let index = nodes.len();
            // The catalog keeps native domain ancestry for routing. Browse starts at fields.
            let parent = match subject.openalex {
                Some(OpenAlexFilter::Field(_)) => None,
                _ => subject.parent.map(|id| by_id[id]),
            };
            by_id.insert(subject.id, index);

            let mut terms = vec![subject.name, subject.id];
            for code in iter::once(subject.code)
                .chain(subject.aliases.iter().copied())
                .chain(subject.openalex_key)
            {
                terms.push(code);
                if let Some(&name) = native_names.get(code) {
                    terms.push(name);
                }
                by_code.insert(code.to_lowercase(), index);
            }

            let node = BrowseNode {
                id: subject.id,
                code: subject.code,
                name: subject.name,
                parent,
                arxiv: &subject.arxiv,
                scope: Scope::Subject(subject),
                openalex_name: subject.openalex_key.map(|key| native_names[key]),
                terms: terms.join(" ").to_lowercase(),
            };
            if !node.domain() {
                children.entry(parent).or_default().push(index);
            }
            nodes.push(node);
        }

        // Folded topics are exact search destinations outside the expanded tree.
        for topic in catalog.topics() {
            let index = nodes.len();
            by_id.insert(topic.id, index);
            by_code.insert(topic.code.to_lowercase(), index);

            nodes.push(BrowseNode {
                id: topic.id,
                code: topic.code,
                name: topic.name,
                parent: Some(by_id[topic.parent]),
                arxiv: &[],
                scope: Scope::Topic(topic.filter),
                openalex_name: Some(topic.name),
                terms: [topic.name, topic.code, topic.id].join(" ").to_lowercase(),
            });
        }

        let mut alphabetical: Vec<_> = (0..nodes.len()).collect();
        alphabetical.sort_by_cached_key(|&index| nodes[index].name.to_lowercase());

        let branches = children.keys().filter_map(|&parent| parent).collect();
        let tree_order = ordered_branches(&nodes, children);

        Self {
            nodes,
            by_id,
            by_code,
            branches,
            alphabetical,
            tree_order,
        }
    }

    pub fn first_root(&self) -> Option<usize> {
        self.tree_order.first().copied()
    }

    pub fn node(&self, index: usize) -> &BrowseNode {
        &self.nodes[index]
    }

    pub fn lookup(&self, code: &str) -> Option<&BrowseNode> {
        self.index(code).map(|index| self.node(index))
    }

    pub fn index(&self, key: &str) -> Option<usize> {
        self.by_id
            .get(key)
            .or_else(|| self.by_code.get(&key.to_lowercase()))
            .copied()
    }

    pub fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> {
        iter::successors(self.node(index).parent, |&parent| self.node(parent).parent)
    }

    pub fn has_children(&self, index: usize) -> bool {
        self.branches.contains(&index)
    }

    pub fn visible(&self, expanded: &HashSet<usize>, filter: &str) -> Vec<usize> {
        let term = filter.trim().to_lowercase();
        if term.is_empty() {
            return self
                .tree_order
                .iter()
                .copied()
                .filter(|&index| {
                    self.ancestors(index)
                        .all(|parent| expanded.contains(&parent))
                })
                .collect();
        }

        let words: Vec<_> = term.split_whitespace().collect();
        let mut matches = Vec::new();
        let mut exact = self.index(&term);
        let mut native_field = None;

        for &index in &self.alphabetical {
            let node = self.node(index);
            if !words.iter().all(|word| node.terms.contains(word)) {
                continue;
            }

            if exact.is_none() && node.name.eq_ignore_ascii_case(&term) {
                exact = Some(index);
            }
            if node.field()
                && node
                    .openalex_name
                    .is_some_and(|name| name.eq_ignore_ascii_case(&term))
            {
                native_field = Some(index);
            }

            matches.push(index);
        }

        // “Social Sciences” names a domain as well as the native field behind a different label.
        let Some(exact) = exact.or(native_field) else {
            return matches;
        };

        // Keep the exact code first, even when it occurs in other names.
        matches.retain(|&index| index != exact);
        matches.insert(0, exact);

        // A related result is a separate choice and never changes the matched route.
        if let Scope::Subject(subject) = self.node(exact).scope {
            for id in &subject.related {
                let related = self.by_id[id];
                if !matches.contains(&related) {
                    matches.push(related);
                }
            }
        }

        matches
    }
}

fn native_labels() -> HashMap<&'static str, &'static str> {
    let mut native_names: HashMap<_, _> = Taxonomy::bundled()
        .nodes()
        .iter()
        .map(|node| (node.code, node.name))
        .collect();

    native_names.extend(
        include_str!("../../data/openalex-topics.tsv")
            .lines()
            .filter_map(|row| row.split_once('\t')),
    );

    native_names
}

fn ordered_branches(
    nodes: &[BrowseNode],
    mut children: HashMap<Option<usize>, Vec<usize>>,
) -> Vec<usize> {
    let mut tree_order = Vec::new();
    let mut pending = Vec::from([None]);
    while let Some(parent) = pending.pop() {
        if let Some(index) = parent {
            tree_order.push(index);
        }

        if let Some(mut siblings) = children.remove(&parent) {
            siblings.sort_by_cached_key(|&index| nodes[index].name.to_lowercase());
            pending.extend(siblings.into_iter().rev().map(Some));
        }
    }

    tree_order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_tree_reaches_every_non_domain_subject_once() {
        let tree = BrowseTree::bundled();
        let visible = tree.visible(&tree.branches, "");
        let mut codes = HashSet::new();
        let mut visited = HashSet::new();

        for index in visible {
            let node = tree.node(index);
            assert!(codes.insert(node.code.to_lowercase()));
            assert!(node.parent.is_none_or(|parent| visited.contains(&parent)));
            assert!(tree.ancestors(index).count() < 3);
            assert_eq!(node.parent.is_none(), node.field());
            assert!(!node.domain());
            assert!(!node.folded());
            visited.insert(index);
        }

        assert_eq!(visited.len(), 415);
        let roots = tree.visible(&HashSet::new(), "");
        assert_eq!(roots.len(), 26);
        assert!(
            roots
                .iter()
                .map(|&index| tree.node(index).name.to_lowercase())
                .is_sorted()
        );

        for subject in Catalog::bundled().subjects() {
            let index = tree.index(subject.id).unwrap();
            let node = tree.node(index);
            assert_eq!(visited.contains(&index), !node.domain());
            if node.field() {
                let domain = tree.index(subject.parent.unwrap()).unwrap();
                assert!(tree.node(domain).domain());
                let full_name = node.openalex_name.unwrap();
                assert!(tree.visible(&HashSet::new(), full_name).contains(&index));
            }
        }
    }

    #[test]
    fn folded_topics_keep_their_native_filter_label_and_visible_parent() {
        let tree = BrowseTree::bundled();
        for topic in Catalog::bundled().topics() {
            let index = tree.index(topic.id).unwrap();
            let node = tree.node(index);

            assert_eq!(tree.index(topic.code), Some(index));
            assert_eq!(node.name, topic.name);
            assert_eq!(node.parent, tree.index(topic.parent));
            assert_eq!(
                node.route(Feed::Recent),
                Some(Route::OpenAlex(Some(topic.filter)))
            );
            assert_eq!(node.route(Feed::Hot), None);
        }
    }

    #[test]
    fn native_labels_and_codes_find_the_same_row_without_merging_related_scopes() {
        let tree = BrowseTree::bundled();
        let search = |term| tree.visible(&HashSet::new(), term);
        for (term, id) in [
            ("Hardware and Architecture", "d142"),
            ("Control and Systems Engineering", "d170"),
            ("Social Sciences", "d260"),
        ] {
            assert!(search(term).contains(&tree.index(id).unwrap()), "{term}");
        }

        for alias in ["phys.ACC", "physics.acc-ph", "PHYS.ACC"] {
            let index = search(alias)[0];
            assert_eq!(tree.node(index).id, "d377");
            assert_eq!(
                tree.node(index).route(Feed::Recent),
                Some(Route::Arxiv(Some("physics.acc-ph")))
            );
        }

        let cancer = search("mol.CR");
        assert_eq!(tree.node(cancer[0]).code, "mol.CR");
        assert_eq!(tree.node(cancer[1]).code, "med.ONC");
    }
}
