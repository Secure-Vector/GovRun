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



WCAT = {
    "openai": {"key_env": "OPENAI_API_KEY", "models": ["o-chat", "o-resp1", "o-resp2"],
               "wires": {"o-chat": "chat", "o-resp1": "responses", "o-resp2": "responses"}},
    "groq": {"key_env": "GROQ_API_KEY", "models": ["g1"]},
}


class WireAndToolsTest(unittest.TestCase):
    def test_wire_filter(self):
        env = {"OPENAI_API_KEY": "k", "GROQ_API_KEY": "k"}
        self.assertEqual(s.plan(WCAT, env, provider="openai", all_models=True, wire="responses"),
                         [("openai", "o-resp1"), ("openai", "o-resp2")])
        self.assertEqual(s.plan(WCAT, env, provider="openai", wire="responses"), [("openai", "o-resp1")])
        self.assertEqual(s.plan(WCAT, env, wire="chat"), [("openai", "o-chat"), ("groq", "g1")])
        self.assertEqual(s.plan(WCAT, env, model="o-chat", wire="responses"), [])
        self.assertEqual(s.plan(WCAT, {}, provider="openai", all_models=True, wire="responses"), [])

    def test_bundled_responses_rows(self):
        c = s.load_catalog()
        rows = s.plan(c, {"OPENAI_API_KEY": "k"}, provider="openai", all_models=True, wire="responses")
        self.assertEqual(len(rows), 11)
        self.assertIn(("openai", "gpt-6.1-sol"), rows)
        self.assertNotIn(("openai", "gpt-5.4-mini"), rows)

    def test_usage_from_the_audit(self):
        import json, os, tempfile
        home = tempfile.mkdtemp()
        d = os.path.join(home, "data", "audit")
        os.makedirs(d)
        rows = [{"type": "model_call", "input_tokens": 9000, "cache_read_tokens": 6000,
                 "cache_write_tokens": 2000, "output_tokens": 300, "cost_usd": 0.0224},
                {"type": "verdict", "tool": "read"},
                {"type": "model_call", "input_tokens": 100, "output_tokens": 5, "cost_usd": 0.001}]
        with open(os.path.join(d, "a.jsonl"), "w") as f:
            f.write("\n".join(json.dumps(r) for r in rows) + "\nnot json\n")
        t = s.usage_totals(home)
        self.assertEqual((t["calls"], t["input"], t["cache_read"], t["cache_write"], t["output"]),
                         (2, 9100, 6000, 2000, 305))
        self.assertAlmostEqual(t["cost"], 0.0234)
        self.assertEqual(s.read_calls(home), 1)
        zero = s.usage_totals(tempfile.mkdtemp())
        self.assertEqual(s.usage_delta(zero, t)["input"], 9100)
        line = s.format_usage(t)
        self.assertIn("cache write 2000", line)
        self.assertIn("cost $0.023400", line)
        import shutil
        shutil.rmtree(home)

    def test_tools_sends_nothing_without_a_key(self):
        import io, os, contextlib
        old = os.environ.pop("OPENAI_API_KEY", None)
        try:
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = s.main(["--provider", "openai", "--wire", "responses", "--all-models", "--tools",
                               "--binary", "/nonexistent"])
        finally:
            if old is not None:
                os.environ["OPENAI_API_KEY"] = old
        self.assertEqual(code, 0)
        self.assertIn("nothing was sent", out.getvalue())

    def test_twice_needs_tools(self):
        import io, contextlib
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(s.main(["--twice"]), 2)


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
