"""E4 sessions: start, Ctrl-C mid-turn, `/quit`, restart and `--resume`
the same session, `kill -9` mid-turn then reopen (a torn last line
tolerated, no duplicate task), the terminal closed under it (exit 0
within 3 s, lock gone, resume works), two harnesses in one repo at once, the
launcher with 4 tiles (start and stop each; restart when the binary has
it), `--no-auto` and `GOVRUN_NO_AUTO` (newer binary), the terminal title
set and restored, the exit lines, and a temp HOME left clean except the
audit and the config.
"""
import os
import re
import time

from audit import audit_files, new_events, of, session_logs
from fake import scenario
from sandbox import launch_tiles, leave, native_border, turn
from screens import status_row

OSC_TITLE = re.compile(rb"\x1b\][02];([^\x07\x1b]*)(\x07|\x1b\\)")
TITLE_POP = (b"\x1b[23;0t", b"\x1b[23;2t", b"\x1b[23t")
ERROR_WORDS = re.compile(r"\b(panicked|corrupt|invalid json|cannot parse)\b", re.I)


def input_box(lines):
    for i, line in enumerate(lines):
        if "╭" in line and i + 1 < len(lines) and "│" in lines[i + 1]:
            return lines[i + 1].strip().strip("│").strip()
    return ""


def to_rail(d):
    """From typing into a tile to the launcher's rail (Ctrl-G toggles)."""
    if "Ctrl-G agents" in d.lines()[-1]:
        d.keys("\x07", settle=0.3)


def session_id(sb, before):
    new = [p for p in session_logs(sb.repo) if p not in before and os.path.basename(p).count(".") == 1]
    return os.path.basename(new[-1]).split(".")[0] if new else None


def titles(raw):
    return [m.group(1).decode("utf-8", "replace") for m in OSC_TITLE.finditer(raw)]


def run(suite):
    sb = suite.sandbox(name="box")
    feats = suite.features
    if "--no-auto" in sb.run("launch", "--help").stdout:
        feats.add("noauto")
    out = os.path.join(suite.dir, "sessions")

    # Start, Ctrl-C mid-turn, a next prompt still works, /quit.
    sb.fake.reset(scenario("e4-slow"))
    logs_before, audit_before = set(session_logs(sb.repo)), set(audit_files(sb.home))
    t0 = time.time()
    d = sb.harness("--plain", out=out, settle=0.1)
    started = d.until(lambda t: bool(status_row(t.splitlines())), 5.0)
    start_s = time.time() - t0
    try:
        d.keys("first slow task\r")
        running = d.until("Enter queues the next message", 3.0)
        d.pump(0.8)
        d.keys("\x03")
        stopped = running and d.until(lambda t: "Enter queues the next message" not in t, 4.0)
        snap_c = d.snap("ctrl-c")
        alive = d.alive()
        sb.fake.reset([{"text": "Second answer."}])
        _, second = turn(d, "second task", done="Second answer.", secs=8)
        snap_q = d.snap("before-quit")
    finally:
        code = leave(d)
    raw_plain, after = bytes(d.raw), d.after_text()
    evs = new_events(sb.home, audit_before)
    sid = session_id(sb, logs_before)
    suite.check("e4.start", started, snap_c, note=f"status row in {start_s:.1f} s")
    suite.check("e4.ctrl-c.stops-turn", stopped and alive, snap_c, note="the turn ends, the harness stays")
    suite.check("e4.ctrl-c.recorded", bool(of(evs, "interrupted")), suite.evidence("sessions/events.json", evs))
    suite.check("e4.ctrl-c.next-prompt", second, snap_q)
    suite.check("e4.quit.exit-0", code == 0, suite.evidence("sessions/after.txt", after), note=f"exit {code}")
    suite.check("e4.quit.exit-lines", bool(re.search(r"agent \S+ \([0-9a-f]{8}\) · ", after)) and "audit " in after,
                suite.evidence("sessions/after.txt", after))

    # Restart and resume the same session: the history goes to the model.
    if not sid:
        suite.check("e4.resume.history", False, note="no session log was written for the first session")
    else:
        sb.fake.reset([{"text": "Resumed answer."}])
        log = os.path.join(sb.repo, ".govrun", "sessions", sid + ".jsonl")
        size0, logs0 = os.path.getsize(log), set(session_logs(sb.repo))
        d = sb.harness("--plain", "--resume", sid, out=os.path.join(suite.dir, "resume"))
        try:
            _, got = turn(d, "third task", done="Resumed answer.", secs=8)
            snap = d.snap("resume")
        finally:
            leave(d)
        msgs = sb.fake.calls[0]["messages"] if sb.fake.calls else 0
        suite.check("e4.resume.history", got and msgs >= 3, snap, note=f"{msgs} messages in the first call")
        grew = os.path.getsize(log) > size0 and set(session_logs(sb.repo)) == logs0
        suite.check("e4.resume.same-log", grew, suite.evidence("resume/log.txt", f"{log}\n{size0} -> {os.path.getsize(log)}"),
                    note="the resumed turn appends to the same session log")

    # kill -9 mid-turn, a torn last line, then reopen.
    sb.fake.reset(scenario("e4-slow"))
    logs_before, audit_before = set(session_logs(sb.repo)), set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "kill"))
    d.keys("killed mid task\r")
    d.until("Enter queues the next message", 3.0)
    d.pump(0.5)
    d.kill()
    d.close()
    kid = session_id(sb, logs_before)
    killed = [p for p in audit_files(sb.home) if p not in audit_before]
    if not kid:
        suite.check("e4.kill.reopen", False, note="the killed session left no session log")
    else:
        with open(os.path.join(sb.repo, ".govrun", "sessions", kid + ".jsonl"), "a") as f:
            f.write('{"t":"assistant","turn":9,"blocks":[{"Text":"torn')
        sb.fake.reset([{"text": "After the kill."}])
        d = sb.harness("--plain", "--resume", kid, out=os.path.join(suite.dir, "kill"))
        try:
            text = d.text()
            _, got = turn(d, "go on", done="After the kill.", secs=8)
            snap = d.snap("reopened")
            errors = [line for line in d.lines() if ERROR_WORDS.search(line)]
        finally:
            leave(d)
        suite.check("e4.kill.reopen", got and not errors, snap, note=f"error rows {errors}")
        suite.check("e4.kill.no-duplicate-prompt", text.count("killed mid task") <= 1 and
                    d.text().count("killed mid task") <= 1, snap)
        agents = sb.run("agents").stdout
        ids = [os.path.basename(p).split(".")[0][:8] for p in killed]
        dup = [i for i in ids if agents.count(i) > 1]
        suite.check("e4.kill.no-duplicate-task", bool(ids) and not dup, suite.evidence("kill/agents.txt", agents),
                    note=f"killed task {ids}, duplicated {dup}")

    # The terminal dies (its window closed): the session ends within 3 s
    # with exit 0, its lock goes, and resuming it works.
    sb.fake.reset([{"text": "Before the hang-up."}])
    logs_before = set(session_logs(sb.repo))
    hout = os.path.join(suite.dir, "hangup")
    d = sb.harness("--plain", out=hout)
    _, before_ok = turn(d, "hang-up task", done="Before the hang-up.", secs=8)
    snap = d.snap("before-hangup")
    hid = session_id(sb, logs_before)
    t0 = time.time()
    try:
        os.close(d.fd)
    except OSError:
        pass
    d.fd = -1
    hcode = d.wait_exit(3.5)
    took = time.time() - t0
    if hcode is None:
        d.kill()
    lock = os.path.join(sb.repo, ".govrun", "sessions", f"{hid}.jsonl.lock") if hid else ""
    suite.check("e4.hangup.ends", before_ok and hcode == 0 and took <= 3.0, snap,
                note=f"exit {hcode} {took:.1f} s after the terminal closed")
    suite.check("e4.hangup.lock-gone", bool(hid) and not os.path.exists(lock), snap, note=lock)
    if not hid:
        suite.check("e4.hangup.resume", False, note="no session log was written")
    else:
        sb.fake.reset([{"text": "After the hang-up."}])
        d = sb.harness("--plain", "--resume", hid, out=hout)
        try:
            _, got = turn(d, "go on", done="After the hang-up.", secs=8)
            snap = d.snap("resumed")
            refused = "already open" in d.text()
        finally:
            leave(d)
        suite.check("e4.hangup.resume", got and not refused, snap, note="the terminal died, resume works")

    # Two harnesses in one repo at once.
    sb.fake.reset([])
    logs_before, audit_before = set(session_logs(sb.repo)), set(audit_files(sb.home))
    a = sb.harness("--plain", out=os.path.join(suite.dir, "two", "a"))
    b = sb.harness("--plain", out=os.path.join(suite.dir, "two", "b"))
    try:
        a.keys("task from a\r")
        b.keys("task from b\r")
        ok_a = a.until("Done.", 10)
        ok_b = b.until("Done.", 10)
        snap = b.snap("b")
        a.snap("a")
    finally:
        code_a, code_b = leave(a), leave(b)
    new_audit = [p for p in audit_files(sb.home) if p not in audit_before]
    new_logs = [p for p in session_logs(sb.repo) if p not in logs_before]
    suite.check("e4.two.both-finish", ok_a and ok_b and code_a == 0 and code_b == 0, snap,
                note=f"exits {code_a}, {code_b}")
    suite.check("e4.two.separate-records", len(new_audit) == 2 and len(new_logs) == 2,
                suite.evidence("two/files.txt", "\n".join(new_audit + new_logs)))

    # The launcher: four tiles, stop each, restart when present, quit.
    sb.fake.reset(scenario("e4-tiles"))
    audit_before = set(audit_files(sb.home))
    d, native = launch_tiles(sb, os.path.join(suite.dir, "launcher"), 4)
    try:
        to_rail(d)
        four = d.snap("four")
        rail = d.lines()[1]
        d.keys("?", settle=0.5)
        # The key list row: the key, spaces, then `restart: ...`.
        restart_key = next((m.group(1) for m in (re.search(r"(?:^|[│\s])(\S)\s{2,}restart\b", line)
                                                  for line in d.lines()) if m), None)
        d.keys("\x1b", settle=0.3)
        stops = 0
        for _ in range(12):
            finished = [e for e in of(new_events(sb.home, audit_before), "task_finished")
                        if e.get("reason") == "stopped_by_you"]
            if len(finished) >= 4:
                break
            d.keys("x", settle=1.0)
            stops += 1
        stopped = d.snap("stopped")
        restarted = None
        if restart_key:
            n0 = len(of(new_events(sb.home, audit_before), "task_started"))
            d.keys(restart_key, settle=2.0)
            restarted = len(of(new_events(sb.home, audit_before), "task_started")) > n0
            d.snap("restarted")
        d.keys("q")
        code = d.wait_exit(5.0)
        if code is None and restarted:
            # A restarted agent is running: `q` asks once, the second `q` quits.
            d.snap("quit-ask")
            d.keys("q")
            code = d.wait_exit(5.0)
    finally:
        if d.alive():
            d.quit()
        else:
            d.close()
    finished = [e for e in of(new_events(sb.home, audit_before), "task_finished") if e.get("reason") == "stopped_by_you"]
    suite.check("e4.launcher.four-tiles", all(f"tile {i}" in rail for i in range(1, 5)), four, note=rail.strip()[:100])
    suite.check("e4.launcher.native", all(native), four, note=f"native engine on screen per tile: {native}")
    suite.check("e4.launcher.stop-each", len(finished) == 4, stopped, note=f"{len(finished)} stopped with {stops} x")
    suite.check("e4.launcher.restart", bool(restarted), stopped, note=f"key {restart_key!r}: a new task started",
                needs="restart")
    suite.check("e4.launcher.quit", code == 0 and d.after_text().count("stopped by you") >= 4,
                suite.evidence("launcher/after.txt", d.after_text()), note=f"exit {code}")

    # --no-auto and GOVRUN_NO_AUTO: the form, not the harness, opens first.
    saved = sb.env.pop("GOVRUN_NO_AUTO", None)
    try:
        for label, args, env in (("flag", ("launch", "--no-auto"), None), ("env", ("launch",), {"GOVRUN_NO_AUTO": "1"}),
                                 ("default", ("launch", "--engine", "govrun"), None)):
            if "noauto" not in feats:
                suite.skip(f"e4.no-auto.{label}", "binary lacks noauto") if "noauto" not in suite.expect else \
                    suite.check(f"e4.no-auto.{label}", False, needs="noauto")
                continue
            d = sb.harness(*args, env=env, out=os.path.join(suite.dir, "no-auto"), cols=150, rows=40)
            try:
                form = "Enter launches" in d.text()
                native = native_border(d.text()) if label == "default" else True
                snap = d.snap(label)
            finally:
                d.quit()
            suite.check(f"e4.no-auto.{label}", form if label != "default" else (not form and native), snap,
                        needs="noauto")
    finally:
        if saved is not None:
            sb.env["GOVRUN_NO_AUTO"] = saved

    # The terminal title: set while running, restored at exit.
    seen = titles(raw_plain)
    if seen:
        feats.add("title")
    ev = suite.evidence("sessions/titles.txt", "\n".join(seen) or "no title sequence")
    suite.check("e4.title.set", any("govrun" in t.lower() for t in seen), ev, needs="title")
    last_set = max((m.end() for m in OSC_TITLE.finditer(raw_plain)), default=0)
    restored = any(p in raw_plain[last_set:] for p in TITLE_POP) or (seen and seen[-1] == "")
    suite.check("e4.title.restored", restored, ev, needs="title")

    # The temp HOME holds only the audit and the config.
    data = sb.data_dir() or ""
    allowed = (os.path.join(data, "audit") + os.sep, os.path.join(data, "config.toml"), sb.user_config)
    extra = [p for p in sb.files_under(sb.home) if not p.startswith(allowed)]
    suite.check("e4.home.clean", bool(data) and not extra, suite.evidence("home-files.txt", "\n".join(extra) or "clean"),
                note=f"{len(extra)} other files")
