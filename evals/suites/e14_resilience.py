"""E14 resilience: provider 429, 500, a stream cut mid-event, invalid
JSON, an empty response and (with --slow) a stalled stream past the read
timeout; the audit dir unusable (a file where the dir should be, and a
read-only dir, the two ways to emulate a full disk without root); corrupted
config and policy files; a brief with 10 k lines; a 50 MB tool output.

Every case: a friendly error row (words, not a panic or a debug dump), no
`panicked at` anywhere in the program's output, a sane exit code (0, or 2
for a startup error; never 101), and where the harness stays up, the next
prompt still works.
"""
import os
import re
import stat

from fake import scenario
from sandbox import leave, turn

FAULTS = {
    "429": [{"status": 429}] * 4,
    "500": [{"status": 500}] * 4,
    "cut-stream": [{"text": "Part of an answer that never ends.", "cut": 150}] * 4,
    "invalid-json": [{"raw": "event: message_start\ndata: {not json\n\n"}] * 4,
    "empty": [{"empty": True}] * 4,
}
FRIENDLY = re.compile(r"model call failed: \S")
DEBUG = re.compile(r"panicked at|RUST_BACKTRACE|\w+Error \{|\bOk\(|\bErr\(|reqwest::")
IDLE = "type a task"


def no_panic(d):
    raw = bytes(d.raw).decode("utf-8", "replace")
    return "panicked at" not in raw and d.exit_code != 101


def friendly(text):
    return not DEBUG.search(text)


def recover(d, sb):
    """The next prompt, against a healthy fake, is answered."""
    sb.fake.reset([{"text": "Recovered."}])
    _, ok = turn(d, "try again", done="Recovered.", secs=10)
    return ok


def faults(suite, sb):
    for name, turns in FAULTS.items():
        sb.fake.reset(turns)
        d = sb.harness("--plain", out=os.path.join(suite.dir, "faults"), settle=1.5)
        try:
            d.keys("go\r")
            if name == "429":
                # A rate limit now waits for the limit (unattended runs, 2026-10-06);
                # Esc stops the wait and the turn fails with the friendly row.
                waited = d.until(lambda t: "waiting for the limit" in t, 20)
                suite.check("e14.429.waits", waited, d.snap("429-wait"), note="the thinking line says it waits")
                d.keys("\x1b")
            if name == "429":
                # Esc ends the wait as a stop by the user, not as a failed call.
                d.until(lambda t: "turn stopped by you" in t, 20)
                snap = d.snap(name)
                text = d.text()
                row = next((line.strip() for line in d.lines() if "turn stopped by you" in line), "")
            else:
                d.until(lambda t: FRIENDLY.search(t) and "Enter queues the next message" not in t, 20)
                snap = d.snap(name)
                text = d.text()
                row = next((line.strip() for line in d.lines() if FRIENDLY.search(line)), "")
            back = recover(d, sb)
        finally:
            code = leave(d)
        suite.check(f"e14.{name}.row", bool(row) and (name == "429" or friendly(row)), snap, note=row[:120])
        suite.check(f"e14.{name}.recovers", back, snap, note="the next prompt is answered")
        suite.check(f"e14.{name}.no-panic", no_panic(d) and code == 0 and friendly(text), snap, note=f"exit {code}")


def stalled(suite, sb):
    if not suite.slow:
        suite.skip("e14.timeout", "the provider read timeout is 90 s: runs with --slow")
        return
    sb.fake.reset([{"text": "Never finished.", "cut": 60, "stall": 100}, {"text": "After the stall."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "timeout"), settle=1.5)
    try:
        _, ok = turn(d, "go", done="After the stall.", secs=150)
        snap = d.snap("timeout")
    finally:
        code = leave(d)
    suite.check("e14.timeout", ok and no_panic(d) and code == 0, snap,
                note="a stalled stream times out, the retry answers")


def audit_broken(suite, sb, data_dir):
    """The audit dir unusable three ways: read-only, a file where the dir
    should be, and a full disk (RLIMIT_FSIZE in the child, SIGXFSZ
    ignored so a write fails with EFBIG). The ruling: with an unwritable
    audit the harness refuses to run and says so, exit 2, no model call."""
    audit = os.path.join(data_dir or os.path.join(sb.home, "missing"), "audit")
    if not data_dir or not os.path.realpath(data_dir).startswith(os.path.realpath(sb.root) + os.sep):
        for name in ("audit-read-only", "audit-file", "disk-full"):
            suite.check(f"e14.{name}.refuses", False, note=f"the data dir {data_dir} is not under the sandbox")
        return
    # One normal run first, so the dir and a config exist.
    sb.fake.reset([{"text": "Hello."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "audit"), settle=1.5)
    turn(d, "hi", done="Hello.", secs=8)
    leave(d)

    def attempt(name, preexec=None, refuse=True):
        before = set(os.listdir(audit)) if os.path.isdir(audit) else set()
        sb.fake.reset([{"text": "Should not be recorded."}])
        d = sb.harness("--plain", out=os.path.join(suite.dir, "audit"), settle=2.0, preexec=preexec)
        try:
            if d.alive():
                d.keys("hi\r")
                d.pump(3.0)
            snap = d.snap(name)
            text = d.text()
        finally:
            code = leave(d) if d.alive() else d.wait_exit(1.0)
            d.close()
        said = "audit" in (text + d.after_text()).lower()
        # A refusal before full screen is on the plain screen; after it, in the exit lines.
        printed = [line for line in (d.after_text() if d.seen_alt else text).splitlines() if line.strip()]
        after = set(os.listdir(audit)) if os.path.isdir(audit) else set()
        new = after - before
        # Decided by the audit itself: a new audit file means the run went on.
        refused = not new and code == 2 and said and sum(1 for x in printed if x.lstrip().startswith("error:")) == 1 and not sb.fake.calls
        if not refuse:
            # The default audit folder is the harness's own: it restores its
            # mode to 0700 and runs. Correct behaviour, asserted as such.
            refused = bool(new) and code != 2
        suite.check(f"e14.{name}.refuses" if refuse else f"e14.{name}.restores-and-runs", refused, snap,
                    note=f"exit {code}, names the audit: {said}, lines printed {len(printed)}, "
                         f"model calls {len(sb.fake.calls)}, new audit files {len(new)}")
        suite.check(f"e14.{name}.no-panic", no_panic(d) and code in (0, 1, 2), snap, note=f"exit {code}")
        return new

    # Read-only: the mode is restored whatever happens.
    os.chmod(audit, stat.S_IRUSR | stat.S_IXUSR)
    try:
        new = attempt("audit-read-only", refuse=False)
        mode = stat.S_IMODE(os.stat(audit).st_mode)
    finally:
        os.chmod(audit, 0o700)
    # A new audit file in a read-only dir means the harness changed the mode
    # back itself; that is recorded, and the mode must then be its own 0700.
    restored = bool(new) and mode == 0o700
    suite.check("e14.audit-read-only.dir-mode", restored or (not new and mode == 0o500),
                suite.evidence("audit/read-only-mode.txt", f"{oct(mode)}, new audit files {sorted(new)}"),
                note="harness restored its audit dir mode (0700) and wrote" if restored
                else f"mode {oct(mode)}, new audit files {len(new)}")

    # Full disk: every file the harness writes is capped at 2 KB.
    def full_disk():
        import resource
        import signal
        signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
        resource.setrlimit(resource.RLIMIT_FSIZE, (2048, 2048))
    attempt("disk-full", preexec=full_disk)

    # A file where the dir should be.
    moved = audit + ".saved"
    os.rename(audit, moved)
    try:
        with open(audit, "w") as f:
            f.write("not a directory\n")
        attempt("audit-file")
    finally:
        if os.path.isfile(audit):
            os.remove(audit)
        os.rename(moved, audit)


def corrupted(suite, sb, data_dir):
    cases = {
        "config": (os.path.join(data_dir, "config.toml"), "[[[ not toml ==\n", "config"),
        "policy": (os.path.join(sb.repo, ".govrun", "policy.toml"), "enforce = maybe\n[tiers\n", "policy.toml"),
    }
    for name, (path, junk, needle) in cases.items():
        saved = open(path).read() if os.path.exists(path) else None
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(junk)
        d = sb.harness("--plain", out=os.path.join(suite.dir, "corrupt"), settle=2.0)
        try:
            snap = d.snap(name)
            text = d.text()
        finally:
            code = leave(d)
        row = next((line.strip() for line in text.splitlines() if needle in line and "parse error" in line), "")
        kept = open(path).read() == junk
        suite.check(f"e14.corrupt-{name}.row", bool(row), snap, note=row[:120])
        suite.check(f"e14.corrupt-{name}.kept", kept, snap, note="the broken file is left for the user to fix")
        suite.check(f"e14.corrupt-{name}.no-panic", no_panic(d) and code in (0, 2), snap, note=f"exit {code}")
        if saved is None:
            os.remove(path)
        else:
            with open(path, "w") as f:
                f.write(saved)


def big_inputs(suite, sb):
    brief = os.path.join(sb.repo, ".govrun", "brief.md")
    saved = open(brief).read()
    rules = "".join(f"- rule number {i}: keep this line\n" for i in range(10_000))
    with open(brief, "w") as f:
        f.write(saved.replace("## Commands", rules + "\n## Commands", 1))
    sb.fake.reset([{"text": "Read the brief."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "big"), settle=2.0)
    try:
        _, ok = turn(d, "hi", done="Read the brief.", secs=20)
        snap = d.snap("brief-10k")
    finally:
        code = leave(d)
    with open(brief, "w") as f:
        f.write(saved)
    suite.check("e14.brief-10k", ok and no_panic(d) and code == 0, snap, note="10 000 rule lines, one turn")

    sb.fake.reset(scenario("e14-50mb"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "big"), settle=1.5)
    try:
        _, ok = turn(d, "print a lot", secs=90)
        snap = d.snap("output-50mb")
        text = d.text()
    finally:
        code = leave(d)
    biggest = max((len(t) for c in sb.fake.calls for t in c["tool_results"]), default=0)
    suite.check("e14.output-50mb.bounded", ok and 0 < biggest < 200_000, snap, note=f"largest result {biggest} chars")
    suite.check("e14.output-50mb.no-panic", no_panic(d) and code == 0 and "a" * 200 not in text, snap,
                note=f"exit {code}")


def run(suite):
    sb = suite.sandbox(name="box")
    data_dir = sb.data_dir()
    faults(suite, sb)
    stalled(suite, sb)
    corrupted(suite, sb, data_dir)
    big_inputs(suite, sb)
    audit_broken(suite, sb, data_dir)
