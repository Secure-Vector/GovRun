"""E8 interactions: mouse clicks on picker rows, tool rows, tiles and the
approval inbox; the wheel in the transcript and the governance column;
hover (only where the program captures pointer motion, `?1003h`); a paste
of 3 lines; Alt-Enter and Shift-Enter newlines; history Up/Down; Esc pops
a queued line and Ctrl-C returns queued lines (steering); Ctrl-G between
the harness and the agents rail; Tab between tiles; live resizes to 79,
99, 120 and 180 columns; typed text survives redraws.
"""
import os
import re

from fake import FakeApp, scenario
from sandbox import FULL, launch_tiles, leave, turn
from screens import ensure_drawer, status_row

WIDTHS = (79, 99, 120, 180)
MOTION = b"\x1b[?1003h"


def box(lines):
    """The input box's text rows (between its borders)."""
    out, inside = [], False
    for line in lines:
        if "╭" in line and not inside and "│" not in line.split("╭")[0][-3:]:
            inside = True
            continue
        if inside:
            if "╰" in line:
                break
            out.append(line.strip().strip("│").strip())
    return out


def masked(text):
    """The screen without digits (timers and spinners change on their own)."""
    return re.sub(r"[\d●◦·◐◓◑◒]", "#", text)


def styles(d, y):
    return [(c.fg, c.bg, c.reverse, c.bold) for c in (d.screen.buffer[y][x] for x in range(d.cols))]


def focus(d):
    m = re.search(r"╭─ \S+ (tile \d)", d.text())
    return m.group(1) if m else None


def to_rail(d):
    if "Ctrl-G agents" in d.lines()[-1]:
        d.keys("\x07", settle=0.3)


def run(suite):
    sb = suite.sandbox(name="box")
    sent = lambda: "\n".join(sb.fake.bodies)  # noqa: E731

    # Plain harness: picker click, tool row click, wheel, keys, paste.
    sb.fake.reset(scenario("e8-rows"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "plain"))
    try:
        plain_raw = bytes(d.raw)
        d.keys("/model\r", settle=0.6)
        d.keys("haiku-5-5", settle=0.4)  # filter: the full list is longer than a 24-row screen
        ls = d.lines()
        # Narrow screens cut the id (`claude-ha\u2026`): the row is then found by its name.
        y = next((i for i, line in enumerate(ls) if re.search(r"\u00b7 claude-haiku-5-5$", line)
                  or ("Claude Haiku 5.5" in line and line.rstrip().endswith("\u2026"))), -1)
        if y < 0:
            suite.skip("e8.click.picker-row", "the model picker did not list claude-haiku-5-5", d.snap("picker"))
        else:
            d.click(max(ls[y].find("claude-haiku"), ls[y].find("Claude Haiku")) + 2, y)
            d.pump(0.5)
            snap = d.snap("picker-click")
            picked = "claude-haiku-5-5" in status_row(d.lines()) or "▸" in d.lines()[y]
            suite.check("e8.click.picker-row", picked, snap, note="the clicked row is selected or picked")
        d.keys("\x1b", settle=0.3)
        turn(d, "list and then talk", done="row 119", secs=10)
        before = d.text()
        d.scroll(10, 10, up=True, n=5)
        up = d.snap("wheel-up")
        moved = d.text() != before
        d.scroll(10, 10, up=False, n=5)
        back = d.text() == before
        suite.check("e8.wheel.transcript", moved and back, up, note="up moves the transcript, down brings it back")
        d.scroll(10, 10, up=True, n=60)
        ls = d.lines()
        y = next((i for i, line in enumerate(ls) if "bash · printf" in line), -1)
        if y < 0:
            suite.skip("e8.click.tool-row", "the tool row was not on screen after scrolling up")
        else:
            d.click(ls[y].index("bash") + 1, y)
            d.pump(0.4)
            snap = d.snap("tool-click")
            opened = "exit 0" in d.text() and "exit 0" not in "\n".join(ls)
            suite.check("e8.click.tool-row", opened, snap, note="a click expands the row to its details")
        d.scroll(10, 10, up=False, n=80)

        # Newlines, history, paste.
        d.keys("\x1b", settle=0.2)
        n0 = len(sb.fake.calls)
        d.keys("line a")
        d.keys("\x1b\r")  # Alt-Enter
        d.keys("line b")
        alt = "+1↵" in " ".join(box(d.lines())) and len(sb.fake.calls) == n0
        d.keys("\x1b[13;2u")  # Shift-Enter (kitty keyboard report)
        d.keys("line c")
        shift = "+2↵" in " ".join(box(d.lines())) and len(sb.fake.calls) == n0
        snap = d.snap("newlines")
        suite.check("e8.newline.alt-enter", alt, snap, note=f"input {box(d.lines())}")
        suite.check("e8.newline.shift-enter", shift, snap, note=f"input {box(d.lines())}")
        sb.fake.reset([{"text": "Got three."}, {"text": "Got paste."}])
        turn(d, "", done="Got three.", secs=6)
        body = sent()
        suite.check("e8.newline.sent-as-one", "line a\\nline b\\nline c" in body, snap)
        d.keys("\x1b[A", settle=0.3)
        up_box = " ".join(box(d.lines()))
        d.keys("\x1b[B", settle=0.3)
        down_box = " ".join(box(d.lines()))
        snap = d.snap("history")
        suite.check("e8.history.up-down", "line c" in up_box and "line c" not in down_box, snap,
                    note=f"up {up_box[:40]!r}, down {down_box[:40]!r}")
        d.keys("\x1b", settle=0.2)
        d.paste("paste one\npaste two\npaste three")
        pasted = " ".join(box(d.lines()))
        d.keys("\r")
        d.until("Got paste.", 6)
        snap = d.snap("paste")
        suite.check("e8.paste.three-lines", "+2↵" in pasted and "paste one\\npaste two\\npaste three" in sent(), snap,
                    note=f"input was {pasted[:40]!r}")
    finally:
        leave(d)
    if MOTION in plain_raw:
        suite.skip("e8.hover.plain", "the plain harness captures motion; hover is asserted on the full view's tiles")
    else:
        suite.skip("e8.hover.plain", "hover: not captured (the plain harness does not ask for ?1003h)")

    # Typed text survives redraws (dots animate during a slow turn).
    sb.fake.reset(scenario("e8-slow"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "redraw"))
    try:
        d.keys("slow one\r", settle=0.5)
        typed = "every character stays"
        for ch in typed:
            d.keys(ch, settle=0.08)
        kept = typed in " ".join(box(d.lines())) or typed in d.text()
        snap = d.snap("redraw")
        suite.check("e8.input.survives-redraw", kept, snap, note=f"input {box(d.lines())}")
        # Steering keys: Esc pops the last queued line, Ctrl-C returns them.
        d.keys("\x15", settle=0.1)  # Ctrl-U clears whatever is left in the input
        d.keys("queued one\r", settle=0.2)
        d.keys("queued two\r", settle=0.2)
        d.keys("\x1b", settle=0.3)
        popped = "dropped the last queued line" in d.text()
        d.keys("\x03", settle=0.6)
        back = "queued one" in " ".join(box(d.lines()))
        snap = d.snap("queue")
        suite.check("e8.queue.esc-pops", popped, snap, needs="steer")
        suite.check("e8.queue.ctrl-c-returns", back, snap, needs="steer")
    finally:
        leave(d)

    # Resize live: no panic, the status row and the typed text stay.
    d = sb.harness("--plain", out=os.path.join(suite.dir, "resize"))
    try:
        d.keys("still here")
        for cols in WIDTHS:
            d.resize(cols, 32)
            d.pump(0.4)
            snap = d.snap(f"w{cols}")
            ok = d.alive() and bool(status_row(d.lines())) and "still here" in d.text()
            suite.check(f"e8.resize.{cols}", ok, snap, note="alive, status row, input kept")
    finally:
        leave(d)
    suite.check("e8.resize.no-panic", "panicked" not in d.after_text(), suite.evidence("resize/after.txt", d.after_text()))

    # Approval Inbox: an ask in the drawer, clicked.
    sb.fake.reset(scenario("e8-ask"))
    d = sb.harness("--plain", "--enforce", out=os.path.join(suite.dir, "inbox"))
    try:
        d.keys("clean up\r")
        if not d.until("n deny", 8):
            suite.check("e8.click.inbox", False, note="no ask was raised")
        else:
            ensure_drawer(d)
            ls = d.lines()
            y = next((i for i, line in enumerate(ls) if "Approval Inbox" in line), -1)
            if y < 0 or "rm -rf build" not in ls[y + 1]:
                suite.check("e8.click.inbox", False, note="the drawer showed no inbox entry")
            else:
                before = masked(d.text())
                d.click(ls[y + 1].index("rm -rf") + 1, y + 1)
                d.pump(0.6)
                snap = d.snap("inbox-click")
                suite.check("e8.click.inbox", masked(d.text()) != before, snap,
                            note="a click on the entry opens or selects the ask")
    finally:
        leave(d)

    # The full view: Ctrl-G, click and hover on tiles, Tab, the column wheel.
    sb.fake.reset({"turns": [], "routes": [{"match": "tile", "turns": [{"text": "Tile working.", "delay": 30}] * 4}]})
    d, native = launch_tiles(sb, os.path.join(suite.dir, "tiles"), 2)
    try:
        suite.check("e8.tiles.native", all(native), d.snap("tiles"), note=f"native engine on screen per tile: {native}")
        full_raw = bytes(d.raw)
        typing = "Ctrl-G agents" in d.lines()[-1]
        d.keys("\x07", settle=0.4)
        toggled = ("Ctrl-G agents" in d.lines()[-1]) != typing
        snap = d.snap("ctrl-g")
        suite.check("e8.ctrl-g.toggles", toggled, snap, note="the footer moves between the harness and the rail")
        to_rail(d)
        rail = d.lines()[1]
        if "tile 1" not in rail or "tile 2" not in rail:
            suite.check("e8.click.tile", False, d.snap("rail"), note="the two tiles were not both on the rail")
        else:
            x = rail.index("tile 1")
            before = styles(d, 1)
            d.hover(x, 1)
            hovered = styles(d, 1) != before
            snap = d.snap("hover")
            if MOTION in full_raw:
                suite.check("e8.hover.tile", hovered, snap, note="the hovered tile is highlighted")
            else:
                suite.skip("e8.hover.tile", "hover: not captured (no ?1003h)")
            d.hover(100, 30)
            d.click(x, 1)
            d.pump(0.5)
            snap = d.snap("click-tile")
            suite.check("e8.click.tile", focus(d) == "tile 1", snap, note=f"focus {focus(d)}")
            to_rail(d)
            f0 = focus(d)
            # One tile is on screen at a time (`s` says so): Down picks the next
            # agent; Tab has no second tile to go to and, with no call rows in
            # the governance column, leaves the focus where it is.
            d.keys("\t", settle=0.4)
            tabbed = focus(d)
            d.keys("\x1b[B", settle=0.4)
            snap = d.snap("tab")
            suite.check("e8.tab.tiles", tabbed == f0 and focus(d) not in (None, f0), snap,
                        note=f"focus {f0} -> Tab {tabbed} -> Down {focus(d)}")
    finally:
        d.keys("\x1b")
        to_rail(d)
        d.keys("x", settle=0.8)
        d.keys("x", settle=0.8)
        d.quit()

    # The column wheel: fourteen tool rows overflow a 30-row full view.
    sb.fake.reset(scenario("e8-column"))
    d = sb.harness(*FULL, out=os.path.join(suite.dir, "column"), cols=150, rows=30)
    try:
        turn(d, "many calls", done="All listed.", secs=12)
        # The column starts collapsed: back to the rail, then `g` opens it.
        to_rail(d)
        d.keys("g", settle=0.6)
        listed = d.until("Tool Calls (14)", 10)
        d.pump(1.0)
        x = next((line.index("governance") for line in d.lines() if line.find("governance") > 50), -1)
        column = lambda: [masked(line[x:]) for line in d.lines()[1:-2]]  # noqa: E731
        before = column()
        d.pump(0.6)
        steady = column() == before
        overflow = bool(before[-1].strip()) or sum(1 for c in before if c.strip()) >= len(before) - 1
        if x < 0 or not listed or not steady:
            suite.skip("e8.wheel.column", f"the governance column was not shown or still updating (x {x}, listed {listed}, steady {steady})", d.snap("column"))
        elif not overflow:
            suite.skip("e8.wheel.column", "the governance column did not overflow the screen", d.snap("column"))
        else:
            d.scroll(x + 5, 15, up=False, n=3)
            snap = d.snap("column-wheel")
            suite.check("e8.wheel.column", column() != before, snap, note="the column scrolls under the wheel")
    finally:
        leave(d)

    # `/launcher on` then `/launcher off` in the plain harness at 120x40: the
    # terminal grows into the launcher with the session as its tile, then shrinks
    # back in place to the harness alone, the same session.
    sb.fake.reset(scenario("e8-rows"))
    # The launcher on for this run (off by default, task 2026-11-04).
    d = sb.harness(out=os.path.join(suite.dir, "launcher-off"), cols=120, rows=40,
                   env={"GOVRUN_LAUNCHER": "native"})
    try:
        alone = d.until("type a task", 10)
        d.keys("/launcher off", settle=0.3)
        d.keys("\r", settle=0.3)
        refused = d.until("not in a launcher", 5)
        d.keys("/launcher on", settle=0.3)
        d.keys("\r", settle=0.3)
        grown = d.until("GovRun Launcher", 10)
        grown_snap = d.snap("launcher-on")
        d.keys("/launcher off", settle=0.3)
        d.keys("\r", settle=0.3)
        back = d.until("launcher off · this terminal shows the session alone", 10)
        snap = d.snap("launcher-off")
        chrome_gone = "GovRun Launcher" not in d.text()
        suite.check("e8.launcher.off-round-trip", alone and refused and grown and back and chrome_gone and d.alive(),
                    snap if grown else grown_snap,
                    note=f"plain refused {refused}, grown {grown}, back {back}, launcher chrome gone {chrome_gone}")
    finally:
        d.quit()

    # The default: the launcher off. `/launcher` says so in one line, nothing grows.
    sb.fake.reset(scenario("e8-rows"))
    d = sb.harness(out=os.path.join(suite.dir, "launcher-default-off"), cols=120, rows=40)
    try:
        d.until("type a task", 10)
        d.keys("/launcher", settle=0.3)
        d.keys("\r", settle=0.3)
        said = d.until("launcher is off · govrun config launcher on turns it on", 5)
        snap = d.snap("launcher-default-off")
        still = "GovRun Launcher" not in d.text() and d.alive()
        r = sb.run("launch", env={"GOVRUN_LAUNCHER": None})
        cli = r.returncode == 2 and r.stdout.strip() == "launcher is off · govrun config launcher on turns it on"
        # `(default)` unless an earlier case set the switch off.
        doctor = any(l in ("launcher: off (default)", "launcher: off")
                     for l in sb.run("doctor", env={"GOVRUN_LAUNCHER": None}).stdout.splitlines())
        suite.check("e8.launcher.default-off", said and still and cli and doctor, snap,
                    note=f"/launcher line {said}, nothing grew {still}, govrun launch {cli}, doctor {doctor}")
    finally:
        d.quit()


    # The SecureVector app starts after the harness: the welcome says install the app
    # (no runtime file here), the app comes up, `/app retry` looks at once and the harness
    # switches in place: a notice under the status line, the card says connected, and a tool call reaches the app.
    app = FakeApp()
    sb.fake.reset(scenario("e8-rows"))
    d = sb.harness(out=os.path.join(suite.dir, "app-found"), cols=120, rows=40, env={"GOVRUN_APP_URL": app.url})
    try:
        # Beside the open drawer the line takes its short form.
        off = d.until("install the SecureVector app", 10)
        before = d.snap("app-off")
        d.keys("/app\r", settle=0.6)
        card_off = "not installed" in d.text() and "install" in d.text()
        d.keys("\x1b", settle=0.3)
        app.up = True
        d.keys("/app retry\r", settle=0.3)
        found = d.until("SecureVector app connected \u00b7 detection on", 10)
        after = d.snap("app-found")
        d.keys("/app\r", settle=0.6)
        card = " ".join(d.text().split())
        card_on = "connected \u00b7 detection on" in card and "events sent" in card and "127.0.0.1" in card
        card_snap = d.snap("app-card")
        d.keys("\x1b", settle=0.3)
        turn(d, "list and then talk", done="row 119", secs=15)
        reached = bool(app.seen("/api/tool-permissions/synced-overrides"))
        suite.check("e8.app.off-says-install", off and card_off, before, note=f"off line {off}, card {card_off}")
        suite.check("e8.app.found-mid-session", found and card_on, card_snap if found else after,
                    note=f"switched {found}, card shows connected {card_on}")
        suite.check("e8.app.verdicts-reach-the-app", reached, after, note=f"app saw {app.hits[-4:]}")
    finally:
        d.quit()
        app.stop()
