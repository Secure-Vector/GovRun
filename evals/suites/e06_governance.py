"""E6 governance column: in the full view, every number the column shows
equals the audit (checked, blocked, asks waiting, spend, model calls,
context %, egress hosts, floor rows), its sections come in order, the
card's chips and `govrun summary` agree with it; the approval inbox shows
an ask, and answering it in the tile writes `AskResolved allow` (y) or
`deny` (n); the Warden shows the ask first; the `n floor` chip; a section
of the column folds and unfolds; scrolling up keeps the reader's place
while events arrive.

This binary answers asks in the tile of the full view (the inbox reads
"answer y/n in the tile"); that is where the evals answer them.
"""
import os
import re

from screens import ensure_drawer, transcript_part
from audit import asks_joined, audit_files, new_events, of
from fake import scenario
from sandbox import FULL, collapse_governance, leave as _leave, native_border, open_governance

SECTIONS = ("governance", "Context & Cost", "Tool Calls", "Egress", "Approval Inbox")
ASK_FACE = ("◉?◉", "◉ ? ◉")


def column(lines):
    """The governance column's rows (the text right of its left edge)."""
    for line in lines:
        x = line.find("╭ governance")
        if x >= 0:
            return [ln[x + 2:].rstrip(" │╯╮") for ln in lines]
    return []


def money(text):
    m = re.search(r"spend \$(\d+(?:\.\d+)?)", text)
    return (float(m.group(1)), len(m.group(1).split(".")[1]) if "." in m.group(1) else 0) if m else (None, 0)


def near(shown, decimals, value):
    return shown is not None and abs(shown - value) <= 0.5 * 10 ** -decimals + 1e-9


def metrics(evs):
    """What the column should show, from the audit."""
    vs = of(evs, "verdict")
    usage = of(evs, "context_usage")
    last = usage[-1] if usage else {}
    return {
        "checked": len(of(evs, "tool_call_started")),
        "blocked": sum(1 for v in vs if v.get("verdict") == "deny"),
        "waiting": sum(1 for _, ans in asks_joined(evs) if ans is None),
        "spend": sum(e.get("cost_usd") or 0 for e in of(evs, "model_call")),
        "calls": len(of(evs, "model_call")),
        "context": round(100 * last.get("used", 0) / last["window"]) if last.get("window") else None,
        "hosts": sorted({e.get("host") for e in of(evs, "network_destination")}),
        "floor": sum(1 for v in vs if "floor ·" in str(v.get("rule") or "")),
    }


def shown(col):
    text = "\n".join(col)
    m = re.search(r"(\d+) (?:checked|recorded)(?: · (\d+) blocked)?", text)
    w = re.search(r"(\d+) waiting\b", text)
    c = re.search(r"(\d+) model calls?", text)
    k = re.search(r"Context [░█▓▒ ]+ (\d+)%", text)
    spend, dec = money(text)
    return {"checked": int(m.group(1)) if m else None, "blocked": int(m.group(2) or 0) if m else None,
            "waiting": int(w.group(1)) if w else None, "spend": spend, "dec": dec,
            "calls": int(c.group(1)) if c else None, "context": int(k.group(1)) if k else None}


def heading(row):
    """A section heading without its rule: `─ Egress ────` reads `Egress`."""
    return row.strip().lstrip("─ ").rstrip("─ ").strip()


def egress_rows(col):
    out, on = [], False
    for row in col:
        if heading(row).startswith("Egress"):
            on = True
            continue
        if on and (not row.strip() or heading(row).startswith(("Approval", "Tool Calls", "Context &"))):
            break
        if on:
            out.append(row.strip())
    return out


def leave(d):
    """Leave, then forget the pty fd: Sandbox.close() closes every driver's
    fd again, and a closed number may by then belong to another socket."""
    try:
        return _leave(d)
    finally:
        d.fd = -1


STRIP_RE = re.compile(r"governance · (\d+) (?:recorded|checked) · (\d+) waiting")


def collapsed(suite, sb):
    """The default: the column is one strip on the launcher's header row, its
    counts equal the audit, and an ask opens the column."""
    collapse_governance(sb)
    before = set(audit_files(sb.home))
    sb.fake.reset([{"text": "Looking.", "tools": [{"name": "bash", "input": {"command": "ls"}}]}, {"text": "Done."}])
    d = sb.harness(*FULL, out=os.path.join(suite.dir, "collapsed"), cols=160, rows=46)
    try:
        idle = d.lines()
        d.keys("list the files\r")
        d.until("Done.", 12)
        d.pump(1.0)
        snap = d.snap("done")
        lines = d.lines()
    finally:
        leave(d)
    m = STRIP_RE.search(lines[0])
    # The strip's hint reads "g opens" with the launcher focused and
    # "Ctrl-G, then g" while keys go to a tile.
    suite.check("e6.collapsed.default", bool(STRIP_RE.search(idle[0]))
                and ("g opens" in idle[0] or "Ctrl-G, then g" in idle[0])
                and not any("╭ governance" in ln for ln in idle), snap, note=idle[0].strip()[-60:])
    want = metrics(new_events(sb.home, before))
    suite.check("e6.collapsed.counts", bool(m) and int(m.group(1)) == want["checked"] and want["checked"] > 0, snap,
                note=f"strip {m.group(0) if m else None}, audit {want['checked']}")
    suite.check("e6.collapsed.no-drawer", not any("Governance   Events" in ln for ln in lines), snap)

    # An ask opens the column (the approval inbox lives there).
    sb.fake.reset(scenario("e6-column", FAKE=sb.fake.url))
    d = sb.harness(*FULL, "--enforce", out=os.path.join(suite.dir, "collapsed-ask"), cols=160, rows=46)
    try:
        d.keys("do the work\r")
        asked = d.until("n deny", 12)
        d.pump(0.6)
        snap = d.snap("ask")
        lines = d.lines()
        d.keys("n")
        d.pump(0.3)
        for _ in range(2):
            if d.until("n deny", 6):
                d.keys("n")
                d.pump(0.3)
    finally:
        leave(d)
    suite.check("e6.collapsed.ask-opens", asked and any("╭ governance" in ln for ln in lines)
                and "Approval Inbox (1)" in "\n".join(column(lines)), snap, note="the ask opened the column")


def run(suite):
    sb = suite.sandbox(name="box")
    open_governance(sb)
    pol = os.path.join(sb.repo, ".govrun", "policy.toml")
    with open(pol) as f:
        text = f.read()
    with open(pol, "w") as f:
        f.write(text.replace("allow = []", 'allow = ["127.0.0.1"]', 1).replace("# window = 200000", "window = 20000", 1))
    sb.fake.reset(scenario("e6-column", FAKE=sb.fake.url))
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, "--enforce", out=os.path.join(suite.dir, "column"), cols=160, rows=46)
    answers, snaps, faces = [], {}, False
    try:
        d.keys("do the work\r")
        for key in ("y", "n", "n"):  # the scenario raises three asks; leave none pending
            if not d.until("n deny", 12):
                break
            d.pump(0.6)
            lines = d.lines()
            faces = faces or any(f in "\n".join(lines) for f in ASK_FACE)
            snaps[key] = (d.snap(f"ask-{key}"), lines, new_events(sb.home, before))
            d.keys(key)
            answers.append(key)
            d.pump(0.6)
        d.until(lambda t: "Done." in t and "Ctrl-C stops" not in t, 12)
        d.pump(1.0)
        after = d.snap("after")
        lines = d.lines()
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    ev = suite.evidence("column/events.json", evs)

    # While the first ask waits: the column, the header chip and the inbox.
    if "y" not in snaps:
        suite.check("e6.ask.shown", False, after, note="no ask reached the screen in this run")
    else:
        snap, alines, aevs = snaps["y"]
        col = column(alines)
        got, want = shown(col), metrics(aevs)
        suite.check("e6.ask.shown", any("sudo -n true" in r for r in col) and "Approval Inbox (1)" in "\n".join(col),
                    snap, note="the inbox names the waiting call")
        suite.check("e6.ask.waiting", got["waiting"] == 1 and want["waiting"] == 1, snap,
                    note=f"column {got['waiting']}, audit {want['waiting']}")
        suite.check("e6.ask.header-chip", "1 waiting" in alines[0], snap, note=alines[0].strip()[-30:])
        suite.check("e6.ask.warden-first", faces, snap, note="ask face in the column", needs="warden")
    joined = [ans for _, ans in asks_joined(evs)]
    suite.check("e6.inbox.approve", len(joined) >= 1 and joined[0] == "allow", ev, note=f"answers {joined}")
    suite.check("e6.inbox.deny", len(joined) >= 2 and joined[1] == "deny", ev, note=f"answers {joined}")

    # After the turn: every number equals the audit.
    col, want = column(lines), metrics(evs)
    got = shown(col)
    note = suite.evidence("column/numbers.json", {"shown": got, "audit": want, "column": col})
    for key in ("checked", "blocked", "waiting", "calls", "context"):
        suite.check(f"e6.numbers.{key}", got[key] is not None and got[key] == want[key], note,
                    note=f"column {got[key]}, audit {want[key]}")
    suite.check("e6.numbers.spend", near(got["spend"], got["dec"], want["spend"]), note,
                note=f"column {got['spend']}, audit {want['spend']:.6f}")
    rows = egress_rows(col)
    if not want["hosts"]:
        suite.skip("e6.numbers.egress", "no network destination in the audit this run", after)
    else:
        # The section names the hosts, or counts them ("Egress (n)", "n destinations reached").
        head = re.search(r"Egress \((\d+)\)", "\n".join(col))
        reached = re.search(r"(\d+) destinations? reached", "\n".join(rows))
        named = all(any(h in r for r in rows) for h in want["hosts"])
        counted = [int(x.group(1)) for x in (head, reached) if x]
        ok = named or (bool(counted) and all(n == len(want["hosts"]) for n in counted))
        suite.check("e6.numbers.egress", ok, note, note=f"rows {rows}, counts {counted}, audit {want['hosts']}")
    floor_rows = sum(1 for r in col if "floor ·" in r)
    suite.check("e6.numbers.floor-rows", floor_rows == want["floor"] and want["floor"] > 0, note,
                note=f"column {floor_rows}, audit {want['floor']}", needs="floor")
    chip = re.search(r"(\d+) floor\b", "\n".join(lines))
    # The `n floor` chip counts the floor's BLOCKS only, apart from the policy's,
    # and shows only above zero (a floor ask the user allowed is not a block).
    fblocks = sum(1 for v in of(evs, "verdict") if v.get("verdict") == "deny" and "floor ·" in str(v.get("rule") or ""))
    suite.check("e6.chip.floor", (int(chip.group(1)) if chip else 0) == fblocks, after,
                note=f"chip {chip.group(0) if chip else 'none'}, floor blocks in the audit {fblocks}", needs="floor")
    at = [next((i for i, r in enumerate(col) if heading(r).startswith(s)), -1) for s in SECTIONS]
    suite.check("e6.sections.order", -1 not in at and at == sorted(at), after, note=f"rows {at}")

    # The card's chips and the summary agree with the column.
    card = next((ln for ln in lines if "╭─" in ln), "")
    # The tile border is `● <name> · <state>` (no engine, no model); the model is
    # the footer's, the zone word the bottom border's. The tile's notice row
    # sits under the footer, so the footer is one row higher.
    suite.check("e6.card.chips", native_border(card) and "claude-sonnet-5" in "\n".join(lines[-5:])
                and any("╰" in ln and "approvals on" in ln for ln in lines), after, note=card.strip()[:80])
    files = [p for p in audit_files(sb.home) if p not in before]
    if not files:
        suite.skip("e6.summary.agrees", "no audit task file for the session")
    else:
        r = sb.run("summary", os.path.basename(files[-1])[:8])
        m = re.search(r"^(\d+) (?:checked|recorded)(?: · (\d+) blocked)?", r.stdout, re.M)
        ok = bool(m) and int(m.group(1)) == got["checked"] and int(m.group(2) or 0) == got["blocked"]
        suite.check("e6.summary.agrees", ok, suite.evidence("column/summary.txt", r.stdout),
                    note=m.group(0) if m else "no count line")

    fold(suite, sb)
    scroll(suite, sb)
    collapsed(suite, sb)


def fold(suite, sb):
    """In the governance drawer, Enter folds the selected section, Enter
    again unfolds it. The drawer is pinned: Tab on the empty
    input gives it the keys first."""
    sb.fake.reset(scenario("e6-fold"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "fold"))
    try:
        d.keys("look\r")
        d.until("Done.", 10)
        ensure_drawer(d)
        d.keys("\t", settle=0.4)
        states = []
        for _ in range(3):
            row = next((ln for ln in d.lines() if "Tool Calls" in ln), "")
            states.append("▾" if "▾ Tool Calls" in row else "▸" if "▸ Tool Calls" in row else "?")
            if len(states) < 3:
                d.keys("\r", settle=0.4)
        snap = d.snap("fold")
    finally:
        leave(d)
    suite.check("e6.fold.tool-calls", states == ["▾", "▸", "▾"], snap, note=f"states {states}")


def above_input(lines):
    """The rows over the input box (the transcript and the wait line)."""
    top = max((i for i, ln in enumerate(lines) if ln.strip().startswith("╭")), default=len(lines))
    return lines[:top]


def under_block(lines):
    """`above_input` without the mascot block's four rows: the
    block's face moves and its session line counts the calls as they come,
    so only the transcript under it is held."""
    rows = above_input(lines)
    if len(rows) > 1 and ("▄█████▄" in rows[1] or ".-----." in rows[1]):
        return rows[4:]
    return rows


def scroll(suite, sb):
    """Scrolled up during a turn, the transcript rows stay put while tool
    rows arrive; back at the bottom, the new rows show."""
    sb.fake.reset(scenario("e6-scroll"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "scroll"))
    try:
        d.keys("write a long answer\r")
        d.until("Line 79 of a long answer.", 10)
        d.pump(0.5)
        audit_before = len(of(new_events(sb.home, set()), "tool_call"))
        d.keys("go on\r", settle=0.3)
        d.keys("\x1b[5~", settle=0.5)
        # The transcript's rows; the drawer beside them lists the calls.
        top = under_block(transcript_part(d.lines()))
        held = d.snap("held")
        d.pump(3.5)
        now = under_block(transcript_part(d.lines()))
        arrived = len(of(new_events(sb.home, set()), "tool_call")) - audit_before
        moved = d.snap("after-events")
        d.keys("\x1b[6~" * 4, settle=0.5)
        d.until("Finished.", 6)
        bottom = d.snap("bottom")
        at_bottom = "Finished." in d.text()
    finally:
        leave(d)
    if arrived <= 0:
        suite.skip("e6.scroll.keeps-place", "no tool row arrived while scrolled up", moved)
    else:
        suite.check("e6.scroll.keeps-place", top == now and any("Line " in r for r in top), held,
                    note=f"{arrived} tool rows arrived; view unchanged: {top == now}")
    suite.check("e6.scroll.back-to-bottom", at_bottom, bottom)
