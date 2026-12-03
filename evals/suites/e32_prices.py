"""E32 price refresh, without the network. The temp home's price cache is
seeded with a fresh copy of the published price file (`prices/prices.json`
from the tree) that differs from the built-in catalog in three rows: one
change within the rules (gpt-5.6-sol input doubled), one held (gpt-6.2-sol
input ten times) and one row GovRun does not ship. A copy read less than
15 minutes ago is used without a request, and it goes through the same
parse, sanity and hold checks as a download.

Cases: `/prices all` draws the table and the apply list (goldens at 80x24
and 120x40); `Apply all` writes `prices.toml` with only the price fields;
a second check offers only the held change, which applies only once its
own row is marked; `/prices reset` puts the first file back; `govrun prices
check` on no terminal shows the table and applies nothing; the offline
profile refuses with one line; `lsof` sees no remote address outside
loopback while the harness runs; the cache is unchanged, so no download
replaced it.
"""
import datetime
import difflib
import hashlib
import json
import os
import re
import shutil
import tomllib

from netwatch import NetWatch
from sandbox import leave
from suites.e20_golden import GOLDEN, SIZES, normalise

TREE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
URL = "https://raw.githubusercontent.com/Secure-Vector/GovRun/master/prices/prices.json"
PRICE_KEYS = {"input_per_mtok", "output_per_mtok", "cache_read_per_mtok", "cache_write_per_mtok",
              "source_url", "source_date", "retrieved"}
# The run's own times and the catalog's row count: masked for the goldens.
MASKS = [
    (re.compile(r"checked \d{4}-\d{2}-\d{2} \d{2}:\d{2} UTC"), "checked <time>"),
    (re.compile(r"\b\d+ current\b"), "<n> current"),
    # The footer's wrapped `checked` line: the run's date before its masked time.
    (re.compile(r"\d{4}-\d{2}-\d{2} <timer> UTC"), "<date> <timer> UTC"),
]


def body():
    with open(os.path.join(TREE, "prices", "prices.json")) as f:
        doc = json.load(f)
    doc["generated"] = "2026-12-03"
    openai = doc["models"]["openai"]
    openai["gpt-5.6-sol"]["input"] *= 2
    openai["gpt-6.2-sol"]["input"] *= 10
    openai["gpt-not-shipped"] = dict(openai["gpt-5.6-sol"])
    return json.dumps(doc, sort_keys=True).encode()


def seed(sb, data):
    """The price cache under the sandbox's data folder, read just now."""
    d = os.path.join(sb.data_dir(), "prices-cache")
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, "prices.json"), "wb") as f:
        f.write(data)
    now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0).isoformat()
    meta = {"url": URL, "etag": None, "last_modified": None, "checked": now,
            "sha256": hashlib.sha256(data).hexdigest()}
    with open(os.path.join(d, "meta.json"), "w") as f:
        json.dump(meta, f)
    return d


def prices_toml(sb):
    p = os.path.join(os.path.dirname(sb.user_config), "prices.toml")
    if not os.path.exists(p):
        return None, p
    with open(p, "rb") as f:
        return tomllib.load(f), p


def golden(suite, name, snap, root):
    with open(snap) as f:
        text = normalise(f.read(), root)
    for rx, sub in MASKS:
        text = rx.sub(sub, text)
    gold = os.path.join(GOLDEN, f"{name}.txt")
    cid = f"e32.golden.{name}"
    if getattr(suite, "update", False):
        with open(gold, "w") as f:
            f.write(text)
        suite.skip(cid, "--update wrote the golden", gold)
        return
    if not os.path.exists(gold):
        suite.check(cid, False, snap, note="no golden yet: run with --update")
        return
    with open(gold) as f:
        want = f.read()
    diff = list(difflib.unified_diff(want.splitlines(), text.splitlines(), "golden", "now", lineterm=""))
    ev = suite.evidence(f"diff/{name}.diff", "\n".join(diff) or "no difference")
    suite.check(cid, not diff, ev if diff else snap, note="matches the golden" if not diff else "differs, see the diff")


def run(suite):
    data = body()
    # The table and the apply list, at both sizes.
    for cols, rows in SIZES:
        sb = suite.sandbox(name=f"table-{cols}x{rows}", cols=cols, rows=rows)
        seed(sb, data)
        d = sb.harness("--plain", out=os.path.join(suite.dir, "screens"), cols=cols, rows=rows, settle=2.0,
                       env={"GOVRUN_REDUCED_MOTION": "1"})
        try:
            d.keys("/prices all\r", settle=0.6)
            shown = d.until("apply the prices?", 10)
            d.pump(0.5)
            snap = d.snap(f"prices-table-{cols}x{rows}")
        finally:
            leave(d)
        suite.check(f"e32.table.{cols}x{rows}", shown, snap, note="the table and the apply list")
        if (cols, rows) == (80, 24):
            screen = open(snap).read()
            suite.check("e32.small.provider-line", "1 change · gpt-5.6-sol in $" in screen, snap,
                        note="the apply list says what changes when the table does not fit")
        golden(suite, f"prices-table-{cols}x{rows}", snap, sb.root)
        if (cols, rows) == (120, 40):
            png = os.path.join(suite.dir, "screens", "png", f"prices-table-{cols}x{rows}.png")
            if os.path.exists(png):
                shutil.copy(png, os.path.join(suite.dir, "prices-table.png"))

    # Apply, a second check with the held change, reset.
    sb = suite.sandbox(name="apply")
    cache = seed(sb, data)
    before = open(os.path.join(cache, "prices.json"), "rb").read()
    watch = NetWatch(every=0.2)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "apply"), settle=2.0, env={"GOVRUN_REDUCED_MOTION": "1"})
    try:
        d.keys("/prices all\r", settle=0.6)
        d.until("apply the prices?", 10)
        watch(d)
        d.keys("\r", settle=0.8)  # Apply all: the change within the rules
        applied = d.until("applied 1 price change", 8)
        first, path = prices_toml(sb)
        first_text = open(path).read() if first else ""
        snap1 = d.snap("applied")
        # Again: only the held change is left; it applies once marked.
        d.keys("/prices all\r", settle=0.6)
        second_list = d.until("Apply all (0 within the rules)", 10)
        suite.evidence("apply/second-list.txt", d.text())
        watch(d)
        d.keys("\x1b[B", settle=0.2)  # Skip
        d.keys("\x1b[B", settle=0.2)  # the held row
        d.keys("\r", settle=0.4)      # marked
        d.keys("\x1b[A", settle=0.2)
        d.keys("\x1b[A", settle=0.2)  # Apply all
        d.keys("\r", settle=0.8)
        d.pump(1.5)
        held = second_list and d.text().count("the new prices count") >= 1
        second, _ = prices_toml(sb)
        snap2 = d.snap("held-applied")
        d.keys("/prices reset\r", settle=0.8)
        reset = d.until("previous price file restored", 8)
        suite.evidence("apply/reset-screen.txt", d.text())
        after, _ = prices_toml(sb)
        snap3 = d.snap("reset")
        watch(d)
    finally:
        leave(d)
    rows = (first or {}).get("models", {})
    only_prices = bool(rows) and set(first) <= {"meta", "models"} and all(set(r) <= PRICE_KEYS for r in rows.values())
    suite.check("e32.apply.writes-only-prices", applied and only_prices and list(rows) == ["gpt-5.6-sol"],
                suite.evidence("apply/prices.toml", first_text), note=f"rows {sorted(rows)}")
    suite.check("e32.apply.held-needs-its-own-mark",
                held and "gpt-6.2-sol" in (second or {}).get("models", {}), snap2,
                note="the held change applied only after its row was marked")
    suite.check("e32.reset.restores", reset and sorted((after or {}).get("models", {})) == ["gpt-5.6-sol"], snap3,
                note="the first price file is back")
    unchanged = open(os.path.join(cache, "prices.json"), "rb").read() == before
    if watch.available:
        suite.check("e32.no-request", unchanged and watch.samples > 0 and not watch.remote,
                    suite.evidence("apply/network.json", {"samples": watch.samples, "remote": sorted(watch.remote),
                                                          "cache_unchanged": unchanged}),
                    note=f"{watch.samples} lsof samples, remote {sorted(watch.remote)}")
    else:
        suite.check("e32.no-request", unchanged, snap1, note="lsof missing: the cache was not replaced")

    # The command line on no terminal: the table, nothing applied.
    sb = suite.sandbox(name="cli")
    seed(sb, data)
    r = sb.run("prices", "check")
    out = r.stdout + r.stderr
    toml_now, _ = prices_toml(sb)
    suite.check("e32.cli.table-only", r.returncode == 0 and "gpt-5.6-sol" in out and "nothing applied" in out
                and toml_now is None, suite.evidence("cli/check.txt", out), note=f"exit {r.returncode}")
    # The offline profile: one line, no table.
    with open(sb.user_config) as f:
        text = f.read()
    with open(sb.user_config, "w") as f:
        f.write('default_model = "qwen3:8b"\n' + text + '\n[search]\nprovider = "off"\n')
    r = sb.run("prices", "check")
    out = (r.stdout + r.stderr).strip()
    suite.check("e32.cli.offline-refuses", r.returncode == 1 and out.startswith("offline profile")
                and len(out.splitlines()) == 1, suite.evidence("cli/offline.txt", out), note=out[:80])
