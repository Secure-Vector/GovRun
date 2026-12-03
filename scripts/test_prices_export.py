"""Tests for prices_export.py: the published price file is derived from the
catalog, byte for byte.

Run: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

import json
import os
import tempfile
import unittest

from prices_export import build, render, check

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

CATALOG = """
[[model]]
id = "m-two"
provider = "zeta"
input_per_mtok = 2.0
output_per_mtok = 10
cache_read_per_mtok = 0.2
cache_write_per_mtok = 0.0
source_url = "https://example.com/z"
source_date = "2026-11-02"
key_env = "Z_KEY"

[[model]]
id = "m-one"
provider = "alpha"
input_per_mtok = 0.075
output_per_mtok = 0.3
cache_read_per_mtok = 0.0
cache_write_per_mtok = 0.0
source_url = "https://example.com/a"
source_date = "2026-11-25"

[[decision]]
id = "d-one"
provider = "alpha"
"""


class BuildTest(unittest.TestCase):
    def test_shape_and_only_model_rows(self):
        doc = build(CATALOG)
        self.assertEqual(doc["schema"], 1)
        self.assertEqual(doc["generated"], "2026-11-25")  # newest source date, not today
        self.assertIn("provider's own page is the authority", doc["authority"])
        self.assertEqual(sorted(doc["models"]), ["alpha", "zeta"])
        self.assertNotIn("d-one", doc["models"]["alpha"])
        row = doc["models"]["zeta"]["m-two"]
        self.assertEqual(
            row,
            {
                "input": 2.0,
                "output": 10.0,
                "cache_read": 0.2,
                "cache_write": 0.0,
                "source_url": "https://example.com/z",
                "source_date": "2026-11-02",
            },
        )
        self.assertNotIn("key_env", row)

    def test_render_is_deterministic(self):
        a = render(build(CATALOG))
        b = render(build(CATALOG))
        self.assertEqual(a, b)
        self.assertTrue(a.endswith("}\n"))
        self.assertLess(a.index('"alpha"'), a.index('"zeta"'))
        self.assertIn('"output": 10.0', a)
        self.assertEqual(json.loads(a)["models"]["alpha"]["m-one"]["input"], 0.075)

    def test_check_fails_when_stale(self):
        with tempfile.TemporaryDirectory() as d:
            cat = os.path.join(d, "catalog.toml")
            out = os.path.join(d, "prices.json")
            with open(cat, "w") as f:
                f.write(CATALOG)
            self.assertFalse(check(cat, out))  # missing
            with open(out, "w") as f:
                f.write(render(build(CATALOG)))
            self.assertTrue(check(cat, out))
            with open(cat, "w") as f:
                f.write(CATALOG.replace("input_per_mtok = 2.0", "input_per_mtok = 3.0"))
            self.assertFalse(check(cat, out))


class CommittedFileTest(unittest.TestCase):
    def test_prices_json_matches_the_catalog(self):
        cat = os.path.join(ROOT, "crates/govrun-provider/assets/catalog.toml")
        out = os.path.join(ROOT, "prices/prices.json")
        self.assertTrue(check(cat, out), "run python3 scripts/prices_export.py")


if __name__ == "__main__":
    unittest.main()
