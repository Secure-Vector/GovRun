"""E25 jobs: the agent starts a command that outlives the call (`job
start`), reads it twice and stops it. The audit has one `job` row per call
(the start with its command and folder, the reads and the stop with their
summaries), the governance column shows `job · start · <command> ·
allowed`, the reads bring the ticks to the model in pieces, and nothing of
the job is left running after the session.
"""
import os
import subprocess

from audit import audit_files, new_events, of
from fake import scenario
from sandbox import FULL, leave, open_governance

COMMAND = "sh -c 'for i in 1 2 3; do echo tick $i; sleep 1; done'"


def run(suite):
    sb = suite.sandbox(name="jobs")
    open_governance(sb)
    sb.fake.reset(scenario("e25-job"))
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, "--enforce", out=os.path.join(suite.dir, "job"), cols=160, rows=46)
    try:
        d.keys("start the ticker and watch it\r")
        d.until(lambda t: "Done." in t and "Ctrl-C stops" not in t, 30)
        d.pump(1.0)
        snap = d.snap("column")
        lines = d.lines()
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("job/events.json", evs)

    rows = [e for e in of(evs, "tool_call") if e.get("tool") == "job"]
    cmds = [e.get("command") or "" for e in rows]
    start = [e for e in rows if e.get("command") == COMMAND]
    suite.check("e25.audit.start", len(start) == 1 and len(start[0].get("paths") or []) == 1, snap,
                note=f"job rows: {cmds}")
    suite.check("e25.audit.reads", cmds.count("job · read · j1") == 2, snap, note=f"job rows: {cmds}")
    suite.check("e25.audit.stop", cmds.count("job · stop · j1") == 1, snap, note=f"job rows: {cmds}")
    allowed = [v for v in of(evs, "verdict") if v.get("verdict") == "allow"]
    suite.check("e25.audit.verdicts", len(allowed) >= 4, snap, note=f"{len(allowed)} allow verdicts")

    # The column clips a long row from the left: the start's row ends in
    # its command's last words, then `allowed`.
    col = [ln for ln in lines if "● job ·" in ln]
    suite.check("e25.column", any("done' · allowed" in ln for ln in col)
                and any("read · j1 · allowed" in ln or "ad · j1 · allowed" in ln for ln in col), snap,
                note=f"job rows: {[ln.strip()[-100:] for ln in col]}")

    # The reads came back in pieces: the first holds tick 1, a later one
    # tick 2 without tick 1.
    # A call may carry earlier results again: each result counts once.
    results = list(dict.fromkeys(r for c in sb.fake.calls for r in (c.get("tool_results") or [])))
    reads = [r for r in results if "bytes_new" in r]
    pieces = len(reads) == 2 and "tick 1" in reads[0] and "tick 2" in reads[1] and "tick 1" not in reads[1]
    suite.check("e25.read.pieces", pieces, snap, note=f"reads: {[r[:60] for r in reads]}")

    # Nothing of the job outlives the session.
    ps = subprocess.run(["ps", "-ax", "-o", "command="], capture_output=True, text=True).stdout
    suite.check("e25.no-orphan", "echo tick $i" not in ps, snap, note="no ticker left in ps")
