"""E31 remember: the model saves one fact with `remember`. The transcript
shows `remembered · gotcha · ...`, `/memory` lists it with `(agent)`, the
audit has one `remember` row (`remember · gotcha · "..."`), and `/undo`
retracts it (`undone · forgot gotcha · ...`), leaving the journal with no
live fact.
"""
import json
import os

from audit import audit_files, new_events, of
from fake import scenario
from sandbox import FULL, leave, open_governance, turn

FACT = "tests need the sandbox env"


def live_facts(sb):
    """The journal's live facts: the last line per id, retracted ones out."""
    path = os.path.join(sb.repo, ".govrun", "memory", "journal.jsonl")
    last = {}
    try:
        with open(path) as f:
            for line in f:
                line = line.strip()
                if line:
                    j = json.loads(line)
                    last[j["id"]] = j
    except FileNotFoundError:
        return []
    return [j for j in last.values() if not j.get("retracted")]


def run(suite):
    sb = suite.sandbox(name="remember")
    open_governance(sb)
    sb.fake.reset(scenario("e31-remember"))
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, out=os.path.join(suite.dir, "remember"), cols=160, rows=46)
    try:
        asks, done = turn(d, "remember that tests need the sandbox env", done="Remembered.", answer="y", secs=30)
        d.pump(1.0)
        snap = d.snap("remembered")
        facts = live_facts(sb)
        saved = len(facts) == 1 and facts[0].get("source", {}).get("agent") == "agent"
        suite.check("e31.saved", done and saved and f"remembered · gotcha · {FACT}" in d.text(), snap,
                    note=f"asks {asks}, done {done}, live facts {[f.get('text') for f in facts]}")

        d.keys("/memory\r")
        d.until(lambda t: "(agent)" in t, 10)
        snap = d.snap("memory")
        suite.check("e31.memory", f"gotcha · {FACT} (agent)" in d.text(), snap,
                    note="the /memory list names who saved the fact")
        d.keys("\x1b")
        d.pump(0.5)

        d.keys("/undo\r")
        d.until(lambda t: "undone · forgot gotcha" in t, 10)
        snap = d.snap("undone")
        suite.check("e31.undo", "undone · forgot gotcha" in d.text() and not live_facts(sb), snap,
                    note=f"live facts after /undo: {[f.get('text') for f in live_facts(sb)]}")
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("remember/events.json", evs)
    rows = [e for e in of(evs, "tool_call") if e.get("tool") == "remember"]
    suite.check("e31.audit.row", len(rows) == 1 and rows[0].get("command") == f'remember · gotcha · "{FACT}"', snap,
                note=f"remember rows: {[e.get('command') for e in rows]}")
