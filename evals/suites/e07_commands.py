"""E7 models and commands: `/model` switches the model the provider is
called with, `/provider`, `/mode` and `/effort`; every slash command runs
in a fresh harness with no error row and shows its expected first line;
`/learn deep` asks first and a declined ask calls nothing; every CLI
subcommand exits 0 with its expected line and has `--help`; an unknown flag
exits 2 with one error line; the key never shows in argv or on disk.

A subcommand or slash command the binary does not have is skipped (the
`--help` of an absent subcommand falls through to the top-level help).

Retired (commands that were never built): `/keys` (the design keeps
keys in the shell), `govrun learn` (`/learn` and `govrun lessons` exist),
`govrun go` and `govrun x`.
"""
import json
import os
import re
import shutil
import subprocess

from audit import audit_files, new_events
from sandbox import decision_env, leave, turn
from suites.e13_providers import restore_user_config, set_user_config
from screens import status_row

TREE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
KEY = "sk-ant-evalkey-0123456789abcdefKEYCHECK"
# The key pasted on the "key needed" card: fake, loopback only.
PASTED = "sk-test-SENTINEL-93"
ERROR_ROW = re.compile(r"^\s*(✗ (?!\w+ ·)|error\b|unknown command)|\berror: ", re.I)

# slash command -> (expected text on screen, feature needed or None)
SLASH = {
    "/help": ("Undo and receipt", None),  # a line near the top of the first screen: the last line is off a 24-row screen
    "/brief": ("# Project brief", None),
    "/memory": ("memory:", None),
    "/compact": ("compact · ", None),
    "/learn": ("learn:", None),
    "/agents": ("agents:", None),
    "/run": ("run:", None),
    "/context": ("Context", None),
    "/precedent": ("precedent:", None),
    "/notes": ("notes:", None),
    "/cost": ("spend $", None),
    "/resume": ("resume a session", None),
    "/audit": ("audit · ", None),
    "/gc": ("gc · ", None),
    "/mode enforce": ("mode enforce", None),
    "/effort high": ("effort high", None),
    "/provider": ("Anthropic", None),
    "/lessons": ("lessons", "lessons"),
    "/rate 2": ("nothing to rate yet", None),
    "/learn record": ("record \u00b7 ", None),
    "/prices show": ("prices: ", None),
}

# subcommand -> (args, first-line needle (a regex on the first output line,
# or on the screen for a pty run), run in a pty). The needles are the real
# text of the binary at 2708bd0 and of the newer tree. `None`: absent in
# both, no text known yet; when a binary grows the command, the check fails
# until a needle is written.
CLI = {
    "init": (["init"], r"^(wrote|kept) \.govrun/brief\.md$", False),
    "doctor": (["doctor"], r"^brand: GovRun", False),
    "models": (["models"], r"^model\s+provider\s+window\s+output", False),
    "agents": (["agents"], r"^(NAME\s+STARTED|no agents recorded)", False),
    "config": (["config"], r"^config: ", False),
    # A default session carries one flag (auto-approve on): the table.
    "flags": (["flags", "{TASK}"], r"^(flags: (not tracked|\d+)|#\s+severity\s+rule)", False),
    "summary": (["summary", "{TASK}"], r"^agent [0-9a-f-]{36}$", False),
    "bench": (["bench", "--plan"], r"^plan: \d+ tasks x \d+ configurations x \d+ runs on ", False),
    "harness": (["harness"], r"harness by SecureVector", True),
    "launch": (["launch"], r"Enter launches", True),
    "receipt": (["receipt", "last"], r"^# receipt · ", False),
    "lessons": (["lessons"], r"^(no lessons yet|lessons)", False),
    "learn": (["learn", "--record"], r"^record \u00b7 ", False),
    "prices": (["prices", "show"], r"^prices: ", False),
}


def present(sb, name, cache={}):
    """True when `govrun <name> --help` is the subcommand's own help."""
    key = (sb.binary, name)
    if key not in cache:
        r = sb.run(name, "--help")
        cache[key] = r.returncode == 0 and f"Usage: govrun {name}" in r.stdout
    return cache[key]


def error_rows(lines):
    return [line for line in lines if ERROR_ROW.search(line)]


def run(suite):
    sb = suite.sandbox(name="box")
    sb.env["ANTHROPIC_API_KEY"] = KEY

    # Every slash command, each in a fresh harness.
    help_text = ""
    for cmd, (needle, needs) in SLASH.items():
        slug = cmd.strip("/").replace(" ", "-")
        d = sb.harness("--plain", out=os.path.join(suite.dir, "slash", slug), settle=1.5)
        d.keys(cmd + "\r")
        d.until(needle, 3.0)
        snap = d.snap(slug)
        lines = d.lines()
        if cmd == "/help":
            help_text = d.text()
        bad = error_rows(lines)
        ok = needle in d.text() and not bad
        leave(d)
        suite.check(f"e7.slash.{slug}", ok, snap, note=f"error rows {bad}" if bad else f"shows {needle!r}",
                    needs=needs)

    # /clear: a fresh context in the same terminal. The pane keeps one row,
    # and the next call carries only the new conversation.
    sb.fake.reset([{"text": "Done."}, {"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "slash", "clear"), settle=1.5)
    turn(d, "remember the zebra", secs=8)
    d.keys("/clear\r")
    cleared = d.until("context cleared \u00b7 receipt saved \u00b7 new session", 4.0)
    snap = d.snap("clear")
    shown = open(snap).read()
    turn(d, "hello again", secs=8)
    leave(d)
    sizes = [c["messages"] for c in sb.fake.calls]
    suite.check("e7.slash.clear", cleared and "remember the zebra" not in shown, snap,
                note="the transcript is one row" if cleared else "no cleared row")
    suite.check("e7.slash.clear.fresh", len(sizes) == 2 and sizes[0] == sizes[1], snap,
                note=f"messages per call {sizes}")

    # /learn deep: the ask is shown; declined, no model call is made.
    sb.fake.reset([{"text": "Should not be called."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "slash", "learn-deep"), settle=1.5)
    d.keys("/learn deep\r")
    asked = d.until("n deny", 4.0)
    snap = d.snap("learn-deep-ask")
    d.keys("n")
    d.pump(1.5)
    snap2 = d.snap("learn-deep-declined")
    leave(d)
    suite.check("e7.slash.learn-deep.asks", asked and "learn deep" in open(snap).read(), snap)
    suite.check("e7.slash.learn-deep.declined", asked and not sb.fake.calls, snap2,
                note=f"{len(sb.fake.calls)} model calls after the decline")

    # /model: the picker switches the model the provider is called with.
    sb.fake.reset([])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "model"), settle=1.5)
    d.keys("/model\r")
    opened = d.until("pick a model", 3.0)
    d.until("/model cost update", 2.0)
    open_snap = d.snap("model-open")
    open_text = d.text()
    d.keys("haiku-4-5")
    d.keys("\r")
    d.pump(0.5)
    turn(d, "hello", secs=8)
    snap = d.snap("model")
    ps = subprocess.run(["ps", "-Ao", "args"], capture_output=True, text=True).stdout
    code = leave(d)
    models = [c["model"] for c in sb.fake.calls]
    suite.check("e7.model.picker", opened, snap)
    # The picker's price note: the provider's prices, not GovRun's, with
    # the unit on every price and the way to correct one.
    flat = " ".join(open_text.split())
    suite.check("e7.model.footer", "Prices are what the provider charges for its model" in flat
                and "Wrong? /model cost update <id> <in> <out>" in flat, open_snap)
    suite.check("e7.model.units", "per 1M tokens" in open_text and not re.search(r"\$\d+ / \$\d+", open_text),
                open_snap, note="every price says per 1M tokens")
    suite.check("e7.model.switch", bool(models) and all(m == "claude-haiku-4-5" for m in models), snap,
                note=f"models called {models}")
    suite.check("e7.model.shown", "claude-haiku-4-5" in open(snap).read(), snap)
    suite.check("e7.slash.quit", code == 0 and "completed" in d.after_text(),
                suite.evidence("model/after.txt", d.after_text()), note=f"exit {code}")

    # /mode and /effort show on the footer for the rest of the session.
    d = sb.harness("--plain", out=os.path.join(suite.dir, "mode"), settle=1.5)
    d.keys("/mode enforce\r")
    d.keys("/effort high\r")
    d.pump(0.5)
    snap = d.snap("mode")
    footer = status_row(d.lines())  # the facts row; the hints may sit on their own row under it
    lines_head = d.lines()
    text_all = d.text()
    leave(d)
    if sb.cols < 90:
        # Under about 90 columns the status row drops the mode and effort
        # words by design (LEVELS in full.rs): the mode is on the header
        # row, the effort in the transcript row the command prints.
        header = " ".join(lines_head[:3])
        mode_ok = "approvals on" in header
        effort_ok = "effort high for this session" in text_all
        footer = header
    else:
        mode_ok = "approvals on" in footer
        effort_ok = "effort high" in footer
    suite.check("e7.mode.footer", mode_ok, snap, note=footer.strip())
    suite.check("e7.effort.footer", effort_ok, snap, note=footer.strip())

    # The "key needed" card: a model whose key is not set is still
    # picked, from the list and with `/model <id>`; a pasted key is masked,
    # used for this session's calls, and never on disk or in a `!command`.
    keycard_case(suite)
    decision_case(suite)
    goal_case(suite)
    rate_case(suite)
    bench_case(suite)
    mcp_case(suite)
    keyless_case(suite)

    # Keys: never in argv (ps while the harness ran), never on disk.
    suite.check("e7.keys.argv", KEY not in ps, suite.evidence("keys-ps.txt", "key in ps" if KEY in ps else "absent"))
    on_disk = sb.grep_files(KEY)
    suite.check("e7.keys.disk", not on_disk, suite.evidence("keys-disk.txt", "\n".join(on_disk) or "absent"))
    # CLI subcommands: exit 0 with the expected line, and --help for each.
    files = audit_files(sb.home)
    task = os.path.basename(files[-1]).split(".")[0][:8] if files else "none"
    for name, (args, expect, pty) in CLI.items():
        feature = f"cmd-{name}"  # from `govrun <name> --help`; `--expect cmd-<name>` makes it required
        if present(sb, name):
            suite.features.add(feature)
        else:
            suite.check(f"e7.cli.{name}", False, needs=feature)
            suite.check(f"e7.cli.{name}.help", False, needs=feature)
            continue
        if name == "bench":
            # The plan reads a bench folder: a copy of this tree's, in the temp repo.
            for part in ("tasks", "fixtures"):
                src = os.path.join(TREE, "bench", part)
                if os.path.isdir(src) and not os.path.exists(os.path.join(sb.repo, "bench", part)):
                    shutil.copytree(src, os.path.join(sb.repo, "bench", part))
        if name == "bench" and "--plan" not in sb.run("bench", "--help").stdout:
            suite.skip(f"e7.cli.{name}", "bench has no --plan in this binary")
        elif expect is None:
            suite.check(f"e7.cli.{name}", False, note="the binary has this subcommand and no needle is written yet")
        else:
            args = [task if a == "{TASK}" else a for a in args]
            if pty:
                # The launcher opens its view only from 120x30.
                big = {"cols": max(sb.cols, 120), "rows": max(sb.rows, 30)} if name == "launch" else {}
                d = sb.harness(*args, out=os.path.join(suite.dir, "cli", name), settle=2.0, **big)
                try:
                    shown = bool(re.search(expect, d.text()))
                    snap = d.snap(name)
                finally:
                    code = leave(d) if name != "launch" else quit_launcher(d)
                text = open(snap).read()
                ok = shown and code == 0
            else:
                r = sb.run(*args)
                text = r.stdout + r.stderr
                code = r.returncode
                first = next((line for line in r.stdout.splitlines() if line.strip()), "")
                ok = code == 0 and bool(re.search(expect, first))
            ev = suite.evidence(f"cli/{name}.txt", f"$ govrun {' '.join(args)}\nexit {code}\n{text}")
            suite.check(f"e7.cli.{name}", ok, ev, note=f"exit {code}")
        r = sb.run(name, "--help")
        suite.check(f"e7.cli.{name}.help", r.returncode == 0 and "Usage:" in r.stdout,
                    suite.evidence(f"cli/{name}-help.txt", r.stdout + r.stderr))
    r = sb.run("--help")
    suite.check("e7.cli.help", r.returncode == 0 and "Usage:" in r.stdout, suite.evidence("cli/help.txt", r.stdout))

    # An unknown flag: exit 2 and one error line.
    r = sb.run("--no-such-flag")
    errs = [line for line in r.stderr.splitlines() if line.lower().startswith("error")]
    suite.check("e7.cli.unknown-flag", r.returncode == 2 and len(errs) == 1,
                suite.evidence("cli/unknown-flag.txt", f"exit {r.returncode}\n{r.stderr}"),
                note=f"exit {r.returncode}, {len(errs)} error lines")


def keycard_case(suite):
    # Its own sandbox: the saved pick must not change the other cases' model.
    sb = suite.sandbox(name="keycard")
    sb.env["ANTHROPIC_API_KEY"] = KEY
    sb.fake.reset([{"text": "Done."}])
    env = {"OPENAI_BASE_URL": sb.fake.url + "/v1", "OPENAI_API_KEY": None, "SHELL": "/bin/zsh"}
    d = sb.harness("--plain", out=os.path.join(suite.dir, "keycard"), settle=1.5, env=env)
    # From the list: the pick is made and the card replaces the list.
    d.keys("/model\r")
    d.until("pick a model", 3.0)
    d.keys("gpt-5-mini")
    d.pump(0.3)
    d.keys("\r")
    opened = d.until("key needed \u00b7 OPENAI_API_KEY", 4.0)
    snap = d.snap("keycard-list")
    shown = " ".join(d.text().split())
    suite.check("e7.keycard.list-pick", opened and "pick a model" not in d.text()
                and "export OPENAI_API_KEY=\u2026" in shown
                and "then start govrun again \u00b7 gpt-5-mini stays selected" in shown, snap)
    d.keys("\x1b")
    closed = d.until("gpt-5-mini stays selected \u00b7 OPENAI_API_KEY not set", 3.0)
    policy = os.path.join(sb.repo, ".govrun", "policy.toml")
    saved = os.path.exists(policy) and 'model = "gpt-5-mini"' in open(policy).read()
    suite.check("e7.keycard.saved", closed and saved, d.snap("keycard-esc"),
                note="the pick is saved without its key" if saved else "no model line in the policy")
    # `/model <id>` typed: the same card; the key is pasted, masked.
    d.keys("/model gpt-5-mini\r")
    again = d.until("key needed \u00b7 OPENAI_API_KEY", 4.0)
    d.keys(PASTED)
    d.pump(0.5)
    masked_snap = d.snap("keycard-masked")
    masked = "\u2022" * len(PASTED) in d.text() and PASTED not in d.text()
    suite.check("e7.keycard.slash-model", again, masked_snap)
    suite.check("e7.keycard.masked", masked, masked_snap)
    d.keys("\r")
    # A notice, joined to the model switch it let through.
    kept = d.until("OPENAI_API_KEY for this session, not saved", 4.0)
    d.pump(1.0)
    _, done = turn(d, "hello", secs=10)
    used = [c for c in sb.fake.calls if c["model"] == "gpt-5-mini"]
    snap = d.snap("keycard-turn")
    suite.check("e7.keycard.used", kept and done and bool(used) and all(c["key_tail"] == PASTED[-11:] for c in used),
                snap, note=f"{len(used)} calls to gpt-5-mini with the pasted key")
    # A `!command` never sees it: the child's whole environment, to a file.
    d.keys("!env > t93-env.txt\r")
    d.pump(2.0)
    d.snap("keycard-bang-env")
    dump = os.path.join(sb.repo, "t93-env.txt")
    child = open(dump).read() if os.path.exists(dump) else ""
    suite.check("e7.keycard.bang-env", "PATH=" in child and PASTED not in child and "OPENAI_API_KEY=" not in child,
                suite.evidence("keycard-bang-env.txt", child or "no env written"),
                note="the child env lacks the pasted key" if child else "no env written")
    leave(d)
    on_disk = sb.grep_files(PASTED)
    suite.check("e7.keycard.not-on-disk", not on_disk,
                suite.evidence("keycard-disk.txt", "\n".join(on_disk) or "absent"))


def decision_case(suite):
    """The decision slot. The picker's last family, a pick that
    leaves the LLM alone (header and footer show the pair), `/decide test`
    against the loopback fake's `/v1/systemone` with its audit row, and
    `/decide off`. `/decide model` opens the decision list first. Its own sandbox: the saved pick stays out of the others."""
    sb = suite.sandbox(name="decision")
    sb.env["ANTHROPIC_API_KEY"] = KEY
    sb.fake.reset([{"text": "Done."}])
    env = decision_env(sb, "systemone")
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "decision"), settle=1.5, env=env)
    d.keys("/decide model\r")
    none = d.until("off \u00b7 the LLM alone", 3.0)
    none_snap = d.snap("decision-none")
    text = d.text()
    order = text.find("GPT-6 Luna \u00b7 OpenAI") < text.find("Jev \u00b7 TypeSafe AI")
    suite.check("e7.decision.none", none and order and text.find("GPT-6 Luna") >= 0, none_snap,
                note="/decide model: GPT-6 Luna, then Jev, then off")
    d.keys("\x1b")
    d.pump(0.3)
    # The picker: the decision family last, then a pick from it.
    d.keys("/model\r")
    d.until("pick a model", 3.0)
    d.keys("jev-latest")
    listed = d.until("Decision models \u00b7 answers, not text", 3.0)
    family_snap = d.snap("decision-family")
    d.keys("\r")
    # The pick opens the delegation card; Esc keeps annotate.
    card = d.until("What may jev do with asks?", 4.0)
    card_snap = d.snap("decision-card")
    d.keys("\x1b")
    kept = d.until("jev annotates every ask", 3.0)
    picked = d.until("decision model jev-latest \u00b7 answers beside", 4.0)
    suite.check("e7.decision.card", card and kept, card_snap, note="the card after the pick; Esc keeps annotate")
    d.pump(0.5)
    pair_snap = d.snap("decision-pair")
    shown = d.text()
    suite.check("e7.decision.family", listed and "works beside your LLM" in open(family_snap).read(), family_snap)
    suite.check("e7.decision.pick", picked and "+ jev" in shown and "decision:" not in shown, pair_snap,
                note="the header and the footer show <llm> + jev")
    # `/decide test`: one call to the fake, its typed answer and its row.
    calls = len(sb.fake.calls)
    d.keys("/decide test\r")
    answered = d.until("decision test \u00b7 jev-latest \u00b7 is_ok", 6.0)
    test_snap = d.snap("decision-test")
    asked = [c for c in sb.fake.calls[calls:] if c.get("path") == "/v1/systemone"]
    suite.check("e7.decision.test", answered and len(asked) == 1 and asked[0].get("questions") == ["is_ok"],
                test_snap, note=f"{len(asked)} decision call(s) to the fake")
    # The LLM still answers a turn on its own model.
    _, done = turn(d, "hello", secs=10)
    llm = [c.get("model") for c in sb.fake.calls if c.get("path") != "/v1/systemone"]
    suite.check("e7.decision.llm-stays", done and bool(llm) and all(m and not m.startswith("jev") for m in llm),
                d.snap("decision-turn"), note=f"LLM calls {llm}")
    d.keys("/decide off\r")
    off = d.until("decision model off", 3.0)
    d.pump(0.3)
    off_snap = d.snap("decision-off")
    suite.check("e7.decision.off", off and "+ jev" not in d.text(), off_snap)
    leave(d)
    # The turn-end checkpoint writes its own row, counted apart.
    evs = [e for e in new_events(sb.home, before) if e.get("type") == "decision" and e.get("purpose") != "checkpoint"]
    ev = suite.evidence("decision/events.json", evs)
    suite.check("e7.decision.audit", len(evs) == 1 and evs[0].get("purpose") == "decision test"
                and evs[0].get("model") == "jev-latest", ev, note=f"{len(evs)} decision row(s)")


def goal_case(suite):
    """A goal with a check command keeps the session going. A
    headless `govrun run --queue` task carries `--goal ... --check "test -f
    done.txt"`; the fake creates the file on the third turn, the loop stops
    with `goal met` and the receipt shows 3 turns. Its own sandbox."""
    sb = suite.sandbox(name="goal")
    sb.env["ANTHROPIC_API_KEY"] = KEY
    sb.fake.reset([
        {"text": "Working on it."},
        {"text": "Still working."},
        {"text": "", "tools": [{"name": "bash", "input": {"command": "touch done.txt"}}]},
        {"text": "Created done.txt."},
    ])
    tasks = os.path.join(sb.root, "goal.txt")
    with open(tasks, "w") as f:
        f.write('make the marker file --goal done.txt exists --check "test -f done.txt"\n')
    r = sb.run("run", "--queue", tasks, timeout=90)
    out = r.stdout + r.stderr
    ev = suite.evidence("goal/out.txt", f"exit {r.returncode}\n{out}")
    made = os.path.exists(os.path.join(sb.repo, "done.txt"))
    msgs = [c for c in sb.fake.calls if c.get("path") != "/v1/systemone"]
    suite.check("e7.goal.met", r.returncode == 0 and made and "goal met by the check" in out, ev,
                note=f"exit {r.returncode}, done.txt {'made' if made else 'missing'}, {len(msgs)} model calls")
    suite.check("e7.goal.receipt", "met by the check \u00b7 3 turns" in out, ev,
                note="the receipt's goal row names the check and 3 turns")


def rate_case(suite):
    """A finished task is one row of the learning record; the
    rating line shows on the notice row (`[learning] every = 1` here), 3
    rates it, `/rate 1` rates it again, and both ratings are audit rows.
    Its own sandbox."""
    sb = suite.sandbox(name="rate")
    saved = set_user_config(sb, "[learning]\nevery = 1\n")
    sb.fake.reset([{"text": "Looking.", "tools": [{"name": "bash", "input": {"command": "ls"}}]},
                   {"text": "Done."}])
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "rate"), settle=1.5)
    try:
        _, done = turn(d, "list the files", secs=12)
        asked = d.until("rate the last task? 1 bad", 4.0)
        line_snap = d.snap("rate-line")
        d.keys("3")
        rated = d.until("rated 3 \u00b7 thanks", 4.0)
        rated_snap = d.snap("rate-3")
        d.keys("/rate 1\r")
        again = d.until("rated 1 \u00b7 thanks", 4.0)
        d.snap("rate-1")
    finally:
        leave(d)
        restore_user_config(sb, saved)
    record = os.path.join(sb.repo, ".govrun", "learning", "record.jsonl")
    rows = [json.loads(x) for x in open(record).read().splitlines()] if os.path.exists(record) else []
    evs = new_events(sb.home, before)
    learning = [e for e in evs if e.get("type") == "learning"]
    ratings = [e.get("value") for e in evs if e.get("type") == "rating"]
    ev = suite.evidence("rate/record.json", {"rows": rows, "learning": learning, "ratings": ratings})
    suite.check("e7.rate.row", done and len(rows) == 1 and rows[0].get("approach") == "plain"
                and rows[0].get("check") == "none" and "list the files" not in open(record).read()
                and len(learning) == 1, ev, note=f"{len(rows)} rows, {len(learning)} learning events")
    suite.check("e7.rate.line", asked, line_snap, note="the notice row asks after the task")
    suite.check("e7.rate.key", rated, rated_snap)
    suite.check("e7.rate.slash", again and bool(rows) and rows[0].get("rating") == 1 and ratings == [3, 1], ev,
                note=f"row rating {rows[0].get('rating') if rows else None}, audit {ratings}")


def bench_case(suite):
    """`govrun bench --approach test-first --retry 1` on two tasks
    against the fake: every check fails, so each task runs twice; the rows
    carry the model, the arm, the attempt and the retry count, the report
    groups them by model and approach, and the run's record has one row
    per attempt. Its own sandbox."""
    sb = suite.sandbox(name="bench-arms")
    sb.env["ANTHROPIC_API_KEY"] = KEY
    for part in ("tasks", "fixtures"):
        src = os.path.join(TREE, "bench", part)
        if os.path.isdir(src) and not os.path.exists(os.path.join(sb.repo, "bench", part)):
            shutil.copytree(src, os.path.join(sb.repo, "bench", part))
    if "--approach" not in sb.run("bench", "--help").stdout:
        suite.check("e7.bench.arms", False, note="bench has no --approach in this binary")
        return
    sb.fake.reset([])
    out = os.path.join(sb.root, "arms.json")
    r = sb.run("bench", "--tasks", "py-fix,read-heavy", "--config", "baseline", "--approach", "test-first",
               "--retry", "1", "--max-calls", "40", "--out", out, timeout=300)
    ev = suite.evidence("bench-arms/out.txt", f"exit {r.returncode}\n{r.stdout}\n{r.stderr}")
    res = json.load(open(out)) if os.path.exists(out) else {"rows": []}
    rows = res.get("rows", [])
    got = [(x.get("task"), x.get("approach"), x.get("attempt"), x.get("retries")) for x in rows]
    want = [("py-fix", "test-first", 1, 1), ("py-fix", "test-first", 2, 1),
            ("read-heavy", "test-first", 1, 1), ("read-heavy", "test-first", 2, 1)]
    suite.check("e7.bench.arms", r.returncode == 0 and got == want
                and all(x.get("model") == "claude-sonnet-5" and x.get("mid_checks", 0) >= 1 for x in rows),
                ev, note=f"rows {got}")
    md_path = os.path.splitext(out)[0] + ".md"
    md = open(md_path).read() if os.path.exists(md_path) else ""
    suite.check("e7.bench.grouped", "## By model and approach" in md
                and "| claude-sonnet-5 | test-first | 4 | 0 | 2 |" in md,
                suite.evidence("bench-arms/report.md", md or "no report"))
    rec = os.path.splitext(out)[0] + ".record.jsonl"
    recs = [json.loads(x) for x in open(rec).read().splitlines()] if os.path.exists(rec) else []
    suite.check("e7.bench.record", [(x.get("attempt"), x.get("check")) for x in recs]
                == [(1, "failed"), (2, "failed"), (1, "failed"), (2, "failed")],
                suite.evidence("bench-arms/record.json", recs), note=f"{len(recs)} record rows")


def mcp_case(suite):
    """`/mcp add` with `--url` writes the user config (never the
    repository's policy), starts a remote server (the fake's loopback
    `/mcp` route, Streamable HTTP) and lists its tool; one call to it runs
    through the gate and is audited with the server and its host."""
    sb = suite.sandbox(name="mcp")
    sb.env["ANTHROPIC_API_KEY"] = KEY
    sb.fake.reset([
        {"text": "", "tools": [{"name": "mcp__words__lookup", "input": {"q": "govern"}}]},
        {"text": "Done."},
    ])
    policy = os.path.join(sb.repo, ".govrun", "policy.toml")
    policy_before = open(policy).read() if os.path.exists(policy) else None
    before = set(audit_files(sb.home))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "mcp"), settle=1.5)
    d.keys(f"/mcp add words --url {sb.fake.url}/mcp\r")
    listed = d.until("mcp__words__lookup", 10.0)
    add_snap = d.snap("mcp-add")
    turn(d, "look up govern", answer="y", secs=15)
    call_snap = d.snap("mcp-call")
    leave(d)
    configs = [os.path.join(r, f) for r, _, fs in os.walk(sb.home) for f in fs if f == "config.toml"]
    cfg = "".join(open(c).read() for c in configs)
    policy_after = open(policy).read() if os.path.exists(policy) else None
    ev = suite.evidence("mcp/config.txt", cfg)
    suite.check("e7.mcp.add", listed and "[mcp.words]" in cfg and f'url = "{sb.fake.url}/mcp"' in cfg
                and policy_after == policy_before, add_snap,
                note="tool listed, user config written, the repository's policy untouched")
    results = [r for c in sb.fake.calls for r in (c.get("tool_results") or [])]
    answered = any("remote answer for" in json_text(r) for r in results)
    suite.check("e7.mcp.call", answered and any(m["method"] == "tools/call" for m in sb.fake.mcp_seen), call_snap,
                note=f"{len(sb.fake.mcp_seen)} requests at the fake's /mcp")
    evs = new_events(sb.home, before)
    started = [e for e in evs if e.get("type") == "tool_call_started" and e.get("tool") == "mcp"]
    dest = [e for e in evs if e.get("type") == "network_destination" and e.get("initiator") == "mcp"]
    aev = suite.evidence("mcp/events.json", started + dest)
    suite.check("e7.mcp.audit", len(started) == 1 and started[0].get("summary") == "words.lookup"
                and len(dest) == 1 and dest[0].get("host") == "127.0.0.1" and dest[0].get("port") == sb.fake.port,
                aev, note=f"{len(started)} mcp call(s), {len(dest)} destination row(s)")


def json_text(v):
    """A tool result as text, whatever shape the fake recorded it in."""
    return v if isinstance(v, str) else str(v)


def keyless_case(suite):
    """With no search key and no search MCP server, search says
    it is keyless: `govrun doctor` prints the line and the welcome's mode
    line ends with `search: keyless`. (The tool's own result line is a unit
    test: a keyless search would leave the loopback.)"""
    sb = suite.sandbox(name="keyless")
    sb.env["ANTHROPIC_API_KEY"] = KEY
    line = "keyless search: instant answers and Wikipedia only \u00b7 export BRAVE_API_KEY or TAVILY_API_KEY"
    r = sb.run("doctor")
    ev = suite.evidence("keyless/doctor.txt", r.stdout)
    suite.check("e7.search.keyless.doctor", line in r.stdout, ev)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "keyless"), settle=1.5)
    shown = d.until("search: keyless", 4.0)
    snap = d.snap("keyless-welcome")
    leave(d)
    suite.check("e7.search.keyless.welcome", shown, snap)


def quit_launcher(d):
    """The launcher: Esc closes the form, `q` quits."""
    d.keys("\x1b")
    d.keys("q")
    code = d.wait_exit(4.0)
    if code is None:
        code = d.quit()
    else:
        d.close()
    return code
