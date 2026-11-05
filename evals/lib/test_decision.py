"""Unit tests for the decision model fake routes and `decision_env`.

Run: python3 -m unittest evals/lib/test_decision.py (from the repo root), or
python3 test_decision.py from evals/lib. Loopback only; no binary needed.
"""

import json
import os
import shutil
import sys
import tempfile
import unittest
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from fake import Fake  # noqa: E402
from sandbox import decision_env  # noqa: E402

JEV = {"model": "jev-latest", "state": "x", "questions": {
    "risk": {"type": "choice", "instructions": "i", "criteria": {"low": "a", "high": "b"}},
    "sev": {"type": "score", "instructions": "i", "criteria": ["a", "b", "c"]},
    "u": {"type": "noul", "instructions": "i"}}}
LUNA = {"model": "gpt-6-luna", "input": "x", "questions": [
    {"type": "choice", "name": "risk", "instructions": "i",
     "choices": [{"value": "low", "description": "a"}, {"value": "high", "description": "b"}]},
    {"type": "predicate", "name": "u", "instructions": "i"}]}


class FakeRoutes(unittest.TestCase):
    def setUp(self):
        self.fake = Fake([])

    def tearDown(self):
        self.fake.stop()

    def post(self, path, body, auth="Bearer fake-key-00000000", extra=None):
        headers = {"Content-Type": "application/json", **(extra or {})}
        if auth is not None:
            headers["authorization"] = auth
        req = urllib.request.Request(self.fake.url + path, data=json.dumps(body).encode(), headers=headers)
        try:
            with urllib.request.urlopen(req) as resp:
                return resp.status, json.loads(resp.read())
        except urllib.error.HTTPError as e:
            return e.code, None

    def test_default_answers_are_low(self):
        s, b = self.post("/v1/systemone", JEV)
        self.assertEqual(s, 200)
        self.assertEqual(b["answers"]["risk"]["choice"], "low")
        self.assertEqual(b["answers"]["risk"]["probabilities"]["low"], 0.94)
        self.assertEqual(b["answers"]["sev"]["score"], 0.0)
        self.assertEqual(b["answers"]["u"]["noul"], 0.06)
        s, b = self.post("/v1/decisions", LUNA)
        self.assertEqual(b["answers"][0]["choice"], "low")
        self.assertEqual(b["answers"][1], {"type": "predicate", "name": "u", "probability": 0.06})

    def test_modes_by_header_and_attribute(self):
        _, b = self.post("/v1/systemone", JEV, extra={"x-fake-decision": "high"})
        self.assertEqual((b["answers"]["risk"]["choice"], b["answers"]["sev"]["score"]), ("high", 2.0))
        _, b = self.post("/v1/decisions", LUNA, extra={"x-fake-decision": "refusal"})
        self.assertTrue(all(a["type"] == "refusal" for a in b["answers"]))
        self.fake.decision = "500"
        self.assertEqual(self.post("/v1/decisions", LUNA)[0], 500)
        calls = self.fake.calls
        self.assertEqual([c["path"] for c in calls], ["/v1/systemone", "/v1/decisions", "/v1/decisions"])
        self.assertEqual(calls[0]["questions"], ["risk", "sev", "u"])

    def test_a_missing_or_empty_bearer_key_is_401(self):
        for auth in (None, "Bearer ", "Bearer   ", "Basic abc", "fake-key"):
            self.assertEqual(self.post("/v1/systemone", JEV, auth=auth)[0], 401, auth)
            self.assertEqual(self.post("/v1/decisions", LUNA, auth=auth)[0], 401, auth)
        self.assertEqual(self.fake.calls, [])


class _Run:
    def __init__(self, stdout):
        self.stdout = stdout


class _Sb:
    """The parts of a Sandbox `decision_env` uses."""

    def __init__(self, root, url):
        self.config = os.path.join(root, "govrun", "config.toml")
        self.fake = type("F", (), {"url": url})()

    def run(self, *args):
        return _Run(f"config: {self.config} (exists)\n")

    def data_dir(self):
        return os.path.dirname(self.config)


class DecisionEnv(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="govrun-eval-decision-")

    def tearDown(self):
        shutil.rmtree(self.root, ignore_errors=True)

    def read(self, sb):
        with open(sb.config) as f:
            return f.read()

    def test_writes_one_table_and_returns_a_fake_key(self):
        sb = _Sb(self.root, "http://127.0.0.1:5000")
        env = decision_env(sb, "systemone")
        self.assertEqual(list(env), ["TYPESAFE_API_KEY"])
        env = decision_env(sb, "decisions")
        self.assertEqual(list(env), ["OPENAI_API_KEY"])
        text = self.read(sb)
        self.assertIn('base_url = "http://127.0.0.1:5000"', text)
        self.assertIn('base_url = "http://127.0.0.1:5000/v1"', text)
        # A second call for the same fake is a no-op, never a duplicate table.
        decision_env(sb, "systemone")
        self.assertEqual(self.read(sb).count('[models."jev-latest"]'), 1)

    def test_an_existing_table_for_another_url_fails_loudly(self):
        sb = _Sb(self.root, "http://127.0.0.1:5000")
        os.makedirs(os.path.dirname(sb.config))
        with open(sb.config, "w") as f:
            f.write('[models."jev-latest"]\nbase_url = "https://api.typesafe.ai"\n')
        with self.assertRaises(AssertionError):
            decision_env(sb, "systemone")
        self.assertNotIn("127.0.0.1", self.read(sb))

    def test_a_config_that_does_not_parse_is_never_written_to(self):
        sb = _Sb(self.root, "http://127.0.0.1:5000")
        os.makedirs(os.path.dirname(sb.config))
        with open(sb.config, "w") as f:
            f.write("[broken\n")
        with self.assertRaises(Exception):
            decision_env(sb, "systemone")
        self.assertEqual(self.read(sb), "[broken\n")

    def test_a_fake_off_loopback_is_refused(self):
        sb = _Sb(self.root, "http://10.0.0.5:5000")
        with self.assertRaises(AssertionError):
            decision_env(sb, "decisions")
        self.assertFalse(os.path.exists(sb.config))


if __name__ == "__main__":
    unittest.main()
