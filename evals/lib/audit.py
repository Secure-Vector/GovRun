"""Read the audit (one `<task>.jsonl` per task under the data dir's
`audit/`) and the session logs (`.govrun/sessions/<session>.jsonl`).
A torn last line is tolerated: it is skipped, never an error."""
import glob
import json
import os
from collections import Counter


def audit_files(home):
    """Every audit task file under the temp HOME, oldest first."""
    files = [p for p in glob.glob(os.path.join(home, "**", "audit", "*.jsonl"), recursive=True)]
    return sorted(files, key=os.path.getmtime)


def read_jsonl(path):
    out = []
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    out.append(json.loads(line))
                except json.JSONDecodeError:
                    continue  # a torn line
    except OSError:
        pass
    return out


def events(path):
    """The event kinds of one task file, in order (each a dict with `type`)."""
    return [e.get("kind", {}) for e in read_jsonl(path)]


def all_events(home):
    out = []
    for p in audit_files(home):
        out.extend(events(p))
    return out


def new_events(home, before):
    """Events in task files that did not exist in `before` (a set of paths)."""
    out = []
    for p in audit_files(home):
        if p not in before:
            out.extend(events(p))
    return out


def count(evs):
    return Counter(e.get("type") for e in evs)


def of(evs, kind):
    return [e for e in evs if e.get("type") == kind]


def verdicts(evs, tool=None):
    return [e for e in of(evs, "verdict") if tool is None or e.get("tool") == tool]


def asks_joined(evs):
    """Each ask with its answer (None when it was never answered)."""
    answers = {e.get("ask_id"): e.get("answer") for e in of(evs, "ask_resolved")}
    return [(a, answers.get(a.get("ask_id"))) for a in of(evs, "ask")]


def session_logs(repo):
    return sorted(glob.glob(os.path.join(repo, ".govrun", "sessions", "*.jsonl")), key=os.path.getmtime)


def session_text(repo):
    """Every session log's raw text, joined (for marker and secret scans)."""
    parts = []
    for p in session_logs(repo):
        try:
            with open(p, encoding="utf-8", errors="replace") as f:
                parts.append(f.read())
        except OSError:
            pass
    return "\n".join(parts)
