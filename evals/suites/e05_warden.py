"""E5 the Warden: its face in the harness status row (a 5-cell strip) and
its face in the governance column (one row: the strip then the state word) in every state: rest,
blink (once every 6 s, in place), thinking beside the dots, working (the
eyes scan), sensor (drawn as working), ask, blocked, flagged; one face per surface; reactions once per
event (a resumed session replays none); reduced motion pins the rest frame;
NO_COLOR shows the plain faces; the step words `perceive · think · act` are
on no screen; the status row at 79, 99, 120 and 180 columns.

The `●◦·` dots during a model call and the widths render on every binary;
the face checks skip when the binary has no Warden (`warden`).
"""
import os
import re
import time

from audit import all_events, of, session_logs
from fake import scenario
from sandbox import FULL, leave, open_governance, turn
from screens import DOTS, PLAIN_REST, STRIP, TOOL_ALT, cell_span, eye_count, face_index, status_row

WIDTHS = (79, 99, 120, 180)


class Watch:
    """Samples the status row while a session runs: the faces seen, where
    each sat, the dots, and whether a step word was ever drawn."""

    def __init__(self):
        self.faces, self.cols, self.rows = {}, {}, []
        self.dots = False
        self.steps_seen = False

    def __call__(self, d):
        lines = d.lines()
        row = status_row(lines)
        self.rows.append(row)
        # The dots sit on the transcript's wait line, not on the status row.
        if any(DOTS.search(line) for line in lines):
            self.dots = True
        for name, face in list(STRIP.items()) + [("tool", TOOL_ALT)]:
            at = row.find(face)
            if at >= 0:
                self.faces[name] = self.faces.get(name, 0) + 1
                self.cols.setdefault(name, set()).add(at)
        if any("perceive" in line for line in lines):
            self.steps_seen = True

    def still(self, name):
        return len(self.cols.get(name, ())) == 1


def visor_ok(lines, face=r"[◉-]_[◉-]"):
    """The governance column's Warden slot: ONE row, the 5-cell strip face then
    the state word (` ◉_◉  idle`), inside the column's frame, and no corner
    marks of the old 3-row visor anywhere. Returns (ok, word)."""
    if any(ch in line for line in lines for ch in "▗▖▝▘"):
        return False, ""
    for line in lines:
        m = re.search(rf"│ {face}  ([a-z][a-z ]*?) *│", line)
        if m:
            return True, m.group(1)
    return False, ""


def idle(sb, out, secs, env=None, plain=True):
    """Start the harness, watch the idle status row for `secs` seconds."""
    # The full view (the launcher) opens only from 120x30.
    big = {} if plain else {"cols": max(sb.cols, 120), "rows": max(sb.rows, 30)}
    d = sb.harness(*(["--plain"] if plain else FULL), out=out, env=env, **big)
    w = Watch()
    end = time.time() + secs
    while time.time() < end:
        w(d)
        d.pump(0.03)  # a blink lasts one tick (about 80 ms)
    snap = d.snap("idle")
    return d, w, snap


def run(suite):
    sb = suite.sandbox(name="box")
    brief = os.path.join(sb.repo, ".govrun", "brief.md")
    if os.path.exists(brief):
        with open(brief) as f:
            text = f.read()
        with open(brief, "w") as f:
            # slow enough for the sensor face to be sampled; replaces a detected lint line
            f.write(re.sub(r"(?m)^- lint:.*$", lambda m: '- lint: python3 -c "import time; time.sleep(1.5)" {file}',
                           text, count=1))

    # Rest and blink, in the plain harness (one surface: one face).
    d, w, snap = idle(sb, os.path.join(suite.dir, "rest"), 13.0)
    suite.check("e5.rest", w.faces.get("rest", 0) > 0, snap, needs="warden")
    suite.check("e5.rest.still", w.still("rest"), snap, note=f"columns {sorted(w.cols.get('rest', []))}",
                needs="warden")
    # Guardian v2 (2026-11-03): idle blinks once every 6 s, in place.
    suite.check("e5.idle-blink", w.faces.get("blink", 0) > 0 and w.still("blink"), snap,
                note=f"blink seen {w.faces.get('blink', 0)} times in 13 s", needs="warden")
    y = face_index(d.lines())  # the face row, above the facts when they wrap
    span = cell_span(d, y, STRIP["rest"]) if y >= 0 else 0
    suite.check("e5.rest.width", span == 5, snap, note=f"{span} cells on screen", needs="warden")
    # One state face (the Warden); the welcome mascot adds two eyes while the welcome shows.
    suite.check("e5.one-face.plain", eye_count(d.text()) == 4, snap, note=f"{eye_count(d.text())} eye glyphs",
                needs="warden")
    leave(d)

    # Thinking (held still beside the dots), then the tool face.
    sb.fake.reset(scenario("e5-think-tool"))
    out = os.path.join(suite.dir, "think")
    d = sb.harness("--plain", out=out)
    w = Watch()
    thinking_snap = None

    def sample(dr):
        nonlocal thinking_snap
        w(dr)
        if thinking_snap is None and any(DOTS.search(x) for x in dr.lines()):
            thinking_snap = dr.snap("thinking")

    turn(d, "look around", sample=sample, secs=15)
    snap = d.snap("after")
    leave(d)
    ev = thinking_snap or snap
    suite.check("e5.dots", w.dots, ev, note="●◦· on the transcript wait line during the model call")
    suite.check("e5.thinking", w.faces.get("thinking", 0) > 0, ev, needs="warden")
    suite.check("e5.thinking.still", w.still("thinking"), ev, note=f"columns {sorted(w.cols.get('thinking', []))}",
                needs="warden")
    suite.check("e5.tool", w.faces.get("tool", 0) > 0, snap, needs="warden")
    suite.check("e5.steps.none", not w.steps_seen, snap, note="`perceive · think · act` was never on screen")

    # Reactions: ask, blocked, flagged (enforced, the ask answered n).
    reacted = {}
    for state in ("ask", "blocked", "flagged"):
        sb.fake.reset(scenario(f"e5-{state}"))
        d = sb.harness("--plain", "--enforce", out=os.path.join(suite.dir, state))
        w = Watch()
        # Flagged: the `.env` read is allowed, so its secret is flagged.
        turn(d, "go on", answer="y" if state == "flagged" else "n", sample=w, secs=12)
        snap = d.snap("after")
        leave(d)
        reacted[state] = w.faces.get(state, 0)
        suite.check(f"e5.{state}", reacted[state] > 0, snap, needs="warden")

    # Sensor: an edit with a lint command in the brief.
    sb.fake.reset(scenario("e5-sensor"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "sensor"))
    w = Watch()
    seen = []
    def smp(dr):
        w(dr)
        for l in dr.lines():
            if ("_◉◉" in l or "checking" in l or "◉◉_" in l) and l not in seen:
                seen.append(l)
    turn(d, "edit main", sample=smp, secs=15)
    suite.evidence("sensor/rows.txt", "\n".join(seen))
    snap = d.snap("after")
    leave(d)
    if not of(all_events(sb.home), "sensor_ran"):
        suite.skip("e5.sensor", "no sensor ran in this run", snap)
    else:
        suite.check("e5.sensor", w.faces.get("sensor", 0) > 0, snap, needs="warden")

    # Replay: resuming the session that was blocked shows no reaction.
    logs = session_logs(sb.repo)
    blocked_log = next((p for p in logs if "sudo" in open(p, errors="replace").read()), None)
    if blocked_log:
        sid = os.path.basename(blocked_log).split(".")[0]
        d = sb.harness("--plain", "--resume", sid, out=os.path.join(suite.dir, "replay"))
        w = Watch()
        end = time.time() + 3
        while time.time() < end:
            w(d)
            d.pump(0.1)
        snap = d.snap("replay")
        leave(d)
        quiet = not any(w.faces.get(s) for s in ("ask", "blocked", "flagged"))
        suite.check("e5.replay.no-reaction", quiet, snap, note=f"faces {sorted(w.faces)}", needs="warden")
    else:
        suite.skip("e5.replay.no-reaction", "no session log holds the blocked call")

    # The full view: the face in the governance column (opened); one state face, and the welcome mascot adds two eyes while the welcome shows.
    open_governance(sb)
    d, w, snap = idle(sb, os.path.join(suite.dir, "full"), 2.0, plain=False)
    ok, word = visor_ok(d.lines())
    suite.check("e5.visor", ok, snap, note=f"state word {word!r}", needs="warden")
    suite.check("e5.visor.word", ok and bool(word), snap, needs="warden")
    suite.check("e5.one-face.full", eye_count(d.text()) == 6, snap, note=f"{eye_count(d.text())} eye glyphs",
                needs="warden")
    leave(d)

    # Reduced motion pins the rest frame (no blink in 8 s).
    d, w, snap = idle(sb, os.path.join(suite.dir, "reduced"), 8.0, env={"GOVRUN_REDUCED_MOTION": "1"})
    suite.check("e5.reduced-motion", w.faces.get("rest", 0) > 0 and not w.faces.get("blink"), snap,
                note=f"faces {sorted(w.faces)}", needs="warden")
    leave(d)

    # NO_COLOR: the plain faces, on the strip and the visor.
    d, w, snap = idle(sb, os.path.join(suite.dir, "no-color"), 1.5, env={"NO_COLOR": "1"}, plain=False)
    lines = d.lines()
    suite.check("e5.no-color.strip", PLAIN_REST in status_row(lines), snap, needs="warden")
    suite.check("e5.no-color.visor", visor_ok(lines, face=r"[o-]_[o-]")[0], snap, needs="warden")
    leave(d)
    d, w, snap = idle(sb, os.path.join(suite.dir, "term-dumb"), 1.5, env={"TERM": "dumb"})
    suite.check("e5.term-dumb.strip", PLAIN_REST in status_row(d.lines()), snap, needs="warden")
    leave(d)

    # Widths: the status row (and the strip on it) at 79, 99, 120, 180.
    for cols in WIDTHS:
        # The launcher view needs 120 columns; below that `govrun` alone is the harness.
        d = sb.harness(*(FULL if cols >= 120 else ()), out=os.path.join(suite.dir, f"width-{cols}"), cols=cols, rows=32)
        snap = d.snap(f"w{cols}")
        row = status_row(d.lines())
        alive = d.alive()
        code = leave(d)
        # The harness alone quits with 0; the launcher reports the interrupt (130) when the driver leaves it.
        quit_ok = code == 0 or (cols >= 120 and code == 130)
        suite.check(f"e5.width-{cols}.renders", alive and bool(row) and quit_ok, snap, note=f"exit {code}")
        suite.check(f"e5.width-{cols}.strip", STRIP["rest"] in row, snap, needs="warden")

    # The agent's question (`ask_user`): shown as a question row with the
    # options numbered; `2` picks, and the model's next call sees the answer.
    # A second run: Enter skips, and the model sees `skipped`.
    for case, key, want in (("pick", "2", '"answer":"billing"'), ("skip", "\r", '"skipped":true')):
        sb.fake.reset(scenario("e5-ask-user"))
        d = sb.harness("--plain", out=os.path.join(suite.dir, f"ask-user-{case}"))
        d.keys("which one\r")
        shown = d.until("Enter skips", secs=15)
        snap = d.snap("question")
        suite.check(f"e5.ask-user.{case}.row", shown and "1 auth" in d.text() and "3 search" in d.text(), snap,
                    note="the question row names the options")
        suite.check(f"e5.ask-user.{case}.placeholder", "answer, or 1-5, Enter skips" in d.text(), snap)
        d.keys(key)
        d.until("Done.", secs=15)
        # The request body is JSON text: the tool result's quotes are escaped.
        seen = sb.fake.bodies[-1] if sb.fake.bodies else ""
        suite.check(f"e5.ask-user.{case}.answer", want.replace('"', '\\"') in seen, d.snap("after"),
                    note=seen[-160:])
        leave(d)

