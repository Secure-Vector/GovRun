"""Tests for the licence check in third_party_notices.py (no cargo run).

Run: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

import unittest

from third_party_notices import allowed, npm_licence


class AllowedTest(unittest.TestCase):
    def test_simple_and_dual(self):
        self.assertTrue(allowed("MIT"))
        self.assertTrue(allowed("MIT OR Apache-2.0"))
        self.assertTrue(allowed("MIT/Apache-2.0"))
        self.assertTrue(allowed("Apache-2.0 WITH LLVM-exception"))

    def test_brackets_group(self):
        self.assertTrue(allowed("(MIT OR Apache-2.0) AND Unicode-3.0"))
        self.assertTrue(allowed("Apache-2.0 AND ISC"))
        self.assertFalse(allowed("GPL-3.0 AND (MIT OR Apache-2.0)"))
        self.assertFalse(allowed("(GPL-3.0 OR LGPL-2.1) AND MIT"))

    def test_disallowed_and_malformed(self):
        self.assertFalse(allowed("CDLA-Permissive-2.0"))
        self.assertFalse(allowed("GPL-3.0"))
        self.assertTrue(allowed("MIT OR GPL-3.0"))
        self.assertFalse(allowed("(MIT"))
        self.assertFalse(allowed("MIT AND"))
        self.assertFalse(allowed(""))


class NpmLicenceTest(unittest.TestCase):
    def test_string_object_and_legacy_array(self):
        self.assertEqual(npm_licence({"license": "MIT"}, "?"), "MIT")
        self.assertEqual(
            npm_licence({"license": {"type": "ISC", "url": "https://example.org"}}, "?"),
            "ISC",
        )
        self.assertEqual(
            npm_licence(
                {"licenses": [{"type": "MIT", "url": "u"}, {"type": "Apache-2.0", "url": "v"}]},
                "?",
            ),
            "MIT OR Apache-2.0",
        )
        self.assertEqual(npm_licence({"licenses": [{"type": "BSD-3-Clause"}]}, "?"), "BSD-3-Clause")
        self.assertTrue(allowed(npm_licence({"license": {"type": "MIT"}}, "?")))

    def test_missing_or_unusable_falls_back(self):
        self.assertEqual(npm_licence({}, "see the package"), "see the package")
        self.assertEqual(npm_licence({"license": {"url": "u"}}, "?"), "?")
        self.assertEqual(npm_licence({"license": 3, "licenses": []}, "?"), "?")


if __name__ == "__main__":
    unittest.main()
