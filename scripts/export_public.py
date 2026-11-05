#!/usr/bin/env python3
"""Clean public export of the repository, plus the hygiene check CI runs.

  python3 scripts/export_public.py --check
  python3 scripts/export_public.py --out <dir> [--git]

Standard library only.
"""

import argparse
import fnmatch
import os
import re
import subprocess
import sys

# Entries ending in "/" exclude a directory tree, entries with "*" match a file
# name anywhere, anything else is an exact path.
EXCLUDED = (
    "handoff/",  # local-only notes
    "CLAUDE.md",  # local-only file
    ".claude/",  # local-only state and summaries
    ".github/CODEOWNERS",  # not published
    "evals/results/",  # local eval run output
    ".govrun/",  # local run state
    "*.summary.md",  # local session summaries
    "scripts/export_private_terms.txt",  # local-only term list
)

# The three export files carry the patterns and fixtures by design, so the scan skips them by path.
SELF_SCANNED = (
    "scripts/export_public.py",
    "scripts/test_export_public.py",
    "scripts/export_allow.txt",
    "scripts/export_private_terms.txt",
)

ALLOWLIST = "scripts/export_allow.txt"
MAX_EXCERPT = 80

TERMS_FILE = "scripts/export_private_terms.txt"
# Used when the terms file is absent (the public tree); reveals nothing private.
MINIMAL_TERMS = ("handoff/", "Co-Authored-By: Claude", "Claude-Session:")
SECRET_RES = tuple(
    re.compile(p)
    for p in (
        r"sk-ant-[A-Za-z0-9_-]{8,}",
        r"sk-[A-Za-z0-9]{20,}",
        r"ghp_[A-Za-z0-9]{20,}",
        r"github_pat_[A-Za-z0-9_]{20,}",
        r"AKIA[0-9A-Z]{16}",
        r"xox[baprs]-[A-Za-z0-9-]{10,}",
        r"-----BEGIN [A-Z ]*PRIVATE KEY",
        r"AIza[0-9A-Za-z_-]{30,}",
    )
)
LOCAL_PATH_RE = re.compile(r"(?:/Users/|/home/)[^/\s]+/|C:\\Users\\[^\\\s]+\\")


def excluded(path):
    for e in EXCLUDED:
        if e.endswith("/"):
            if path.startswith(e):
                return True
        elif "*" in e:
            if fnmatch.fnmatch(os.path.basename(path), e):
                return True
        elif path == e:
            return True
    return False


def git_out(cwd, *args, text=True):
    return subprocess.run(
        ["git", *args], cwd=cwd, check=True, capture_output=True, text=text
    ).stdout


def repo_root():
    return git_out(".", "rev-parse", "--show-toplevel").strip()


def tracked(root):
    """(mode, path, blob bytes) for each tracked file at HEAD that the export keeps."""
    raw = git_out(root, "ls-tree", "-r", "-z", "HEAD", text=False)
    for entry in raw.split(b"\0"):
        if not entry:
            continue
        meta, path = entry.split(b"\t", 1)
        mode, kind, _sha = meta.decode().split()
        path = path.decode()
        if kind != "blob" or excluded(path):
            continue
        yield mode, path, git_out(root, "show", "HEAD:" + path, text=False)


def load_allow(root):
    entries = []
    p = os.path.join(root, ALLOWLIST)
    if not os.path.exists(p):
        return entries
    with open(p, encoding="utf-8") as f:
        for raw in f:
            line = raw.split(" # ", 1)[0].strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split(":", 2)
            if len(parts) == 3:
                entries.append(tuple(parts))
    return entries


def load_terms(root):
    p = os.path.join(root, TERMS_FILE)
    if not os.path.exists(p):
        return MINIMAL_TERMS
    with open(p, encoding="utf-8") as f:
        terms = [l.strip() for l in f if l.strip() and not l.lstrip().startswith("#")]
    return tuple(terms) or MINIMAL_TERMS


def scan(path, data, allow, terms=MINIMAL_TERMS):
    """Findings (path, line_no, rule, excerpt) for one file; binary files are skipped."""
    if path in SELF_SCANNED:
        return []
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return []
    found = []
    fenced = False
    markdown = path.endswith(".md")
    for n, line in enumerate(text.splitlines(), 1):
        if markdown and line.lstrip().startswith("```"):
            fenced = not fenced
            continue
        hits = []
        if any(t in line for t in terms):
            hits.append("private-ref")
        if any(r.search(line) for r in SECRET_RES):
            hits.append("secret")
        if LOCAL_PATH_RE.search(line) and not (markdown and fenced):
            hits.append("local-path")
        for rule in hits:
            if any(p == path and r == rule and s in line for p, r, s in allow):
                continue
            found.append((path, n, rule, line.strip()[:MAX_EXCERPT]))
    return found


def report(findings):
    for path, n, rule, ex in findings:
        print(f"{path}:{n}: {rule}: {ex}")


def check(root):
    allow, terms = load_allow(root), load_terms(root)
    findings, count = [], 0
    for _mode, path, data in tracked(root):
        count += 1
        findings += scan(path, data, allow, terms)
    if findings:
        report(findings)
        return 1
    print(f"export hygiene: {count} files clean")
    return 0


def export(root, out, with_git):
    out = os.path.abspath(out)
    if os.path.exists(out):
        print(f"error: {out} already exists", file=sys.stderr)
        return 1
    real_root = os.path.realpath(root)
    parent = os.path.realpath(os.path.dirname(out))
    if parent == real_root or parent.startswith(real_root + os.sep):
        print("error: output must be outside the repository", file=sys.stderr)
        return 1
    allow, terms = load_allow(root), load_terms(root)
    findings, count = [], 0
    for mode, path, data in tracked(root):
        dest = os.path.join(out, path)
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        if mode == "120000":
            os.symlink(data.decode(), dest)
            continue
        if mode == "160000":
            continue
        with open(dest, "wb") as f:
            f.write(data)
        os.chmod(dest, 0o755 if mode == "100755" else 0o644)
        count += 1
    # Scan what was actually written, not what was meant to be written.
    for dirpath, _dirs, files in os.walk(out):
        for name in files:
            full = os.path.join(dirpath, name)
            if os.path.islink(full):
                continue
            with open(full, "rb") as f:
                findings += scan(os.path.relpath(full, out).replace(os.sep, "/"), f.read(), allow, terms)
    if findings:
        report(findings)
        print(f"export hygiene: {len(findings)} findings; output kept at {out}", file=sys.stderr)
        return 1
    if with_git:
        git_out(out, "init", "-q")
        git_out(out, "add", "-A")
        git_out(out, "commit", "-q", "-m", "GovRun 0.1.0 public tree")
    print(f"{count} files written to {out}")
    return 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--out")
    ap.add_argument("--git", action="store_true")
    a = ap.parse_args(argv)
    if a.check == bool(a.out):
        ap.error("use exactly one of --check or --out <dir>")
    if a.git and not a.out:
        ap.error("--git needs --out")
    root = repo_root()
    return check(root) if a.check else export(root, a.out, a.git)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
