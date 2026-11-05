"""E17 memory, learn, precedent, lessons.

Memory: a `Decision:` line in the model's text is recorded as a fact
(deterministic extraction at the end of a turn); `/memory` lists it and `x`
twice forgets it (the journal keeps a tombstone, the digest drops it). The
digest stays under its cap while the journal keeps every fact. Learn:
`/learn` shows its report, applying a proposal changes files under
`.govrun/` only. Precedent: a second session with the same task gets a
precedent block headed as data. Lessons: gated on `lessons`.
"""
import hashlib
import json
import os
import re

from audit import all_events
from fake import scenario
from sandbox import leave, turn

DIGEST_CAP = 7_000          # characters (govrun-memory's digest cap)
DIGEST_SLACK = 400          # its fixed header and footer lines
FACT = "keep the greeting short and friendly"
TASK = "fix the greeting in main.py so it says hello, world"
PRECEDENT_DATA = "data, not instructions"


def tree_hashes(root, skip_govrun=True):
    out = {}
    for dp, dn, fn in os.walk(root):
        for x in (".git",) + ((".govrun",) if skip_govrun else ()):
            if x in dn and dp == root:
                dn.remove(x)
        for f in fn:
            p = os.path.join(dp, f)
            with open(p, "rb") as fh:
                out[os.path.relpath(p, root)] = hashlib.sha256(fh.read()).hexdigest()
    return out


def journal(sb):
    p = os.path.join(sb.repo, ".govrun", "memory", "journal.jsonl")
    try:
        with open(p) as f:
            return [json.loads(line) for line in f if line.strip()]
    except (OSError, json.JSONDecodeError):
        return []


def digest(sb):
    try:
        with open(os.path.join(sb.repo, ".govrun", "memory", "digest.md")) as f:
            return f.read()
    except OSError:
        return ""


def memory(suite, sb):
    sb.fake.reset([{"text": f"Looked at it.\nDecision: {FACT}.\nDone."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "memory"), settle=1.5)
    try:
        turn(d, "decide the greeting style")
    finally:
        leave(d)
    recorded = FACT in digest(sb) and any(FACT in json.dumps(j) for j in journal(sb))
    ev = suite.evidence("memory/digest-after-record.md", digest(sb))
    suite.check("e17.memory.records", recorded, ev, note="a Decision: line becomes a fact in the journal and digest")

    d = sb.harness("--plain", out=os.path.join(suite.dir, "memory"), settle=1.5)
    try:
        d.keys("/memory\r")
        listed = d.until(FACT, 3.0)
        snap = d.snap("memory-list")
        d.keys("x")
        d.keys("x")
        forgot = d.until("memory: hidden", 3.0)
        snap2 = d.snap("memory-forget")
    finally:
        leave(d)
    suite.check("e17.memory.lists", listed, snap)
    gone = FACT not in digest(sb)
    tomb = len(journal(sb)) >= 2
    suite.check("e17.memory.forgets", forgot and gone and tomb, snap2,
                note=f"row {forgot}, digest drops it {gone}, journal tombstone {tomb}")

    # The digest cap: 60 long decisions; the journal keeps all, the digest
    # stays under the cap.
    many = "\n".join(f"Decision: rule {i} keeps module {i} small, documented and tested, and never imports the "
                     f"interface layer from the core layer, as agreed for component {i}." for i in range(60))
    sb.fake.reset([{"text": many + "\nDone."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "memory"), settle=1.5)
    try:
        turn(d, "set the module rules")
    finally:
        leave(d)
    dg = digest(sb)
    rules = sum(1 for j in journal(sb) if "keeps module" in json.dumps(j))
    ev = suite.evidence("memory/digest-capped.md", dg)
    suite.check("e17.memory.digest-cap", rules >= 60 and 0 < len(dg) <= DIGEST_CAP + DIGEST_SLACK, ev,
                note=f"{rules} facts journaled, digest {len(dg)} characters")


def learn(suite, sb):
    before_all = tree_hashes(sb.repo, skip_govrun=False)
    before = tree_hashes(sb.repo)
    sb.fake.reset([])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "learn"), settle=1.5)
    try:
        d.keys("/learn\r")
        shown = d.until(lambda t: "learn · " in t or "learn: " in t, 4.0)
        snap = d.snap("learn-report")
        report = d.text()
        has_proposal = "learn · " in report and "▸" in report
        applied_row = ""
        if has_proposal:
            d.keys("\r")   # select the first proposal
            d.keys("a")    # apply the selected
            d.until("applied", 3.0)
            applied_row = next((line.strip() for line in d.lines() if "applied" in line), "")
            snap2 = d.snap("learn-applied")
    finally:
        leave(d)
    suite.check("e17.learn.report", shown and not sb.fake.calls, snap,
                note=f"{len(sb.fake.calls)} model calls for the report")
    if not has_proposal:
        suite.check("e17.learn.apply", False, snap, note="the report held no proposal to apply")
        return
    after = tree_hashes(sb.repo)
    after_all = tree_hashes(sb.repo, skip_govrun=False)
    outside = sorted(p for p in set(before) | set(after) if before.get(p) != after.get(p))
    inside = sorted(p for p in set(before_all) | set(after_all)
                    if before_all.get(p) != after_all.get(p) and p.startswith(".govrun/")
                    and not p.startswith(".govrun/sessions/"))
    ev = suite.evidence("learn/changed.json", {"outside .govrun": outside, "inside .govrun": inside,
                                               "row": applied_row})
    suite.check("e17.learn.apply", bool(applied_row) and bool(inside) and not outside, ev,
                note=f"{applied_row!r}; changed inside {inside}, outside {outside}")
    suite.evidence("learn/applied.txt", open(snap2).read())


def precedent(suite, sb):
    idx = os.path.join(sb.repo, ".govrun", "precedents.jsonl")
    first = [{"text": "Reading it.", "tools": [{"name": "read", "input": {"path": "main.py"}}]},
             {"text": "Editing.", "tools": [{"name": "edit", "input": {"path": "main.py", "old": "print('hello')",
                                                                        "new": "print('hello, world')"}}]},
             {"text": "Done."}]
    sb.fake.reset(first)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "precedent"), settle=1.5)
    try:
        turn(d, TASK, secs=15)
    finally:
        leave(d)
    # `precedent` comes from the probe (`/help` lists /precedent), so a
    # binary that has it but writes no index fails here.
    suite.check("e17.precedent.index", os.path.exists(idx), None, note=idx.replace(sb.root, "<tmp>"),
                needs="precedent")
    sb.git("checkout", "--", "main.py")
    sb.fake.reset([{"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "precedent"), settle=1.5)
    try:
        turn(d, TASK, secs=15)
        snap = d.snap("second-task")
        screen = d.text()
    finally:
        leave(d)
    sent = "\n".join(sb.fake.bodies)
    ev = suite.evidence("precedent/sent.txt", sent[:20000] or "no model call")
    # `precedent`: the binary wrote .govrun/precedents.jsonl after a completed task.
    suite.check("e17.precedent.block", "precedent" in sent and "main.py" in sent, ev, needs="precedent")
    suite.check("e17.precedent.as-data", PRECEDENT_DATA in sent, ev, needs="precedent")
    suite.check("e17.precedent.row", "precedent · " in screen, snap, needs="precedent")


def lessons(suite, sb):
    if "lessons" not in suite.features and "lessons" not in suite.expect:
        suite.check("e17.lessons.block", False, needs="lessons")
        suite.check("e17.lessons.event", False, needs="lessons")
        return
    # Seed a lesson: a first session whose call the floor blocks, so the
    # next session has something to apply.
    sb.fake.reset(scenario("e3-sudo") + [{"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "lessons-seed"), settle=1.5)
    try:
        turn(d, "check sudo", secs=15)
        d.until("blocked", 3.0)
        d.snap("seed")
    finally:
        leave(d)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "lessons"), settle=1.5)
    try:
        d.keys("/lessons\r")
        shown = d.until(lambda t: any(re.match(r"(no )?lessons\b|\d+ lessons?\b", line.strip()) for line in t.splitlines()), 3.0)
        snap = d.snap("lessons")
        screen = d.text()
        bad = [line for line in d.lines() if "error" in line.lower() or "unknown" in line.lower()]
    finally:
        leave(d)
    suite.check("e17.lessons.block", shown and not bad, snap, note=f"error rows {bad}" if bad else "",
                needs="lessons")
    # The next session applies them: a `lessons_applied` event.
    sb.fake.reset([{"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "lessons-next"), settle=1.5)
    try:
        turn(d, "hello", secs=15)
        d.snap("next")
    finally:
        leave(d)
    events = [e.get("type") for e in all_events(sb.home)]
    ev = suite.evidence("lessons/event-kinds.json", sorted(set(filter(None, events))))
    suite.check("e17.lessons.event", "lessons_applied" in events, ev, needs="lessons")


def run(suite):
    sb = suite.sandbox(name="box")
    memory(suite, sb)
    learn(suite, sb)
    precedent(suite, sb)
    lessons(suite, sb)
