# Offline taxonomy review

Run `just taxonomy` from the repository root with Python 3 and just installed.
The generator uses only the standard library and reads local files.

Each run replaces two files in the ignored `tools/taxonomy/output/` directory.

- `catalog.json` contains the subject tree, provider lookups, labels, codes and aliases.
- `Didakt-Unified-Tree.html` embeds the catalog in the `tools/taxonomy/catalog.html` template.
  Open the generated file in a browser to review the tree offline.

## Inputs

The provider snapshots are `data/arxiv-taxonomy.tsv` and `data/openalex-topics.tsv`.
They supply native keys, labels and the OpenAlex hierarchy.

Maintain the mappings by hand in `data/catalog/`. Preserve existing Didakt IDs when
updating snapshots. Regeneration reads these files without changing them.

- `subjects.tsv` assigns visible names, codes, parents, native filters and related subjects.
- `topics.tsv` assigns folded OpenAlex topics to stable IDs and parents.
- `aliases.tsv` keeps earlier codes searchable. The generator also indexes native arXiv codes.
- `retired.txt` reserves codes that must stay out of use.

## Checks

Run `python3 -B -m unittest discover -s tests -p test_catalog.py` from the repository root.
The tests check provider coverage, reverse lookups, code collisions, hierarchy constraints
and stability when rows are reordered. After edits, regenerate and review both outputs.
