use std::collections::HashSet;

use dactyl::taxonomy::{Kind, Taxonomy};

#[test]
fn snapshot_contains_all_official_groups_archives_and_subjects() {
    let taxonomy = Taxonomy::official();
    let subjects = taxonomy.nodes();

    let groups: Vec<_> = subjects
        .iter()
        .filter(|node| node.kind == Kind::Group)
        .map(|node| node.name)
        .collect();
    assert_eq!(
        groups,
        [
            "Computer Science",
            "Economics",
            "Electrical Engineering and Systems Science",
            "Mathematics",
            "Physics",
            "Quantitative Biology",
            "Quantitative Finance",
            "Statistics",
        ]
    );

    let archives = subjects.iter().filter(|node| node.kind == Kind::Archive);
    assert_eq!(archives.count(), 13);

    let leaves: HashSet<_> = subjects
        .iter()
        .filter(|node| node.kind == Kind::Subject)
        .map(|node| node.code)
        .collect();
    assert_eq!(leaves.len(), 155);
    assert!(leaves.contains("cs.SY"));
    assert!(leaves.contains("eess.SY"));
    assert!(leaves.contains("quant-ph"));
}

#[test]
fn astrophysics_subcategories_have_the_official_order_and_parents() {
    let taxonomy = Taxonomy::official();
    let nodes = taxonomy.nodes();
    let (archive, astrophysics) = nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.code == "astro-ph")
        .unwrap();

    assert_eq!(nodes[astrophysics.parent.unwrap()].name, "Physics");
    assert_eq!(astrophysics.name, "Astrophysics");
    let children: Vec<_> = nodes
        .iter()
        .filter(|node| node.parent == Some(archive))
        .map(|node| node.code)
        .collect();
    assert_eq!(
        children,
        [
            "astro-ph.CO",
            "astro-ph.EP",
            "astro-ph.GA",
            "astro-ph.HE",
            "astro-ph.IM",
            "astro-ph.SR",
        ]
    );
}

#[test]
fn filtering_matches_names_codes_and_ancestors_case_insensitively() {
    let taxonomy = Taxonomy::official();

    for filter in ["ASTRO-PH.ga", "Galaxies", "Physics Galaxies"] {
        let names: Vec<_> = taxonomy
            .visible(&HashSet::new(), filter)
            .into_iter()
            .map(|index| taxonomy.nodes()[index].name)
            .collect();
        assert_eq!(
            names,
            ["Physics", "Astrophysics", "Astrophysics of Galaxies"]
        );
    }

    assert!(taxonomy.visible(&HashSet::new(), "nonexistent").is_empty());
}
