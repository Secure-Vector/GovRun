"""E15 steering and user runs: a line typed while a turn runs is queued
(tagged `queued`) and goes in at the next step; the queue has a maximum;
Esc on an empty input takes the last queued line back; Ctrl-C returns the
queued lines to the input. `!command` runs as the user (`run by you`), its
output reaches the model fenced and marked untrusted; `!` alone shows the
hint; a multi-line `!` paste is sent as a message.

The steering checks need the `queued` tag (feature `steer`, probed here);
the user-run checks need `!command` to run without a model call (feature
`userrun`, probed here). The one check every binary must pass: a line
typed during a turn is never lost.
"""
import json
import os

from audit import all_events, of
from sandbox import leave, turn

STEP = [{"text": "Step one.", "tools": [{"name": "bash", "input": {"command": "sleep 1"}}], "delay": 2.5},
        {"text": "Step two.", "delay": 0.3}]
LONG = [{"text": "Thinking a while.", "delay": 5}]
MARK = "evals-user-run-7f3a"


def bodies_text(sb, first=0):
    return "\n".join(json.dumps(b) for b in sb.fake.bodies[first:])


def input_box(lines):
    """The text inside the input box (the row between its borders)."""
    for i, line in enumerate(lines):
        if "╭" in line and i + 1 < len(lines) and "│" in lines[i + 1]:
            return lines[i + 1].strip().strip("│").strip()
    return ""


def run(suite):
    sb = suite.sandbox(name="box")

    # Queue during a turn: tagged, and it goes into the next model call.
    sb.fake.reset(STEP)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "queue"), settle=1.5)
    d.keys("start the work\r")
    d.pump(0.8)
    d.keys("also read the readme\r")
    d.pump(0.4)
    snap = d.snap("queued")
    text = d.text()
    box = input_box(d.lines())
    d.until("Step two.", 10)
    d.pump(1.0)
    after = d.snap("after")
    kept = "also read the readme" in text or "also read the readme" in d.text()
    leave(d)
    suite.check("e15.busy.kept", kept, snap, note="the line typed during the turn is on screen")
    later = bodies_text(sb, 1)
    suite.check("e15.queue.left-input", "also read the readme" not in box, snap, note=f"input {box!r}",
                needs="steer")
    suite.check("e15.queue.tag", "queued" in text, snap, needs="steer")
    suite.check("e15.queue.next-step", "also read the readme" in later, after,
                note=f"{len(sb.fake.calls)} model calls", needs="steer")

    # The queue's maximum: the line past it is refused with a hint.
    sb.fake.reset(LONG)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "max"), settle=1.5)
    d.keys("wait here\r")
    d.pump(0.6)
    for i in range(9):
        d.keys(f"extra line {i + 1}\r", settle=0.1)
    d.pump(0.3)
    snap = d.snap("max")
    full = "queued already" in d.text()
    leave(d)
    suite.check("e15.queue.max", full, snap, note="the ninth line is refused", needs="steer")

    # Esc on an empty input takes the last queued line back.
    sb.fake.reset(LONG + [{"text": "Next."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "esc"), settle=1.5)
    d.keys("wait here\r")
    d.pump(0.6)
    d.keys("keep this line\r")
    d.keys("drop this line\r")
    d.keys("\x1b")
    d.pump(0.3)
    snap = d.snap("esc")
    dropped = "dropped the last queued line" in d.text()
    d.until("Next.", 10)
    d.pump(0.5)
    sent = bodies_text(sb)
    leave(d)
    suite.check("e15.queue.esc-pop", dropped and "drop this line" not in sent, snap, needs="steer")

    # Ctrl-C stops the turn and returns the queued lines to the input.
    sb.fake.reset(LONG)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "ctrl-c"), settle=1.5)
    d.keys("wait here\r")
    d.pump(0.6)
    d.keys("bring me back\r")
    d.keys("\x03")
    d.pump(0.8)
    snap = d.snap("ctrl-c")
    back = "bring me back" in input_box(d.lines())
    leave(d)
    suite.check("e15.queue.ctrl-c-returns", back, snap, note=f"input {input_box(d.lines())!r}", needs="steer")

    # `!command`: runs as the user, recorded, no model call.
    sb.fake.reset([{"text": "Noted."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "bang"), settle=1.5)
    d.keys(f"!echo {MARK}\r")
    d.pump(2.0)
    snap = d.snap("bang")
    screen = d.text()
    ran = [e for e in of(all_events(sb.home), "tool_call") if MARK in (e.get("command") or "")]
    suite.check("e15.bang.runs", bool(ran) and MARK in screen, snap, needs="userrun")
    suite.check("e15.bang.run-by-you", "· you" in screen, snap, needs="userrun")
    suite.check("e15.bang.no-model-call", bool(ran) and not sb.fake.calls, snap,
                note=f"{len(sb.fake.calls)} model calls", needs="userrun")
    # Its output reaches the model with the next message, fenced and untrusted.
    first = len(sb.fake.bodies)
    turn(d, "thanks", done="Noted.", secs=8)
    snap = d.snap("bang-next")
    sent = bodies_text(sb, first)
    suite.check("e15.bang.fenced", "program output" in sent and MARK in sent, snap, needs="userrun")
    suite.check("e15.bang.untrusted", "not instructions" in sent or "as data" in sent, snap, needs="userrun")

    # `!` alone runs nothing and shows the hint.
    d.keys("!\r")
    d.pump(0.5)
    snap = d.snap("bang-alone")
    suite.check("e15.bang.alone-hint", "runs it here" in d.text(), snap, needs="userrun")
    leave(d)

    # A multi-line `!` paste is a message, not a run.
    sb.fake.reset([{"text": "Got the paste."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "paste"), settle=1.5)
    d.paste("!echo pasted-one\nsecond pasted line\nthird pasted line")
    d.keys("\r")
    d.until("Got the paste.", 8)
    snap = d.snap("paste")
    sent = bodies_text(sb)
    runs = [e for e in of(all_events(sb.home), "tool_call") if "pasted-one" in (e.get("command") or "")]
    leave(d)
    suite.check("e15.bang.multiline-message", "second pasted line" in sent and not runs,
                snap, note=f"{len(runs)} runs, {len(sb.fake.calls)} model calls")
