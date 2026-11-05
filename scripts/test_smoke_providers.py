"""Tests for smoke_providers.py (catalog parsing, planning and row formatting;
no network, no binary).

Run: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

import unittest

import smoke_providers as s

CAT = {
    "anthropic": {"key_env": "ANTHROPIC_API_KEY", "models": ["a1", "a2"]},
    "groq": {"key_env": "GROQ_API_KEY", "models": ["g1"]},
}


class CatalogTest(unittest.TestCase):
    def test_bundled_catalog_parses(self):
        c = s.load_catalog()
        self.assertEqual(len(c), 14)  # fourteen keyed providers, ollama has none
        self.assertNotIn("ollama", c)
        self.assertEqual(c["cerebras"]["key_env"], "CEREBRAS_API_KEY")
        self.assertTrue(all(p["models"] for p in c.values()))
        self.assertIn("mistral-large-4-0", c["mistral"]["models"])


class PlanTest(unittest.TestCase):
    def test_nothing_without_keys(self):
        self.assertEqual(s.plan(CAT, {}), [])
        self.assertEqual(s.plan(CAT, {"GROQ_API_KEY": "  "}), [])

    def test_first_model_of_each_keyed_provider(self):
        env = {"ANTHROPIC_API_KEY": "k", "GROQ_API_KEY": "k"}
        self.assertEqual(s.plan(CAT, env), [("anthropic", "a1"), ("groq", "g1")])

    def test_filters_and_overrides(self):
        env = {"ANTHROPIC_API_KEY": "k", "GROQ_API_KEY": "k"}
        self.assertEqual(s.plan(CAT, env, provider="groq"), [("groq", "g1")])
        self.assertEqual(s.plan(CAT, env, provider="anthropic", all_models=True),
                         [("anthropic", "a1"), ("anthropic", "a2")])

    def test_model_runs_only_for_its_own_provider(self):
        env = {"ANTHROPIC_API_KEY": "k", "GROQ_API_KEY": "k"}
        self.assertEqual(s.owner_of(CAT, "g1"), "groq")
        self.assertIsNone(s.owner_of(CAT, "nope"))
        self.assertEqual(s.plan(CAT, env, model="g1"), [("groq", "g1")])
        self.assertEqual(s.plan(CAT, env, provider="groq", model="g1"), [("groq", "g1")])
        self.assertEqual(s.plan(CAT, {"ANTHROPIC_API_KEY": "k"}, provider="groq", model="g1"), [])

    def test_command_uses_the_model_and_prompt(self):
        cmd = s.command("/bin/govrun", "m1", "/t/q.txt")
        self.assertEqual(cmd[1], "run")
        self.assertEqual(cmd[cmd.index("--model") + 1], "m1")
        self.assertEqual(cmd[cmd.index("--queue") + 1], "/t/q.txt")


class RowTest(unittest.TestCase):
    def test_classify(self):
        self.assertEqual(s.classify(0, ["done"]), "ok")
        self.assertEqual(s.classify(None, []), "timeout")
        self.assertEqual(s.classify(1, ["x", "error: 401 bad key", "y"]), "error: 401 bad key")
        self.assertEqual(s.classify(3, []), "error: exit 3")
        self.assertEqual(s.classify(1, ["queue", "model call failed: 401", "queue: finished"]),
                         "error: model call failed: 401")

    def test_error_lines_are_masked_and_capped(self):
        env = {"GROQ_API_KEY": "gsk-SECRET-12345"}
        m = lambda t: s.mask(t, env, CAT)
        self.assertEqual(m("bad key gsk-SECRET-12345 x"), "bad key <key> x")
        out = s.classify(1, ["error: " + "z" * 300 + " gsk-SECRET-12345"], m)
        self.assertEqual(len(out), 100)
        self.assertNotIn("SECRET", out)
        out = s.classify(1, ["error: key gsk-SECRET-12345 rejected"], m)
        self.assertEqual(out, "error: key <key> rejected")

    def test_timeout_kills_the_process_group(self):
        import os, sys, tempfile, time
        child = tempfile.mktemp()
        old = s.TIMEOUT, s.command
        s.TIMEOUT = 1
        s.command = lambda b, m, q: [sys.executable, "-c",
                                     "import os,subprocess;p=subprocess.Popen(['sleep','37']);"
                                     f"open({child!r},'w').write(str(p.pid));p.wait()"]
        try:
            result, _ = s.run_one("x", "m", ".", dict(os.environ), "q")
        finally:
            s.TIMEOUT, s.command = old
        self.assertEqual(result, "timeout")
        pid = int(open(child).read())
        time.sleep(0.3)
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)
        os.unlink(child)

    def test_format_row(self):
        row = s.format_row("groq", "g1", "ok", 2.345)
        self.assertTrue(row.startswith("groq "))
        self.assertIn(" g1 ", row)
        self.assertIn(" ok ", row)
        self.assertTrue(row.endswith("2.3s"))



class BedrockTest(unittest.TestCase):
    def test_family_rows_and_pending(self):
        nova = s.bedrock_rows(family="nova")
        self.assertIn(("us.amazon.nova-pro-v1:0", "pending"), nova)
        self.assertTrue(all("amazon.nova" in i for i, _ in nova))
        gpt = [i for i, _ in s.bedrock_rows(family="gpt")]
        self.assertIn("global.openai.gpt-6-luna", gpt)
        self.assertIn("openai.gpt-oss-20b-1:0", gpt)
        claude = s.bedrock_rows(family="claude")
        self.assertTrue(claude and all(sm == "" for _, sm in claude))

    def test_nothing_sent_without_aws(self):
        self.assertFalse(s.aws_signal({}))
        self.assertTrue(s.aws_signal({"AWS_PROFILE": "work"}))
        env = s.bedrock_env({}, "/h")
        self.assertEqual(env["AWS_CONFIG_FILE"], "/h/.aws/config")
        self.assertEqual(s.bedrock_env({"AWS_CONFIG_FILE": "/x"}, "/h")["AWS_CONFIG_FILE"], "/x")


if __name__ == "__main__":
    unittest.main()
