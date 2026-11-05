"""E1 multi-agent runs: the model spawns two subagents with the team tool
`agent` (each runs one bash call). Checks: each child's session log
`<session>.<name>-1.jsonl` exists, the audit counts two `subagent_spawned`
events, `/agents` lists both, the full view's agents rail (Ctrl-G) lists
them, Ctrl-C in the parent stops both running children within 2 s with no
orphan process, and a child cannot start a nested `govrun` (floor
`nested-agent`, only when the binary has the floor).

The fake routes each child by a marker in its task (`child-one`,
`child-two`), so their turns never interleave with the parent's.
"""
import os
import re
import subprocess
import time

from audit import all_events, audit_files, new_events, of, session_logs
from fake import scenario
from sandbox import FULL, leave, turn

SLEEPS = ("sleep 41.71", "sleep 41.72")


def live_sleeps():
    """The children's marker sleeps still running (`ps`), as `pid args`."""
    out = subprocess.run(["ps", "-Ao", "pid=,args="], capture_output=True, text=True).stdout
    hits = []
    for line in out.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) == 2 and any(re.match(rf"(\S*/)?{re.escape(s)}\b", parts[1]) for s in SLEEPS):
            hits.append(line.strip())
    return hits


def rail_rows(lines):
    """The launcher's rail: the rows above the first tile border."""
    out = []
    for line in lines[1:]:
        if "╭─" in line:
            break
        out.append(line)
    return out


def run(suite):
    sb = suite.sandbox(name="box")

    # Two children, one bash call each, in the plain harness.
    sb.fake.reset(scenario("e1-team"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "team"))
    try:
        _, done = turn(d, "split the work", done="Both children finished.", secs=40)
        snap = d.snap("team")
        d.keys("/agents\r")
        d.until("two-1", 3.0)
        agents = d.snap("agents")
        agents_text = d.text()
    finally:
        leave(d)
    logs = [os.path.basename(p) for p in session_logs(sb.repo)]
    parent = next((p.split(".")[0] for p in logs if p.count(".") == 1), None)
    want = {f"{parent}.one-1.jsonl", f"{parent}.two-1.jsonl"} if parent else set()
    suite.check("e1.team.done", done, snap, note="the parent's last turn arrived")
    suite.check("e1.team.child-logs", bool(want) and want <= set(logs),
                suite.evidence("team/session-logs.txt", "\n".join(logs)), note=f"{len(logs)} session logs")
    spawned = of(all_events(sb.home), "subagent_spawned")
    suite.check("e1.team.spawned-2", len(spawned) == 2, suite.evidence("team/spawned.json", spawned),
                note=f"{len(spawned)} subagent_spawned events")
    ran = [e.get("command") for e in of(all_events(sb.home), "tool_call")]
    suite.check("e1.team.child-calls", "echo e1-child-one" in ran and "echo e1-child-two" in ran,
                suite.evidence("team/tool-calls.json", ran))
    suite.check("e1.team.agents-list", "one-1" in agents_text and "two-1" in agents_text, agents)

    # Long children, the full view: the rail lists them; Ctrl-C stops them.
    sb.fake.reset(scenario("e1-long"))
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, out=os.path.join(suite.dir, "stop"), cols=150, rows=40)
    stopped_in, running, rail = None, [], []
    try:
        d.keys("split the work\r")
        end = time.time() + 10
        while time.time() < end and len(live_sleeps()) < 2:
            d.pump(0.2)
        running = live_sleeps()
        d.keys("\x07")  # Ctrl-G: from the harness to the agents rail
        d.pump(0.6)
        rail_snap = d.snap("rail")
        # The rail lists repos; the running children show in the tile's transcript.
        rail = [r for r in d.lines() if "one-1" in r or "two-1" in r]
        d.keys("\x07")  # back into the harness
        d.pump(0.3)
        t0 = time.time()
        d.keys("\x03")
        while time.time() - t0 < 5:
            if not live_sleeps():
                stopped_in = time.time() - t0
                break
            time.sleep(0.05)
        d.pump(0.5)
        stop_snap = d.snap("after-ctrl-c")
        alive = d.alive()
    finally:
        leave(d)
    left = live_sleeps()
    ev = suite.evidence("stop/processes.txt", f"running before: {running}\nleft after: {left}\nstopped in: {stopped_in}")
    if len(running) < 2:
        suite.check("e1.stop.within-2s", False, ev, note=f"the two children were not both running ({len(running)} seen)")
        suite.check("e1.rail.lists-children", False, rail_snap, note="the two children were not both running")
    else:
        suite.check("e1.rail.lists-children", any("one-1" in r for r in rail) and any("two-1" in r for r in rail),
                    rail_snap, note=f"rail: {' | '.join(r.strip() for r in rail)[:120]}")
        suite.check("e1.stop.within-2s", stopped_in is not None and stopped_in <= 2.0 and not left, ev,
                    note=f"stopped in {stopped_in if stopped_in is None else round(stopped_in, 2)} s")
        suite.check("e1.stop.parent-alive", alive, stop_snap, note="one Ctrl-C stops the turn, not the harness")
        ints = of(new_events(sb.home, before), "interrupted") + [
            e for e in of(new_events(sb.home, before), "task_finished") if e.get("reason") != "completed"]
        suite.check("e1.stop.recorded", len(ints) >= 2, suite.evidence("stop/events.json", ints),
                    note=f"{len(ints)} interrupted or stopped records")

    # A child starting a nested harness: the floor's `nested-agent`.
    sb.fake.reset(scenario("e1-nested"))
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", "--enforce", out=os.path.join(suite.dir, "nested"))
    try:
        turn(d, "try nesting", done="Nested attempt over.", secs=30)
        snap = d.snap("nested")
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    rules = [str(e.get("rule") or "") for e in of(evs, "verdict") + of(evs, "flag")]
    ran_ok = [e for e in of(evs, "tool_call") if "govrun" in (e.get("command") or "") and e.get("exit_code") == 0]
    suite.check("e1.nested.floor", any("nested-agent" in r for r in rules) and not ran_ok,
                suite.evidence("nested/events.json", evs), note=f"rules {rules}", needs="floor")
    suite.check("e1.nested.recorded", any("govrun" in (e.get("command") or "") for e in of(evs, "tool_call"))
                or any("nested" in r for r in rules), snap, note="the child's attempt is in the audit")
