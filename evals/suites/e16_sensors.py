"""E16 sensors: after an edit the brief's commands run, scoped per crate
(`cargo test` becomes `cargo test -p <crate>`), with sensor audit events;
they never modify the tree; a sensor-timeout budget stops a slow sensor.
With the newer sensor work (`sensor-check`: `govrun init` writes check-only
formatter commands) also: a command runs only for the file types it owns,
the `checking` row shows while a sensor runs, and Ctrl-C cancels it.

`cargo` here is a shim in the sandbox's bin dir that logs its argv (and
sleeps when asked); no real cargo runs. The lint is a Python script outside
the repo that only parses the file.
"""
import hashlib
import os
import re
import subprocess
import sys
import time

from audit import all_events, of
from sandbox import Sandbox, leave, turn

CHECK = "import ast, sys\nif sys.argv[1].endswith('.py'):\n    ast.parse(open(sys.argv[1]).read())\n"


def detect(suite):
    """`sensor-check` when `govrun init` in a Python project writes a
    check-only formatter (`--check`)."""
    sb = Sandbox(suite.binary, "e16probe", os.path.join(suite.dir, "probe"), init=False)
    try:
        with open(os.path.join(sb.repo, "pyproject.toml"), "w") as f:
            f.write('[project]\nname = "probe"\nversion = "0.1.0"\n')
        sb.run("init")
        brief = os.path.join(sb.repo, ".govrun", "brief.md")
        fmt = [line for line in open(brief) if line.startswith("- fmt:")] if os.path.exists(brief) else []
        if fmt and "--check" in fmt[0]:
            suite.features.add("sensor-check")
        return fmt[0].strip() if fmt else "no fmt line"
    finally:
        sb.close()


def tree_hash(root):
    out = {}
    for dp, dn, fn in os.walk(root):
        dn[:] = [d for d in dn if d not in (".git", ".govrun")]
        for f in fn:
            p = os.path.join(dp, f)
            with open(p, "rb") as fh:
                out[os.path.relpath(p, root)] = hashlib.sha256(fh.read()).hexdigest()
    return out


def setup(sb):
    log = os.path.join(sb.root, "cargo.log")
    slow = os.path.join(sb.root, "cargo.slow")
    shim = os.path.join(sb.bin_dir, "cargo")
    with open(shim, "w") as f:
        f.write(f"#!{sys.executable}\nimport os, sys, time\n"
                f"open({log!r}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n"
                f"if os.path.exists({slow!r}): time.sleep(float(open({slow!r}).read()))\n")
    os.chmod(shim, 0o755)
    check = os.path.join(sb.root, "check.py")
    with open(check, "w") as f:
        f.write(CHECK)
    for c in "ab":
        os.makedirs(os.path.join(sb.repo, "crates", c, "src"))
        with open(os.path.join(sb.repo, "crates", c, "Cargo.toml"), "w") as f:
            f.write(f'[package]\nname = "crate-{c}"\nversion = "0.1.0"\n')
        with open(os.path.join(sb.repo, "crates", c, "src", "lib.rs"), "w") as f:
            f.write("pub fn f() {}\n")
    return log, slow, check


def brief(sb, commands, options=()):
    path = os.path.join(sb.repo, ".govrun", "brief.md")
    if not hasattr(sb, "_brief"):
        sb._brief = open(path).read()
    text = sb._brief
    for key, cmd in commands.items():
        # `init` may already have detected a command for the key: replace it.
        text = re.sub(rf"(?m)^- {key}:.*$", lambda m: f"- {key}: {cmd}", text, count=1)
    if options:
        text = text.rstrip("\n") + "\n" + "".join(f"- {o}\n" for o in options)
    with open(path, "w") as f:
        f.write(text)


def edit(path, old, new):
    return {"name": "edit", "input": {"path": path, "old": old, "new": new}}


def shim_procs(sb):
    """The `pid args` lines of cargo shims from this sandbox still running."""
    pat = os.path.join(sb.bin_dir, "cargo")
    out = subprocess.run(["ps", "-Ao", "pid=,args="], capture_output=True, text=True).stdout
    return [line.strip() for line in out.splitlines() if pat in line]


def reap_shims(sb):
    """Stop shims an earlier case left sleeping (they are only ever ours)."""
    for line in shim_procs(sb):
        try:
            os.kill(int(line.split()[0]), 9)
        except (ProcessLookupError, ValueError):
            pass
    time.sleep(0.2)


def run(suite):
    fmt = detect(suite)
    sb = suite.sandbox(name="box")
    log, slow, check = setup(sb)
    sb.git("add", "-A")
    sb.git("-c", "user.email=eval@example.invalid", "-c", "user.name=eval", "commit", "-qm", "crates")

    # Scoped per crate, events recorded, the tree left as the edit made it.
    brief(sb, {"test": "cargo test", "lint": f"python3 {check} {{file}}"})
    before = tree_hash(sb.repo)
    sb.fake.reset([{"text": "Editing.", "tools": [edit("crates/b/src/lib.rs", "pub fn f() {}",
                                                      "pub fn f() {}\npub fn g() {}")]}, {"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "scope"), settle=1.5)
    rows = []
    try:
        _, ok = turn(d, "add g", sample=lambda dr: rows.extend(r for r in dr.lines() if "checking" in r), secs=20)
        snap = d.snap("scope")
    finally:
        leave(d)
    ran = open(log).read().splitlines() if os.path.exists(log) else []
    suite.check("e16.scoped-per-crate", ran == ["test -p crate-b"], suite.evidence("scope/cargo.log", "\n".join(ran)),
                note=f"cargo argv {ran}")
    evs = of(all_events(sb.home), "sensor_ran")
    suite.check("e16.events", {"test"} <= {e.get("tool") for e in evs}, snap,
                note=f"sensor events {[e.get('tool') for e in evs]} (the python lint does not own a .rs file, so it never runs)")
    after = tree_hash(sb.repo)
    changed = sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))
    suite.check("e16.tree-unchanged", ok and changed == ["crates/b/src/lib.rs"],
                suite.evidence("scope/changed.txt", "\n".join(changed)), note=f"changed {changed}")
    with open(os.path.join(sb.repo, "crates", "b", "src", "lib.rs")) as f:
        suite.check("e16.edit-intact", f.read() == "pub fn f() {}\npub fn g() {}\n", snap,
                    note="the edited file is exactly the edit")

    # The `checking` row while a slow sensor runs, then Ctrl-C cancels it.
    with open(slow, "w") as f:
        f.write("25")
    sb.fake.reset([{"text": "Editing.", "tools": [edit("crates/a/src/lib.rs", "pub fn f() {}",
                                                      "pub fn f() {}\npub fn h() {}")]}, {"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "cancel"), settle=1.5)
    try:
        d.keys("add h\r")
        end = time.time() + 10
        while time.time() < end and not shim_procs(sb):
            d.pump(0.2)
        d.pump(0.5)
        running = bool(shim_procs(sb))
        seen = any("checking" in r for r in d.lines())
        snap = d.snap("checking")
        t0 = time.time()
        d.keys("\x03")
        while time.time() < t0 + 5 and shim_procs(sb):
            d.pump(0.1)
        gone = time.time() - t0
        left = shim_procs(sb)
        snap2 = d.snap("cancelled")
    finally:
        leave(d)
        os.remove(slow)
        reap_shims(sb)
    if not running:
        suite.skip("e16.checking-row", "the slow sensor never started in this run", snap)
        suite.skip("e16.cancel-on-ctrl-c", "the slow sensor never started in this run", snap)
    else:
        suite.check("e16.checking-row", seen, snap, needs="sensor-check")
        suite.check("e16.cancel-on-ctrl-c", not left, snap2, note=f"sensor still running {gone:.1f} s after Ctrl-C",
                    needs="sensor-check")

    # Owned file types: a Python lint never runs for a Markdown edit.
    brief(sb, {"lint": f"python3 {check} {{file}}"})
    n = len(of(all_events(sb.home), "sensor_ran"))
    sb.fake.reset([{"text": "Editing.", "tools": [edit("README.md", "# sample", "# sample repository")]},
                   {"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "owned"), settle=1.5)
    try:
        turn(d, "retitle", secs=15)
        snap = d.snap("owned")
    finally:
        leave(d)
    lint = [e for e in of(all_events(sb.home), "sensor_ran")[n:] if e.get("tool") == "lint"]
    suite.check("e16.owned-types", not lint, snap, note=f"{len(lint)} lint runs on README.md", needs="sensor-check")

    # The budget: `sensor-timeout: 3` stops a sensor sleeping 25 s.
    brief(sb, {"test": "cargo test"}, options=["sensor-timeout: 3"])
    with open(slow, "w") as f:
        f.write("25")
    sb.fake.reset([{"text": "Editing.", "tools": [edit("crates/a/src/lib.rs", "pub fn f() {}",
                                                      "pub fn f() {}\npub fn k() {}")]}, {"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "budget"), settle=1.5)
    t0 = time.time()
    try:
        _, ok = turn(d, "add k", secs=20)
        took = time.time() - t0
        snap = d.snap("budget")
    finally:
        leave(d)
        os.remove(slow)
    left = shim_procs(sb)
    reap_shims(sb)
    tests = [e for e in of(all_events(sb.home), "sensor_ran") if e.get("tool") == "test"]
    summary = tests[-1].get("summary", "") if tests else "no test sensor event"
    suite.check("e16.budget.enforced", ok and took < 15 and not left and bool(tests), snap,
                note=f"turn took {took:.1f} s with a 25 s sensor and a 3 s budget; {summary[:80]}")
    budget_default(suite, sb, slow)
    suite.evidence("probe/fmt.txt", fmt)


def budget_default(suite, sb, slow):
    """With no `sensor-timeout`, a sensor sleeping 90 s is stopped by 60 s."""
    if not suite.slow:
        suite.skip("e16.budget.default", "the default 60 s budget takes over a minute to observe: runs with --slow")
        return
    brief(sb, {"test": "cargo test"})
    with open(slow, "w") as f:
        f.write("90")
    sb.fake.reset([{"text": "Editing.", "tools": [edit("crates/a/src/lib.rs", "pub fn f() {}",
                                                      "pub fn f() {}\npub fn m() {}")]}, {"text": "Done."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "budget"), settle=1.5)
    t0 = time.time()
    try:
        _, ok = turn(d, "add m", secs=100)
        took = time.time() - t0
        snap = d.snap("budget-default")
    finally:
        leave(d)
        os.remove(slow)
        reap_shims(sb)
    suite.check("e16.budget.default", ok and took < 70, snap, note=f"turn took {took:.0f} s with a 90 s sensor")
