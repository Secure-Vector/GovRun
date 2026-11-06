"""E20 golden screens: one snapshot per surface (welcome plain, welcome in
the full view, /help, the keys overlay, the launcher form, the agents strip
after a scripted team, the "key needed" card, a turn with tool calls quiet,
opened and as rows, three levels of agents as rows, the decision family of `/model` and the `<llm> + <decision>` pair, the command list (`/`, `/mo`, `/mode `), the Bedrock
"not enabled" card) and size (80x24,
120x40), normalised (timers and elapsed seconds, session and task ids and the
git branch masked; cost, versions and dates compared), diffed against evals/golden/<surface>-<cols>x<rows>.txt.
`--update` writes the goldens instead (those rows skip, saying so); a diff
is written as a unified diff next to the screen. The `-ascii` surfaces run with
`GOVRUN_GLYPHS=ascii` and also check that every cell is ASCII but the ` · `
inside the brand and help text. Below the launcher's floor
size its golden is the help it prints instead of the view.

Each surface starts in its own fresh sandbox, with reduced motion, so an
earlier session or an animation frame never shows in the snapshot.
"""
import difflib
import os
import re

from fake import scenario
from screens import mask_tmp_root
from sandbox import FULL, bedrock_env, decision_env, keep_notify, turn
from suites.e13_providers import uncomment_tiers

HERE = os.path.dirname(os.path.abspath(__file__))
GOLDEN = os.path.join(os.path.dirname(HERE), "golden")
SIZES = ((80, 24), (120, 40))
# surface -> (args, keys[, env]); `govrun` alone is the harness, FULL is the launcher around it
SURFACES = {
    "welcome-plain": (["--plain"], []),
    "welcome-full": (list(FULL), []),
    # The same screen with `[launcher] governance = "open"`: the column beside the tile.
    "welcome-full-open": (list(FULL), [], {"GOVRUN_GOVERNANCE": "open"}),
    "help": (["--plain"], ["/help\r"]),
    "keys": (["--plain"], ["?"]),
    "launcher": (["launch"], []),
    # `[launcher] rail_width = 24, governance_width = 48`: the rail and the column at the widths the user set.
    "welcome-full-widths": (list(FULL), [], {"GOVRUN_GOVERNANCE": "open"}),
    # The agents strip under the input box after a scripted team (E1's two children).
    "agents-strip": (["--plain"], []),
    # `GOVRUN_GLYPHS=ascii`: the welcome, /help and the launcher draw only ASCII
    # (the ` · ` inside the brand and help text is the one other character).
    "welcome-plain-ascii": (["--plain"], [], {"GOVRUN_GLYPHS": "ascii"}),
    "help-ascii": (["--plain"], ["/help\r"], {"GOVRUN_GLYPHS": "ascii"}),
    "launcher-ascii": (["launch"], [], {"GOVRUN_GLYPHS": "ascii"}),
    # The command list as you type: bare `/` (every command, `/help all` order),
    # `/mo` filtered, and `/mode ` listing its words with their meaning.
    "palette-slash": (["--plain"], ["/"]),
    "palette-mo": (["--plain"], ["/mo"]),
    "palette-mode": (["--plain"], ["/mode "]),
    # The "key needed" card after `/model <id>` for a model whose key is not set.
    "key-card": (["--plain"], ["/model deepseek-v4-pro\r"], {"DEEPSEEK_API_KEY": None, "SHELL": "/bin/zsh"}),
    "key-card-ascii": (["--plain"], ["/model deepseek-v4-pro\r"],
                       {"DEEPSEEK_API_KEY": None, "SHELL": "/bin/zsh", "GOVRUN_GLYPHS": "ascii"}),
    # A turn with three reads (one an error), quiet (the default): the model's words only, no fold line.
    "turn-calls": (["--plain"], []),
    # The model's markdown drawn, not shown raw: a heading, bold, nested bullets, a numbered list under a bold line, a code block and a quote.
    "markdown": (["--plain"], []),
    # The same turn with `[ui] transcript = "rows"` and its fold opened: Tab selects it, Enter opens its rows.
    "turn-calls-open": (["--plain"], ["\t", "\r"]),
    # The same turn with `[ui] transcript = "rows"`: every call on its own row.
    "turn-calls-rows": (["--plain"], []),
    # Three levels of agents calling agents (`[team] max_depth = 3`), rows: Tab picks the top
    # `agent` row, Enter opens one level, Shift-Tab moves down to the child's `agent` row.
    "agents-nested": (["--plain"], ["\t", "\r", "\x1b[Z", "\r", "\x1b[Z", "\r"]),
    # The pinned drawer: `g` after the turn, then (0.6 s later, past the
    # 300 ms word window) a task typed, the text in the input. At 80 the drawer
    # starts closed and `g` opens it over the transcript; at 120 it starts open
    # beside the transcript and `g` hides it.
    "drawer-typed": (["--plain"], ["g", "fix the build"]),
    # The two off notes under the welcome: no runtime file says install the app (with
    # the address where it fits); a runtime file says it is installed but not running.
    "app-off-install": (["--plain"], []),
    "app-off-installed": (["--plain"], []),
    # `/model` filtered to the decision family (its key not set),
    # and the header and footer pair with `[decision] model` in the user's config.
    "decision-family": (["--plain"], ["/model\r", "jev"], {"TYPESAFE_API_KEY": None}),
    "decision-pair": (["--plain"], [], {"TYPESAFE_API_KEY": "evaltypesafe-fake-key-0000"}),
    # A policy ask with the decision model's reading on its row
    # (annotate), and the delegation card from `/decide delegate`.
    # `--manual`: auto-approve (on by default) would answer the ask itself.
    "decision-ask": (["--plain", "--enforce", "--manual"], []),
    "delegation-card": (["--plain"], ["/decide delegate\r"], {"TYPESAFE_API_KEY": "evaltypesafe-fake-key-0000"}),
    # A `/decide` answer's `decided:` line, then a turn and its
    # `checkpoint:` line.
    "decided-checkpoint": (["--plain"], []),
    # `/decide` alone: the card that writes the question row by row.
    "decide-card": (["--plain"], ["/decide\r"], {"TYPESAFE_API_KEY": "evaltypesafe-fake-key-0000"}),
    # `/decide model`, the decision list: GPT-6 Luna (its key not
    # set), then Jev (key set, the slot's model), then off.
    "decide-list": (["--plain"], ["/decide model\r"], {"TYPESAFE_API_KEY": "evaltypesafe-fake-key-0000",
                                                        "OPENAI_API_KEY": None}),
    # After a turn, `/queue` on an empty queue: its line is a notice on
    # the row under the status line (shot within its 6 seconds), not in the transcript.
    "notice": (["--plain"], ["/queue\r"]),
    # `@` in the input: the small file picker above the input box (files, folders, sizes).
    "at-picker": (["--plain"], ["@"]),
    # `/model` with a Bedrock model the account has not enabled (the
    # fake control plane says NOT_AVAILABLE): the card with the console step.
    # A `--features bedrock` binary only.
    "bedrock-access": (["--plain", "--model", "us.anthropic.claude-haiku-5-5"], ["/model us.amazon.nova-pro-v1:0\r"]),
}
# Surfaces run with the Bedrock environment (the fake's runtime and control
# plane): base model id -> the control plane's answer.
BEDROCK_SURFACES = {"bedrock-access": {"amazon.nova-pro-v1:0": "NOT_AVAILABLE"}}
# The one non-ASCII character an ASCII surface may show: the ` · ` separator
# inside the brand and help text constants.
ASCII_ALLOWED = {"·"}
# Surfaces that first run a scripted turn: (fake scenario, prompt, the text that ends it).
TURNS = {"markdown": ("e20-markdown", "summarise", "Run it twice before you merge."),
         "agents-strip": ("e1-team", "split the work", "Both children finished."),
         "turn-calls": ("e20-calls", "read the files", "Both files are short."),
         "turn-calls-open": ("e20-calls", "read the files", "Both files are short."),
         "turn-calls-rows": ("e20-calls", "read the files", "Both files are short."),
         "agents-nested": ("e20-nested", "hand the work down", "Three levels finished."),
         "drawer-typed": ("e20-calls", "read the files", "Both files are short."),
         "notice": ("e20-calls", "read the files", "Both files are short.")}
# Surfaces shot as soon as this notice shows on the row under the status line.
NOTICES = {"notice": "queue: empty \u00b7 /queue <task> adds one"}
# Keys sent first at one width: at 120 the drawer starts open beside the
# transcript and takes Tab, so `g` hides it.
SIZE_KEYS = {"agents-nested": {120: ["g"]}}
# Surfaces shot at their own sizes instead of SIZES.
ONLY_SIZES = {"welcome-full-widths": ((180, 45),)}
# Surfaces started with this text as the sandbox user's config.toml.
CONFIGS = {"welcome-full-widths": "[launcher]\nrail_width = 24\ngovernance_width = 48\n",
           "turn-calls-rows": "[ui]\ntranscript = \"rows\"\n",
           "agents-nested": "[ui]\ntranscript = \"rows\"\n",
           "turn-calls-open": "[ui]\ntranscript = \"rows\"\n",
           "decision-pair": "[decision]\nmodel = \"jev-latest\"\n",
           "decision-ask": "[decision]\nmodel = \"jev-latest\"\n",
           "delegation-card": "[decision]\nmodel = \"jev-latest\"\n",
           "decided-checkpoint": "[decision]\nmodel = \"jev-latest\"\n",
           "decide-card": "[decision]\nmodel = \"jev-latest\"\n",
           "decide-list": "[decision]\nmodel = \"jev-latest\"\n"}
# Surfaces that wait on a policy ask the decision model read: the
# fake LLM asks for bash, a policy rule asks, the fake decision model answers
# `low` at 0.94; (prompt, the text the screen waits for).
DECISION_ASKS = {"decision-ask": ("build it", "jev: risk low 0.94")}
# Surfaces that ask the decision model with `/decide`, then run a turn: (the line typed, the prompt, the text the screen waits for).
DECIDES = {"decided-checkpoint": ("/decide which module owns this? | auth, billing, api", "build it",
                                  "checkpoint: done against")}
ASK_RULE = ('  { match = { tool = "bash" }, verdict = "ask", reason = "shell asks" },\n'
            '  { match = { tool = ["edit", "write"')
# Surfaces whose sandbox user has the app's runtime file (`~/.securevector/runtime.json`).
RUNTIME_FILES = {"app-off-installed": '{"web_port": 8741}\n'}
# Only what changes run to run is masked: timers and elapsed seconds,
# session and task ids, and the git branch. Cost, versions and dates are
# compared. The temp dir (random per run) reads <tmp>.
MASKS = [
    # The footer names the shell's folder: the sandbox's temp name changes
    # run to run, its length does not (mkdtemp's eight characters). First, so the
    # id mask below never takes an all-hex name.
    (re.compile(r"[a-z0-9_]{8}/repo\b"), "<tmpdir>/repo"),
    # Cut from the left to the room the row leaves (`…eval-help-80x24-<tmpdir>/repo`):
    # how much of the temp name shows moves with the status row's layout, so
    # the cut folder reads as its tail alone (`<` is the cut in ASCII).
    (re.compile(r"(…|<)[^\s…<>·]*<tmpdir>/repo\b"), r"\1<tmpdir>/repo"),
    (re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"), "<uuid>"),
    (re.compile(r"\b(?=[0-9a-f]*\d)[0-9a-f]{8}\b"), "<id>"),
    (re.compile(r"\b\d\d:\d\d(?::\d\d)?\b"), "<timer>"),
    (re.compile(r"\bjust now\b|\b\d+\s?(?:s|m|min|h) ago\b"), "<ago>"),
    (re.compile(r"(?<= · )(?:main|master)\*?(?= · )"), "<branch>"),
    # A `decided:` line's latency (`· jev · 240 ms ·`).
    (re.compile(r"(?<= · jev · )\d+ ms\b"), "<ms>"),
    # The drawer's Timeline header: the turn's elapsed time (`5 steps · 18 ms`).
    # While the turn runs it reads `… · 52 ms so far)` (the drawer is open at
    # start where it fits, so a mid-turn screen shows it).
    (re.compile(r"(?<=(?:p|s) · )\d+(?:\.\d+)?\s?(?:ms|s|m)(?=\)| so far\))"), "<elapsed>"),
]


def normalise(text, root):
    out = []
    for line in mask_tmp_root(text, root).splitlines():
        for rx, sub in MASKS:
            line = rx.sub(sub, line)
        out.append(line.rstrip())
    while out and not out[-1]:
        out.pop()
    return "\n".join(out) + "\n"


def write_user_config(sb, text):
    """Writes `text` as the sandbox user's config.toml (the folder `govrun doctor` names)."""
    path = os.path.join(sb.data_dir(), "config.toml")
    for line in sb.run("doctor").stdout.splitlines():
        if line.startswith("config: "):
            path = line[len("config: "):].split(" (")[0].strip()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(keep_notify(text))  # the sandbox's [notify] off stays


def capture(suite, name, args, keys, cols, rows, extra=None):
    keys = SIZE_KEYS.get(name, {}).get(cols, []) + list(keys)
    sb = suite.sandbox(name=f"{name}-{cols}x{rows}", cols=cols, rows=rows)
    if name in CONFIGS:
        write_user_config(sb, CONFIGS[name])
    if name in RUNTIME_FILES:
        os.makedirs(os.path.join(sb.home, ".securevector"), exist_ok=True)
        with open(os.path.join(sb.home, ".securevector", "runtime.json"), "w") as f:
            f.write(RUNTIME_FILES[name])
    if name in TURNS:
        sb.fake.reset(scenario(TURNS[name][0]))
    extra = dict(extra or {})
    if name in DECISION_ASKS:
        extra.update(decision_env(sb, "systemone"))
        pol = os.path.join(sb.repo, ".govrun", "policy.toml")
        uncomment_tiers(sb)
        with open(pol) as f:
            text = f.read()
        with open(pol, "w") as f:
            f.write(text.replace('  { match = { tool = ["edit", "write"', ASK_RULE, 1))
        sb.fake.reset([{"text": "Building.", "tools": [{"name": "bash", "input": {"command": "echo built"}}]},
                       {"text": "Done."}])
        sb.fake.decision = "low"
    if name in DECIDES:
        extra.update(decision_env(sb, "systemone"))
        sb.fake.reset([{"text": "Done."}])
        sb.fake.decision = "low"
    if name in BEDROCK_SURFACES:
        extra.update(bedrock_env(sb))
        sb.fake.bedrock_access = dict(BEDROCK_SURFACES[name])
    d = sb.harness(*args, out=os.path.join(suite.dir, "screens"), cols=cols, rows=rows, settle=2.0,
                   env=dict({"GOVRUN_REDUCED_MOTION": "1"}, **extra))
    try:
        if name in TURNS:
            _, prompt, done = TURNS[name]
            turn(d, prompt, done=done, secs=40)
            # Past the done face's two seconds (the status line's and each
            # child's), so the shot is the rest state.
            d.pump(2.5)
        if name in DECISION_ASKS:
            prompt, wait = DECISION_ASKS[name]
            d.keys(prompt + "\r")
            d.until(wait, 20)
            d.pump(2.5)
        if name in DECIDES:
            line, prompt, wait = DECIDES[name]
            d.keys(line, settle=0.4)
            d.keys("\r", settle=0.6)
            d.until("decided:", 10)
            d.keys(prompt + "\r")
            d.until(wait, 20)
            d.pump(2.5)
        if name in NOTICES:
            # Shot the moment the notice shows: well inside its
            # 6 seconds however slow the machine.
            for k in keys:
                d.keys(k, settle=0.1)
            d.until(NOTICES[name], 5)
        else:
            for k in keys:
                d.keys(k, settle=0.6)
            d.pump(0.5)
        snap = d.snap(f"{name}-{cols}x{rows}")
        # Below its floor size the launcher prints its help and exits 0: that
        # plain path is the surface at this size.
        alive = d.alive() or (name.startswith("launcher") and d.exit_code == 0)
    finally:
        d.quit()
    with open(snap) as f:
        return normalise(f.read(), sb.root), snap, alive


def refusal(suite, name, args, cols, rows):
    """Below 120x30 `govrun launch` says why and exits 2 (no golden screen)."""
    sb = suite.sandbox(name=f"{name}-{cols}x{rows}", cols=cols, rows=rows)
    d = sb.harness(*args, out=os.path.join(suite.dir, "screens"), cols=cols, rows=rows, settle=1.0,
                   env=dict({"GOVRUN_REDUCED_MOTION": "1"}, **({"GOVRUN_GLYPHS": "ascii"} if name.endswith("ascii") else {})))
    try:
        code = d.wait_exit(5.0)
        snap = d.snap(f"{name}-{cols}x{rows}")
        shown = "needs a window of at least 120x30" in " ".join(d.text().split())
    finally:
        d.quit()
    suite.check(f"e20.{name}.{cols}x{rows}.refusal", code == 2 and shown, snap, note=f"exit {code}")


def run(suite):
    update = bool(getattr(suite, "update", False))
    if update:
        os.makedirs(GOLDEN, exist_ok=True)
    for name, (args, keys, *extra) in SURFACES.items():
        if name in BEDROCK_SURFACES and "bedrock" not in getattr(suite, "features", ()):
            for cols, rows in SIZES:
                suite.skip(f"e20.{name}.{cols}x{rows}", "binary lacks bedrock")
            continue
        for cols, rows in ONLY_SIZES.get(name, SIZES):
            if list(args) == ["launch"] and cols < 120:
                refusal(suite, name, args, cols, rows)
                continue
            if list(args) == list(FULL) and cols < 120:
                continue  # the launcher view opens from 120x30 (below, `govrun launch` says so and exits 2); `govrun` alone is the harness at every size
            cid = f"e20.{name}.{cols}x{rows}"
            text, snap, alive = capture(suite, name, args, keys, cols, rows, *extra)
            gold = os.path.join(GOLDEN, f"{name}-{cols}x{rows}.txt")
            if not alive or not text.strip():
                suite.check(cid, False, snap, note="the program was not running or drew nothing")
                continue
            if name.endswith("-ascii"):
                bad = sorted({ch for ch in text if ord(ch) > 127 and ch not in ASCII_ALLOWED})
                suite.check(f"{cid}.only-ascii", not bad, snap,
                            note=f"non-ASCII cells: {' '.join(bad)}" if bad else "every cell is ASCII but ` · `")
            if update:
                with open(gold, "w") as f:
                    f.write(text)
                suite.skip(cid, "--update wrote the golden", gold)
                continue
            if not os.path.exists(gold):
                suite.check(cid, False, snap, note="no golden yet: run with --update")
                continue
            with open(gold) as f:
                want = f.read()
            diff = list(difflib.unified_diff(want.splitlines(), text.splitlines(), "golden", "now", lineterm=""))
            ev = suite.evidence(f"diff/{name}-{cols}x{rows}.diff", "\n".join(diff) or "no difference")
            changed = sum(1 for line in diff if line[:1] in "+-" and line[:3] not in ("+++", "---"))
            suite.check(cid, not diff, ev if diff else snap,
                        note=f"{changed} lines differ, see the diff" if diff else "matches the golden")
