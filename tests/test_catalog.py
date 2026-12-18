import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path

# Load this checkout's generator even if a package named tools is installed.
GENERATOR = Path(__file__).resolve().parents[1] / "tools" / "taxonomy" / "catalog.py"
spec = importlib.util.spec_from_file_location("didakt_catalog", GENERATOR)
catalog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(catalog)


class CatalogTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = catalog.build()
        cls.routes = cls.data["routes"]
        cls.nodes = cls.data["nodes"]

    def subject(self, code):
        return self.nodes[self.data["codes"][code.casefold()]]

    def test_vertical_slice(self):
        ai = self.subject("cs.AI")
        self.assertEqual(ai["name"], "Artificial Intelligence")
        self.assertEqual(ai["native"]["openalex"], ["subfield:1702"])
        self.assertEqual(ai["native"]["arxiv"], ["cs.AI"])
        self.assertNotIn("comp.ai", self.data["codes"])

        learning = self.subject("cs.LG")
        self.assertEqual(learning["parent"], ai["id"])
        self.assertEqual(learning["native"]["arxiv"], ["cs.LG", "stat.ML"])
        self.assertFalse(learning["native"]["openalex"])

        cancer = self.subject("mol.CR")
        oncology = self.subject("med.ONC")
        self.assertIn(oncology["id"], cancer["related"])
        self.assertNotEqual(cancer["parent"], oncology["parent"])

        node = self.subject("astro.GA")
        for code in ("astro", "phys", "phySci"):
            node = self.nodes[node["parent"]]
            self.assertEqual(node["code"], code)

        self.assertIsNone(node["parent"])

    def test_fields_are_the_only_browse_roots_and_cover_every_descendant(self):
        fields = self.data["fields"]
        names = [self.nodes[key]["name"].lower() for key in fields]
        self.assertEqual(names, sorted(names))
        self.assertEqual(len(fields), 26)

        native = self.routes["openalex"]
        domains = {value for key, value in native.items() if key.startswith("domain:")}
        self.assertEqual(set(fields), {value for key, value in native.items() if key.startswith("field:")})
        for node in self.nodes.values():
            if node["id"] in domains:
                continue

            while node["id"] not in fields:
                node = self.nodes[node["parent"]]
            self.assertIn(node["parent"], domains)

    def test_short_codes_preserve_original_search_keys(self):
        aliases = self.data["aliases"]
        codes = self.data["codes"]
        self.assertTrue(codes.keys().isdisjoint(aliases))
        self.assertTrue(all(len(code) <= catalog.MAX_CODE_LENGTH for code in codes))

        for key, subject_id in self.routes["arxiv"].items():
            normalized = key.casefold()
            self.assertEqual(codes.get(normalized, aliases.get(normalized)), subject_id)

        examples = {
            "physics": "phys",
            "physics.acc-ph": "phys.ACC",
            "physics.app-ph": "phys.APP",
            "physics.ao-ph": "phys.AO",
            "astro-ph.GA": "astro.GA",
            "cond-mat.stat-mech": "cm.SM",
            "chemeng.CAT": "che.CAT",
            "math.GeoTop": "math.GEO",
        }
        for old, new in examples.items():
            self.assertEqual(aliases[old.casefold()], self.subject(new)["id"])

    def test_reject_alias_collisions(self):
        registry = self.registry_copy()
        aliases = registry / "aliases.tsv"
        original = aliases.read_text()

        for key in ("Phys", "PHYSICS", "Physics.Acc-Ph", "COMP.AI"):
            with self.subTest(key=key):
                aliases.write_text(original + f"{key}\td003\n")
                with self.assertRaisesRegex(ValueError, "alias|duplicate key"):
                    catalog.build(registry)

    def test_complete_bidirectional_lookup(self):
        self.assertEqual(set(self.routes), {"arxiv", "openalex"})
        self.assertEqual(len(self.routes["arxiv"]), 155)
        topics = [key for key in self.routes["openalex"] if key.startswith("topic:")]
        self.assertEqual(len(topics), 4516)

        for provider, routes in self.routes.items():
            for key, subject_id in routes.items():
                self.assertIn(key, self.nodes[subject_id]["native"][provider])

        for node in self.nodes.values():
            for provider, keys in node["native"].items():
                for key in keys:
                    self.assertEqual(self.routes[provider][key], node["id"])

        for key in topics:
            topic = self.nodes[self.routes["openalex"][key]]
            self.assertIsNone(topic["code"])
            self.assertTrue(self.nodes[topic["parent"]]["code"])

    def test_unknown_labels_have_no_invented_destination(self):
        self.assertIsNone(self.routes["openalex"].get("topic:Tunknown"))
        self.assertIsNone(self.routes["arxiv"].get("cs.UNKNOWN"))
        self.assertIsNone(self.routes.get("medrxiv"))

    def registry_copy(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        return shutil.copytree(catalog.REGISTRY, Path(directory.name) / "catalog")

    def test_assignments_are_independent_of_row_order(self):
        registry = self.registry_copy()
        for path in registry.glob("*.tsv"):
            header, *rows = path.read_text().splitlines()
            path.write_text("\n".join([header, *reversed(rows)]) + "\n")

        reordered = catalog.build(registry)
        self.assertEqual(self.data, reordered)
        self.assertEqual(catalog.review_html(self.data), catalog.review_html(reordered))

    def test_reject_invalid_assignments(self):
        registry = self.registry_copy()
        subjects = registry / "subjects.tsv"
        original = subjects.read_text()

        cases = [
            ("d003\td002", "d003\t", "Incomplete row"),
            ("d003\td002", "d003\td99999", "Invalid parent"),
            ("d004\td003", "d004\td004", "cycle"),
            ("d004\td003", "d004\td001", "Non-field"),
            ("d004\td003", "d004\t-", "Missing domain"),
            ("d004\td003", "d004\td013", "excessive depth"),
            ("d004\td003", "d003\td003", "duplicate key"),
            ("\tcs.LG\t", "\tCS.AI\t", "duplicate key"),
            ("\tcs.LG\t", "\tcomp.AI\t", "retired code"),
            ("\tcs.LG\t", "\tmath.IT\t", "shadows"),
            ("Machine Learning", "Artificial Intelligence", "duplicate key"),
            ("cs.LG,stat.ML", "cs.LG,cs.AI", "duplicate key"),
            ("cs.LG,stat.ML", "cs.LG", "Unmapped"),
            ("cs.LG,stat.ML", "cs.LG,stat.Old", "Unknown or retired"),
        ]
        for before, after, error in cases:
            with self.subTest(after=after):
                self.assertIn(before, original)
                subjects.write_text(original.replace(before, after, 1))
                with self.assertRaisesRegex(ValueError, error):
                    catalog.build(registry)


if __name__ == "__main__":
    unittest.main()
