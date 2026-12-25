"""E11 cost and context: the spend cap stops a run and says so, and so does
the call cap; context compaction starts at 60 % with a visible row; spills
are counted; the token and cost numbers on screen and in the audit equal
the fake's usage numbers priced from `govrun models`.

Caps on this binary: `govrun bench --max-cost/--max-calls` (feature
`bench-caps`) and a subagent's `budget_usd` (feature `team`, the `agent`
tool). A cap on the interactive harness itself (feature `harness-cap`,
`/budget` in `/help all`, `[budget] session_usd`) is checked when the binary has it.
"""
import json
import os
import re
import shutil

from audit import audit_files, events as file_events, new_events, of
from fake import scenario
from sandbox import leave as _leave, turn
from suites.e13_providers import restore_user_config, set_user_config
from screens import ensure_drawer, status_row

TREE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
MODEL = "claude-sonnet-5"


def prices(sb, model=MODEL):
    """($ per Mtok in, $ per Mtok out) from `govrun models`."""
    for line in sb.run("models").stdout.splitlines():
        m = re.match(rf"^{re.escape(model)}\s+\S+\s+\S+\s+\S+\s+\$([\d.]+) in / \$([\d.]+) out per 1M tokens", line)
        if m:
            return float(m.group(1)), float(m.group(2))
    return None


CATALOG = os.path.join(TREE, "crates", "govrun-provider", "assets", "catalog.toml")


def catalog_price(model=MODEL):
    """($ per Mtok in, out) for `model` from the binary's price table file."""
    import tomllib
    try:
        with open(CATALOG, "rb") as f:
            data = tomllib.load(f)
    except (OSError, ValueError):
        return None
    for value in data.values():
        for entry in value if isinstance(value, list) else []:
            if isinstance(entry, dict) and entry.get("id") == model:
                return float(entry["input_per_mtok"]), float(entry["output_per_mtok"])
    return None


def dollars(text, prefix=r"\$"):
    m = re.search(prefix + r"(\d+(?:\.\d+)?)", text)
    if not m:
        return None, 0
    return float(m.group(1)), len(m.group(1).split(".")[1]) if "." in m.group(1) else 0


def near(value, decimals, want):
    return value is not None and abs(value - want) <= 0.5 * 10 ** -decimals + 1e-9


def window_policy(sb, window):
    pol = os.path.join(sb.repo, ".govrun", "policy.toml")
    with open(pol) as f:
        text = f.read()
    with open(pol, "w") as f:
        f.write(text.replace("# window = 200000", f"window = {window}", 1))


def leave(d):
    """Leave, then forget the pty fd: Sandbox.close() closes every driver's
    fd again, and a closed number may by then belong to another socket."""
    try:
        return _leave(d)
    finally:
        d.fd = -1


def override_cost(suite, sb, usage):
    """`/model cost update`: the user's price is written to the user config
    and the next call is priced with it, in the audit and on `/cost`; the
    reset puts the catalog's back."""
    new = (4.0, 20.0)
    sb.fake.reset(scenario("e11-cost"))
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "override"))
    try:
        d.keys(f"/model cost update {MODEL} {new[0]} {new[1]}\r", settle=0.8)
        said = d.until("now $4.00 in", 3.0)
        turn(d, "count the cost", secs=10)
        d.keys(f"/model cost show {MODEL}\r", settle=0.8)
        d.until("source: your config", 3.0)
        d.keys("/cost\r", settle=0.8)
        snap = d.snap("override")
        text = d.text()
        d.keys(f"/model cost reset {MODEL}\r", settle=0.8)
        d.until("back to the catalog", 3.0)
        reset_text = d.text()
    finally:
        leave(d)
    calls = of(new_events(sb.home, before), "model_call")
    costs = [c.get("cost_usd") for c in calls]
    want = [(i * new[0] + o * new[1]) / 1e6 for i, o in usage]
    ev = suite.evidence("override/costs.json", {"audit": costs, "priced": want})
    suite.check("e11.override.written", said and "source: your config" in text, snap)
    suite.check("e11.override.audit", len(costs) == len(want) and all(abs(a - b) < 1e-9 for a, b in zip(costs, want)),
                ev, note=f"audit {costs}, at {new}: {want}")
    v, dec = dollars(text, r"spend \$")
    suite.check("e11.override.slash-cost", near(v, dec, sum(want)), snap, note=f"/cost {v}, priced {sum(want):.6f}")
    suite.check("e11.override.reset", "back to the catalog" in reset_text and prices(sb) == catalog_price(), snap,
                note=f"models {prices(sb)}, catalog {catalog_price()}")


def run(suite):
    sb = suite.sandbox(name="box")
    bench_help = sb.run("bench", "--help").stdout
    if "--max-cost" in bench_help and "--max-calls" in bench_help:
        suite.features.add("bench-caps")
    price = prices(sb)
    suite.check("e11.prices.listed", price is not None, suite.evidence("models.txt", sb.run("models").stdout),
                note=f"{MODEL} {price}")

    # Tokens and cost: the audit and the screen equal the fake's usage.
    turns = scenario("e11-cost")
    sb.fake.reset(turns)
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "cost"))
    try:
        turn(d, "count the cost", secs=10)
        row = status_row(d.lines())
        d.keys("/cost\r", settle=0.8)
        cost_snap = d.snap("cost")
        cost_text = d.text()
        d.keys("\x1b")
        d.keys("/context\r", settle=0.8)
        ctx_snap = d.snap("context")
        ctx_text = d.text()
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    calls = of(evs, "model_call")
    ev = suite.evidence("cost/events.json", evs)
    usage = [(t["usage"]["in"], t["usage"]["out"]) for t in turns]
    got = [(c.get("input_tokens"), c.get("output_tokens")) for c in calls]
    suite.check("e11.tokens.audit", got == usage, ev, note=f"audit {got}, fake {usage}")
    fixed = catalog_price()
    costs = [c.get("cost_usd") for c in calls]
    if fixed is None:
        suite.check("e11.cost.catalog", False, ev, note=f"no {MODEL} entry in {CATALOG}")
    else:
        want = [(i * fixed[0] + o * fixed[1]) / 1e6 for i, o in usage]
        suite.check("e11.cost.catalog", len(costs) == len(want) and all(abs(a - b) < 1e-9 for a, b in zip(costs, want)),
                    ev, note=f"audit {costs}, catalog.toml prices {fixed}: {want}")
    if price is None:
        for cid in ("e11.cost.audit", "e11.cost.status-row", "e11.cost.slash-cost"):
            suite.check(cid, False, note="no price for the model in `govrun models`")
    else:
        want = [(i * price[0] + o * price[1]) / 1e6 for i, o in usage]
        costs = [c.get("cost_usd") for c in calls]
        suite.check("e11.cost.audit", len(costs) == len(want) and all(abs(a - b) < 1e-9 for a, b in zip(costs, want)),
                    ev, note=f"audit {costs}, priced {want}")
        total = sum(want)
        # Under about 100 columns the spend leaves the status row by design
        # (LEVELS in full.rs): read it from `/cost` there.
        v, dec = dollars(row if sb.cols >= 100 else cost_text, r"\$" if sb.cols >= 100 else r"spend \$")
        suite.check("e11.cost.status-row", near(v, dec, total), cost_snap, note=f"row {v}, priced {total:.6f}")
        v, dec = dollars(cost_text, r"spend \$")
        suite.check("e11.cost.slash-cost", near(v, dec, total), cost_snap, note=f"/cost {v}, priced {total:.6f}")
    override_cost(suite, sb, usage)

    m = re.search(r"(\d+)k of", ctx_text)
    last_in = usage[-1][0]
    suite.check("e11.tokens.screen", bool(m) and int(m.group(1)) == round(last_in / 1000), ctx_snap,
                note=f"shown {m.group(0) if m else None}, last input {last_in}")

    bench(suite, sb)
    child_budget(suite, sb)
    team_total(suite, sb)
    spend_cap(suite, sb)
    compaction(suite)


def spend_cap(suite, sb):
    """`[budget] session_usd` stops the turn at the limit and says so."""
    if "harness-cap" not in suite.features:
        suite.check("e11.harness.spend-cap", False, note="the interactive harness has a spend cap", needs="harness-cap")
        return
    price = prices(sb)
    if price is None:
        suite.check("e11.harness.spend-cap", False, note="no price for the model in `govrun models`")
        return
    # Sized from the catalog price: each call costs about $0.05, so the
    # $0.10 limit is reached by exactly the second call. (The budget is
    # checked before each call too: a limit under the first prompt's worst
    # case would send nothing.)
    usage = {"in": round(0.03 / price[0] * 1e6), "out": round(0.02 / price[1] * 1e6)}
    turns = [{"text": f"Step {i}.", "usage": usage, "tools": [{"name": "bash", "input": {"command": "ls"}}]}
             for i in range(3)] + [{"text": "Done.", "usage": {"in": 100, "out": 10}}]
    per_call = (usage["in"] * price[0] + usage["out"] * price[1]) / 1e6
    want, spent = 0, 0.0
    while spent < 0.0999 and want < len(turns):
        spent += per_call
        want += 1
    sb.fake.reset(turns)
    saved = set_user_config(sb, "[budget]\nsession_usd = 0.10\n")
    d = sb.harness("--plain", out=os.path.join(suite.dir, "spend-cap"))
    try:
        turn(d, "keep working", done="budget reached", secs=20)
        snap = d.snap("spend-cap")
        text = d.text()
    finally:
        leave(d)
        restore_user_config(sb, saved)
    calls = len(sb.fake.calls)
    suite.check("e11.harness.spend-cap", "budget reached" in text and "$0.10 this session" in text and calls == want, snap,
                note=f"{calls} model calls, the limit is reached by call {want} (${per_call:.4f} each)")


def bench(suite, sb):
    """`bench --max-cost` and `--max-calls` stop the run and say so."""
    if "bench-caps" not in suite.features:
        suite.check("e11.bench.cost-cap", False, needs="bench-caps")
        suite.check("e11.bench.call-cap", False, needs="bench-caps")
        return
    for part in ("tasks", "fixtures"):
        src = os.path.join(TREE, "bench", part)
        if os.path.isdir(src) and not os.path.exists(os.path.join(sb.repo, "bench", part)):
            shutil.copytree(src, os.path.join(sb.repo, "bench", part))
    cases = {"cost-cap": (["--max-cost", "0.5"], r"stopped at the spend cap \$0\.50", 1),
             "call-cap": (["--max-calls", "2"], r"stopped at the call cap 2", 2)}
    for name, (flag, said, most) in cases.items():
        sb.fake.reset(scenario("e11-bench"))
        out = os.path.join(sb.root, f"bench-{name}.json")
        r = sb.run("bench", "--tasks", "add-test", "--config", "baseline", *flag, "--out", out, timeout=120)
        ev = suite.evidence(f"bench/{name}.txt", f"exit {r.returncode}\n{r.stdout}\n{r.stderr}")
        n = len(sb.fake.calls)
        suite.check(f"e11.bench.{name}", r.returncode == 0 and bool(re.search(said, r.stdout)) and 0 < n <= most,
                    ev, note=f"{n} model calls, at most {most}")


def team_total(suite, sb):
    """A turn starts two subagents: the status line's `$` is the session
    total, main plus both children, as their audit rows add up."""
    sb.fake.reset(scenario("e11-team-cost"))
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "team-total"))
    try:
        turn(d, "split the cost", done="Team done.", secs=25)
        row = status_row(d.lines())
        d.keys("/cost\r", settle=0.8)
        snap = d.snap("team-total")
        text = d.text()
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    ev = suite.evidence("team-total/events.json", evs)
    spawned = of(evs, "subagent_spawned")
    calls = of(evs, "model_call")
    total = sum(c.get("cost_usd") or 0 for c in calls)
    # The parent's own rows: the task file that started the children.
    own = 0.0
    for p in audit_files(sb.home):
        if p in before:
            continue
        rows = file_events(p)
        if of(rows, "subagent_spawned"):
            own = sum(c.get("cost_usd") or 0 for c in of(rows, "model_call"))
    children = total - own
    v, dec = dollars(row if sb.cols >= 100 else text, r"\$" if sb.cols >= 100 else r"spend \$")
    suite.check("e11.team.status-total", len(spawned) == 2 and children > 0 and near(v, dec, total), snap,
                note=f"shown {v}, audit main {own:.6f} + children {children:.6f} = {total:.6f}", needs="team")
    m = re.search(r"total\s+\$([\d.]+)", text)
    suite.check("e11.team.cost-breakdown", bool(m) and "one-1" in text and "two-1" in text
                and near(float(m.group(1)), len(m.group(1).split(".")[1]), total), snap,
                note=f"/cost total {m.group(1) if m else None}", needs="team")


def child_budget(suite, sb):
    """A subagent with a budget stops when it is spent and says so."""
    sb.fake.reset(scenario("e11-child-budget"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "budget"))
    try:
        turn(d, "spawn a cheap child", done="Parent done.", secs=25)
        snap = d.snap("budget")
        text = d.text()
    finally:
        leave(d)
    first = sb.fake.calls[0]["tools"] if sb.fake.calls else []
    if "agent" in first:
        suite.features.add("team")
    child_calls = 0
    for b in sb.fake.bodies:
        try:
            msgs = json.loads(b).get("messages") or []
        except ValueError:
            continue
        head = msgs[0].get("content") if msgs else ""
        if "cheap-child" in (head if isinstance(head, str) else json.dumps(head)):
            child_calls += 1
    suite.check("e11.child.budget-stops", "turn stopped: budget" in text and child_calls == 1, snap,
                note=f"{child_calls} child model calls", needs="team")


def drawer_compaction(d, opened, want):
    """Opens the governance drawer (and, the first time, its Context & Cost
    section: End, then Up past Egress) and returns its `compaction · last:`
    row joined with the lines it wraps onto, when it names `want`; the
    drawer then stays open for the caller's snap, else it closes. The drawer
    is pinned: Tab gives it the keys, Esc then `g` closes it.
    It is open at start where it fits: `g` only when hidden."""
    ensure_drawer(d)
    d.keys("\t", settle=0.3)
    if not opened:
        # End, then Up once per section header drawn under Context & Cost
        # (Egress, the inbox, and Notices once a notice came).
        ls = d.lines()
        at = next((i for i, ln in enumerate(ls) if "Context & Cost" in ln), None)
        below = 0 if at is None else sum(
            1 for ln in ls[at + 1:]
            if re.search(r"[▸▾] (Egress|Approval Inbox|Notices|Decisions)", ln))
        d.keys("\x1b[F", settle=0.3)
        for _ in range(below):
            d.keys("\x1b[A", settle=0.2)
        d.keys("\r", settle=0.5)
        opened = True
    lines = d.lines()
    at = next((i for i, ln in enumerate(lines) if "compaction · last:" in ln), None)
    row = ""
    if at is not None:
        col = lines[at].index("compaction · last:")
        row = " ".join(ln[col:].strip(" │") for ln in lines[at:at + 4])
    if want not in row:
        d.keys("\x1b", settle=0.3)
        d.keys("g", settle=0.5)
        return [], opened
    return [row], opened


def compaction(suite):
    """Large prompts push the context past 60 % of a 20k window: a
    compaction row shows, not before the crossing; the spills are counted."""
    sb = suite.sandbox(name="compact")
    window_policy(sb, 20000)
    sb.fake.reset(scenario("e11-compact"))
    before = set(audit_files(sb.home))
    words = " ".join(f"word{i}" for i in range(2500))
    pcts, first_row, prior, folded, opened = [], None, None, "", False
    d = sb.harness("--plain", out=os.path.join(suite.dir, "compact"))
    try:
        for i in range(6):
            d.paste(f"part {i}: {words}")
            d.keys("\r")
            d.until(f"Reply {i}.", 20)
            d.pump(0.5)
            m = re.search(r"context (\d+)%", status_row(d.lines()))
            pcts.append(int(m.group(1)) if m else None)
            # The compaction note is not a transcript row: the
            # drawer's Context & Cost section shows the last one.
            rows, opened = drawer_compaction(d, opened, "compress")
            if rows and first_row is None:
                first_row, prior = rows[0], pcts[-2] if len(pcts) > 1 else None
                snap = d.snap("compacted")
                d.keys("\x1b", settle=0.3)  # the keys back to the input
                d.keys("g", settle=0.5)  # closes the pinned drawer
                folded = next((ln for ln in d.lines() if "context: compacted" in ln), "")
                turn(d, "one more", done=f"Reply {i + 1}.", secs=20)  # the audit records the compaction
                break
        else:
            snap = d.snap("never")
        d.keys("/context\r", settle=0.8)
        ctx_snap = d.snap("context")
        ctx = d.text()
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    usage = of(evs, "context_usage")
    ev = suite.evidence("compact/events.json", usage)
    if first_row is None:
        suite.check("e11.compaction.row", False, snap, note=f"status contexts {pcts}")
        return
    at = re.search(r"context at (\d+)%", first_row)
    suite.check("e11.compaction.row", bool(at) and int(at.group(1)) >= 60, snap, note=first_row.strip()[:90])
    suite.check("e11.compaction.not-early", prior is None or prior < 60, snap,
                note=f"status contexts {pcts}")
    # The fold row (`context: compacted · 13k → 4k · 2 spilled`) and the
    # audit's context record after it agree on the size and the spills.
    m = re.search(r"→ (\d+)k · (\d+) spilled", folded)
    match = m and any(round(u["used"] / 1000) == int(m.group(1)) and u.get("spills") == int(m.group(2)) for u in usage)
    suite.check("e11.compaction.audit", bool(match), ev,
                note=f"row {folded.strip()[:60]!r}, audit {[(u['used'], u.get('spills')) for u in usage]}")
    spilled = re.search(r"(\d+) spilled", ctx)
    last = usage[-1]["spills"] if usage else None
    suite.check("e11.spills.counted", bool(spilled) and last is not None and int(spilled.group(1)) == last, ctx_snap,
                note=f"shown {spilled.group(0) if spilled else None}, audit {last}")
