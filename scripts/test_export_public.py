"""Tests for export_public.py (throwaway git repositories, no network).

Run: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

import os
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "export_public.py")
ENV = dict(
    os.environ,
    GIT_AUTHOR_NAME="t",
    GIT_AUTHOR_EMAIL="t@example.com",
    GIT_COMMITTER_NAME="t",
    GIT_COMMITTER_EMAIL="t@example.com",
)


def git(cwd, *args):
    return subprocess.run(
        ["git", *args], cwd=cwd, env=ENV, check=True, capture_output=True, text=True
    ).stdout


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="exportpub-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.repo = os.path.join(self.tmp, "repo")
        os.mkdir(self.repo)
        git(self.repo, "init", "-q")

    terms = True  # fixtures carry a terms file unless a test turns it off

    def commit(self, files, executable=()):
        if self.terms:
            files = {"scripts/export_private_terms.txt": "PRIVWIKI\nPRIVTERM\n", **files}
        for rel, data in files.items():
            p = os.path.join(self.repo, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "wb") as f:
                f.write(data if isinstance(data, bytes) else data.encode())
            if rel in executable:
                os.chmod(p, 0o755)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "fixture")

    def run_script(self, *args):
        return subprocess.run(
            [sys.executable, SCRIPT, *args],
            cwd=self.repo,
            env=ENV,
            capture_output=True,
            text=True,
        )


class CheckTest(Fixture):
    def test_clean_repo_passes(self):
        self.commit({"a.txt": "hello\n"})
        r = self.run_script("--check")
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("export hygiene: 1 files clean", r.stdout)

    def test_minimal_terms_fire_without_terms_file(self):
        self.terms = False
        self.commit({"a.txt": "see handoff/x\nPRIVWIKI is not in the minimal set\n"})
        r = self.run_script("--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("a.txt:1: private-ref:", r.stdout)
        self.assertNotIn("a.txt:2", r.stdout)

    def test_excluded_paths_not_scanned(self):
        self.commit(
            {
                "ok.txt": "fine\n",
                "handoff/x.md": "sk-ant-abcdefgh12345678\n",
                ".claude/s.md": "/home/someone/x\n",
                "CLAUDE.md": "PRIVWIKI\n",
                "evals/results/r.txt": "ghp_" + "a" * 24 + "\n",
                "run.summary.md": "PRIVWIKI\n",
            }
        )
        r = self.run_script("--check")
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("1 files clean", r.stdout)

    def assert_rule(self, line, rule):
        self.commit({"src/f.txt": "x\n" + line + "\n"})
        r = self.run_script("--check")
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("src/f.txt:2: " + rule + ":", r.stdout)

    def test_private_ref(self):
        self.assert_rule("see the PRIVWIKI page", "private-ref")

    def test_secret(self):
        self.assert_rule("key = AKIA" + "A" * 16, "secret")

    def test_local_path(self):
        self.assert_rule("open /home/bob/project/x", "local-path")

    def test_local_path_in_fence_is_ok_for_markdown(self):
        self.commit({"d.md": "```\ncd /home/bob/x\n```\n"})
        self.assertEqual(self.run_script("--check").returncode, 0)

    def test_excerpt_capped(self):
        self.commit({"f.txt": "PRIVWIKI " + "z" * 200 + "\n"})
        line = self.run_script("--check").stdout.splitlines()[0]
        self.assertLessEqual(len(line.split("private-ref: ", 1)[1]), 80)

    def test_allowlist_matches_path_and_rule(self):
        tok = "sk-ant-" + "FAKE" * 4
        self.commit(
            {
                "a.rs": "let t = \"" + tok + "\";\n",
                "b.rs": "let t = \"" + tok + "\";\n",
                "scripts/export_allow.txt": "# c\n\na.rs:secret:FAKEFAKE # fake\n",
            }
        )
        r = self.run_script("--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("b.rs:1: secret", r.stdout)
        self.assertNotIn("a.rs", r.stdout)

    def test_binary_skipped_and_tilde_path_ok(self):
        self.commit(
            {
                "i.png": b"\x89PNG\r\n\x1a\n\xff\xfe/home/someone/ PRIVWIKI",
                "n.md": "use ~/.govrun/config and ~/code\n",
            }
        )
        self.assertEqual(self.run_script("--check").returncode, 0)


class OutTest(Fixture):
    def test_refuses_existing_dir(self):
        self.commit({"a.txt": "x\n"})
        out = os.path.join(self.tmp, "exists")
        os.mkdir(out)
        self.assertEqual(self.run_script("--out", out).returncode, 1)

    def test_refuses_dir_inside_repo(self):
        self.commit({"a.txt": "x\n"})
        r = self.run_script("--out", os.path.join(self.repo, "sub", "out"))
        self.assertEqual(r.returncode, 1)
        self.assertFalse(os.path.exists(os.path.join(self.repo, "sub")))

    def test_writes_kept_files_and_exec_bit(self):
        self.commit(
            {"bin/run.sh": "#!/bin/sh\n", "a.txt": "x\n", "handoff/h.md": "h\n"},
            executable=("bin/run.sh",),
        )
        out = os.path.join(self.tmp, "out")
        r = self.run_script("--out", out)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(os.access(os.path.join(out, "bin/run.sh"), os.X_OK))
        self.assertFalse(os.access(os.path.join(out, "a.txt"), os.X_OK))
        self.assertFalse(os.path.exists(os.path.join(out, "handoff")))
        self.assertIn(out, r.stdout)

    def test_own_scripts_kept_and_terms_file_excluded(self):
        self.commit(
            {
                "scripts/export_public.py": "PRIVWIKI sk-ant-abcdefgh12345678\n",
                "scripts/test_export_public.py": "PRIVWIKI\n",
                "scripts/export_allow.txt": "PRIVWIKI\n",
                "a.txt": "x\n",
            }
        )
        out = os.path.join(self.tmp, "out")
        r = self.run_script("--out", out)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for f in ("export_public.py", "test_export_public.py", "export_allow.txt"):
            self.assertTrue(os.path.exists(os.path.join(out, "scripts", f)), f)
        self.assertFalse(os.path.exists(os.path.join(out, "scripts/export_private_terms.txt")))

    def test_git_one_commit_no_remote(self):
        self.commit({"a.txt": "x\n"})
        out = os.path.join(self.tmp, "out")
        r = self.run_script("--out", out, "--git")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(git(out, "rev-list", "--count", "HEAD").strip(), "1")
        self.assertEqual(git(out, "log", "-1", "--format=%s").strip(), "GovRun 0.1.0 public tree")
        self.assertEqual(git(out, "remote").strip(), "")

    def test_written_tree_scan_fails_and_keeps_output(self):
        # A finding that --check on HEAD would also see; the written tree must fail too.
        self.commit({"a.txt": "PRIVTERM\n"})
        out = os.path.join(self.tmp, "out")
        r = self.run_script("--out", out)
        self.assertEqual(r.returncode, 1)
        self.assertIn("a.txt:1: private-ref", r.stdout)
        self.assertTrue(os.path.exists(os.path.join(out, "a.txt")))


if __name__ == "__main__":
    unittest.main()
