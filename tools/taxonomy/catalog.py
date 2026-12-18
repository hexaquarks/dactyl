"""Build the proposed Didakt subject map and standalone review from local snapshots."""

import argparse
import csv
import json
import re
from pathlib import Path

DATA = Path(__file__).resolve().parents[2] / "data"
REGISTRY = DATA / "catalog"
MAX_DEPTH = 4
MAX_CODE_LENGTH = 8
MISSING = "-"


def rows(path):
    with path.open(encoding="utf-8") as source:
        reader = csv.DictReader(source, delimiter="\t")
        for row in reader:
            if None in row or not all(row.values()):
                raise ValueError(
                    f"Incomplete row in {path.name} at line {reader.line_num}"
                )

            yield row


def values(cell):
    return [] if cell == MISSING else cell.split(",")


def register(index, key, value):
    if not key or key in index:
        raise ValueError(f"Empty or duplicate key: {key!r}")

    index[key] = value


def snapshots():
    labels = {"arxiv": {}, "openalex": {}}
    parents = {}
    levels = ("domain", "field", "subfield", "topic")
    path = []

    for line in (DATA / "openalex-topics.tsv").read_text().splitlines()[1:]:
        key, name = line.split("\t")
        depth = levels.index(key.split(":")[0])
        if depth > len(path):
            raise ValueError(f"Missing ancestor for {key}")

        path = path[:depth]
        parents[key] = path[-1] if path else None
        register(labels["openalex"], key, name)
        path.append(key)

    for line in (DATA / "arxiv-taxonomy.tsv").read_text().splitlines()[1:]:
        kind, key, name = line.split("\t")
        if kind == "subject":
            register(labels["arxiv"], key, name)

    return labels, parents


def validate_links(nodes, parents, routes):
    for subject_id, node in nodes.items():
        parent = node["parent"]
        if parent and (parent not in nodes or not nodes[parent]["code"]):
            raise ValueError(f"Invalid parent of {subject_id}: {parent}")

        if len(node["related"]) != len(set(node["related"])):
            raise ValueError(f"Duplicate relation for {subject_id}")

        for other in node["related"]:
            if (
                other == subject_id
                or other not in nodes
                or subject_id not in nodes[other]["related"]
            ):
                raise ValueError(f"Invalid related pair: {subject_id}, {other}")

        ancestor = parent
        depth = 1
        while ancestor:
            depth += 1
            if depth > MAX_DEPTH or ancestor not in nodes:
                raise ValueError(f"Orphan, cycle or excessive depth at {subject_id}")

            ancestor = nodes[ancestor]["parent"]

    for key, native_parent in parents.items():
        expected = routes["openalex"].get(native_parent)
        if nodes[routes["openalex"][key]]["parent"] != expected:
            raise ValueError(f"Unexpected OpenAlex parent for {key}")


def read_node(row, labels, routes):
    subject_id = row["id"]
    if not re.fullmatch(r"d[0-9]+", subject_id):
        raise ValueError(f"Invalid Didakt ID: {subject_id}")

    native = {
        "arxiv": values(row.get("arxiv", MISSING)),
        "openalex": values(row["openalex"]),
    }
    if not any(native.values()):
        raise ValueError(f"No native filter for {subject_id}")

    for provider, keys in native.items():
        for key in keys:
            if key not in labels[provider]:
                raise ValueError(f"Unknown or retired {provider} filter: {key}")

            register(routes[provider], key, subject_id)

    if "code" in row:
        name = row["name"]
    else:
        if not row["openalex"].startswith("topic:"):
            raise ValueError(f"Only topics may be folded: {subject_id}")

        name = labels["openalex"][row["openalex"]]

    return {
        "id": subject_id,
        "parent": None if row["parent"] == MISSING else row["parent"],
        "name": name,
        "code": row.get("code"),
        "native": native,
        "related": values(row.get("related", MISSING)),
    }


def visible_codes(nodes, retired):
    codes = {}
    names = {}
    for subject_id, node in nodes.items():
        code = node["code"]
        if code is None:
            continue

        if (
            len(code) > MAX_CODE_LENGTH
            or not re.fullmatch(r"[A-Za-z][A-Za-z0-9.-]*", code)
            or code.casefold() in retired
        ):
            raise ValueError(f"Invalid or retired code: {code}")

        register(codes, code.casefold(), subject_id)
        register(names, " ".join(node["name"].casefold().split()), subject_id)

    return codes


def searchable_aliases(registry, nodes, codes, arxiv, retired):
    aliases = {}
    for row in rows(registry / "aliases.tsv"):
        code = row["code"].casefold()
        subject_id = row["id"]
        if subject_id not in nodes or not nodes[subject_id]["code"]:
            raise ValueError(f"Invalid alias destination: {subject_id}")

        if code in retired or code in codes:
            raise ValueError(f"Retired or conflicting alias: {code}")

        register(aliases, code, subject_id)

    # Native arXiv codes stay searchable even when a shorter code is displayed.
    for key, subject_id in arxiv.items():
        code = key.casefold()
        if code in retired or codes.get(code, subject_id) != subject_id:
            raise ValueError(f"Code shadows arXiv filter: {key}")

        if code not in codes:
            register(aliases, code, subject_id)

    return aliases


def browse_fields(nodes, openalex):
    domains = {value for key, value in openalex.items() if key.startswith("domain:")}
    fields = {value for key, value in openalex.items() if key.startswith("field:")}
    for subject_id, node in nodes.items():
        if node["parent"] is None and subject_id not in domains:
            raise ValueError(f"Missing domain or field ancestor for {subject_id}")

        if node["parent"] in domains and subject_id not in fields:
            raise ValueError(f"Non-field directly under a domain: {subject_id}")

    return sorted(fields, key=lambda subject_id: nodes[subject_id]["name"].lower())


def build(registry=REGISTRY):
    labels, parents = snapshots()
    routes = {provider: {} for provider in labels}
    nodes = {}

    # IDs and codes are editorial assignments. Never renumber from snapshot order.
    for filename in ("subjects.tsv", "topics.tsv"):
        for row in rows(registry / filename):
            node = read_node(row, labels, routes)
            register(nodes, node["id"], node)

    retired = (registry / "retired.txt").read_text().casefold().splitlines()
    codes = visible_codes(nodes, retired)

    for provider, keys in labels.items():
        missing = keys.keys() - routes[provider].keys()
        if missing:
            raise ValueError(f"Unmapped {provider} filters: {sorted(missing)}")

    aliases = searchable_aliases(registry, nodes, codes, routes["arxiv"], retired)
    validate_links(nodes, parents, routes)

    return {
        "nodes": nodes,
        "fields": browse_fields(nodes, routes["openalex"]),
        "routes": routes,
        "codes": codes,
        "aliases": aliases,
        "labels": labels,
    }


def review_html(catalog):
    template = Path(__file__).with_name("catalog.html").read_text()
    payload = json.dumps(catalog, sort_keys=True, ensure_ascii=False).replace(
        "<", r"\u003c"
    )
    return template.replace("CATALOG_DATA", payload)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--html", type=Path)
    args = parser.parse_args()

    catalog = build()
    args.output.write_text(json.dumps(catalog, indent=2, sort_keys=True) + "\n")
    if args.html:
        args.html.write_text(review_html(catalog))


if __name__ == "__main__":
    main()
