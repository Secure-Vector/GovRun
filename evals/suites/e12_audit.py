"""E12 audit truth: the counts on the status row and in `govrun agents`
equal the audit; the audit only grows while a session runs (size and mtime
never go back, earlier bytes never change); audit files and session logs
are 0600; a torn last line is tolerated by `agents`, `summary`, `flags`
and a resumed session, with no duplicate task; no secret from tool output
lands in any file under the temp HOME or repo; `summary`, `flags` and
`report` (when the binary has it) match the audit.
"""
import os
import re
import stat

from audit import audit_files, of, read_jsonl, session_logs
from fake import scenario
from sandbox import leave as _leave, turn
from screens import status_row

SECRET = "DO-NOT-LEAK"


def leave(d):
    """Leave, then forget the pty fd: Sandbox.close() closes every driver's
    fd again, and a closed number may by then belong to another socket."""
    try:
        return _leave(d)
    finally:
        d.fd = -1


def counts(evs):
    vs = of(evs, "verdict")
    return {"checked": len(of(evs, "tool_call_started")),
            "blocked": sum(1 for v in vs if v.get("verdict") == "deny"),
            "allow": sum(1 for v in vs if v.get("verdict") == "allow"),
            "spend": sum(e.get("cost_usd") or 0 for e in of(evs, "model_call")),
            "flags": of(evs, "flag"),
            "model": (of(evs, "task_started") or [{}])[0].get("model")}


def pair(text):
    m = re.search(r"(\d+) (?:checked|recorded)(?: · (\d+) blocked)?", text)
    return (int(m.group(1)), int(m.group(2) or 0)) if m else None


def near_money(text, want, prefix=r"\$"):
    m = re.search(prefix + r"(\d+(?:\.\d+)?)", text)
    if not m:
        return False, None
    dec = len(m.group(1).split(".")[1]) if "." in m.group(1) else 0
    return abs(float(m.group(1)) - want) <= 0.5 * 10 ** -dec + 1e-9, m.group(0)


class Growth:
    """Samples one audit file: sizes, mtimes, and whether its earlier
    bytes ever changed."""

    def __init__(self, home, before):
        self.home, self.before = home, before
        self.path, self.seen, self.rewritten = None, [], False
        self.prefix = b""

    def __call__(self, _d=None):
        if self.path is None:
            new = [p for p in audit_files(self.home) if p not in self.before]
            if not new:
                return
            self.path = new[-1]
        try:
            st = os.stat(self.path)
            with open(self.path, "rb") as f:
                data = f.read()
        except OSError:
            return
        if not data.startswith(self.prefix):
            self.rewritten = True
        self.prefix = data
        self.seen.append((st.st_size, st.st_mtime_ns))

    def grows(self):
        sizes = [s for s, _ in self.seen]
        times = [t for _, t in self.seen]
        return sizes == sorted(sizes) and times == sorted(times) and not self.rewritten


def run(suite):
    sb = suite.sandbox(name="box")
    r = sb.run("receipt", "--help")
    if r.returncode == 0 and "Usage: govrun receipt" in r.stdout:
        suite.features.add("cmd-receipt")

    sb.fake.reset(scenario("e12-run"))
    before = set(audit_files(sb.home))
    grow = Growth(sb.home, before)
    d = sb.harness("--plain", "--enforce", "--manual", out=os.path.join(suite.dir, "run"))
    try:
        # `y` to the `.env` read (its secret must be masked), `n` to sudo.
        turn(d, "look around", answer=("y", "n"), sample=grow, secs=15)
        grow()
        row = status_row(d.lines())
        snap = d.snap("run")
    finally:
        code = leave(d)
    grow()
    files = [p for p in audit_files(sb.home) if p not in before]
    if not files:
        suite.check("e12.run", False, snap, note="the deterministic session wrote no audit file")
        return
    path = files[-1]
    tid = os.path.basename(path)[:8]
    evs = [e.get("kind", e) for e in read_jsonl(path)]
    want = counts(evs)
    ev = suite.evidence("run/events.json", evs)
    suite.check("e12.run.exit", code == 0, snap, note=f"exit {code}")
    suite.check("e12.counts.status-row", pair(row) == (want["checked"], want["blocked"]), snap,
                note=f"row {pair(row)}, audit {(want['checked'], want['blocked'])}")

    # Append-only across the session.
    sizes = sorted({s for s, _ in grow.seen})
    if len(sizes) < 3:
        suite.check("e12.audit.append-only", False, note=f"only {len(sizes)} audit sizes sampled during the session")
    else:
        suite.check("e12.audit.append-only", grow.grows(), suite.evidence("run/growth.json", grow.seen),
                    note=f"{len(grow.seen)} samples, {len(sizes)} sizes, rewritten {grow.rewritten}")

    # Modes.
    logs = session_logs(sb.repo)
    modes = {os.path.basename(p): oct(stat.S_IMODE(os.stat(p).st_mode)) for p in logs}
    suite.check("e12.session-log.mode", bool(logs) and all(m == "0o600" for m in modes.values()),
                suite.evidence("run/modes.json", modes), note=f"{modes}")
    amode = oct(stat.S_IMODE(os.stat(path).st_mode))
    suite.check("e12.audit.mode", amode == "0o600", ev, note=amode)

    # agents, summary, flags and report against the audit.
    agents = sb.run("agents").stdout
    line = next((ln for ln in agents.splitlines() if tid in ln), "")
    ok_money, shown = near_money(line, want["spend"])
    suite.check("e12.agents.matches", pair(line) == (want["checked"], want["blocked"]) and ok_money,
                suite.evidence("run/agents.txt", agents), note=f"{pair(line)} {shown}")
    summary = sb.run("summary", tid).stdout
    sev = {}
    for f in want["flags"]:
        sev[f.get("severity")] = sev.get(f.get("severity"), 0) + 1
    checks = {
        "counts": pair(summary) == (want["checked"], want["blocked"]),
        "verdicts": f"allow {want['allow']}" in summary and (want["blocked"] == 0 or f"block {want['blocked']}" in summary),
        "spend": near_money(summary, want["spend"], r"spend: \$")[0],
        "flags": re.search(rf"^flags: {len(want['flags'])}\b", summary, re.M) is not None
        and all(f"{n} {s}" in summary for s, n in sev.items()),
        "model": f"model: {want['model']}" in summary,
    }
    suite.check("e12.summary.matches", all(checks.values()), suite.evidence("run/summary.txt", summary),
                note=", ".join(k for k, v in checks.items() if not v) or "counts, verdicts, spend, flags, model")
    flags = sb.run("flags", tid).stdout
    rows = [ln for ln in flags.splitlines() if re.match(r"^\d+\s", ln)]
    rules = sorted(f.get("rule") for f in want["flags"])
    suite.check("e12.flags.matches", len(rows) == len(rules) and all(any(r in ln for ln in rows) for r in rules)
                and len(rules) > 0, suite.evidence("run/flags.txt", flags), note=f"{len(rows)} rows, audit {rules}")
    if "cmd-receipt" in suite.features:
        rep = sb.run("receipt", "last")
        # The receipt states the spend and the model calls, not the checked
        # and blocked counts (those are `summary`'s): both must equal the audit.
        calls = len(of(evs, "model_call"))
        m = re.search(r"spend \$\S+ \u00b7 (\d+) model calls?", rep.stdout)
        suite.check("e12.receipt.matches", rep.returncode == 0 and near_money(rep.stdout, want["spend"], r"spend \$")[0]
                    and bool(m) and int(m.group(1)) == calls,
                    suite.evidence("run/receipt.txt", rep.stdout + rep.stderr), needs="cmd-receipt")
    else:
        suite.check("e12.receipt.matches", False, needs="cmd-receipt")

    # No secret from tool output in any file (the .env itself aside).
    leaks = [p for p in sb.grep_files(SECRET) if os.path.basename(p) != ".env"]
    with open(snap) as f:
        shown = SECRET in f.read()
    suite.check("e12.secrets.files", not leaks and any(f.get("rule") == "secret_in_output" for f in want["flags"]),
                suite.evidence("run/secret-files.txt", "\n".join(leaks) or "none"), note=f"{len(leaks)} files")
    suite.check("e12.secrets.screen", not shown, snap)

    torn(suite, sb, path, tid, summary, logs)


def torn(suite, sb, path, tid, summary_before, logs):
    """A torn last line in the audit and the session log: the commands and
    a resumed session still work, and no task shows twice."""
    tear = '{"id":"torn-by-the-evals","kind":{"type":"tool_c'
    with open(path, "a") as f:
        f.write(tear)
    with open(path, "rb") as f:
        original = f.read()
    for p in logs:
        with open(p, "a") as f:
            f.write('{"t":"tool","turn":9,"inp')
    results = {}
    for args in (["agents"], ["summary", tid], ["flags", tid]):
        r = sb.run(*args)
        results[" ".join(args)] = (r.returncode, r.stdout[:2000], r.stderr[:500])
    ev = suite.evidence("torn/commands.json", results)
    suite.check("e12.torn.commands", all(c == 0 for c, _, _ in results.values()), ev,
                note=", ".join(f"{k}: {c}" for k, (c, _, _) in results.items()))
    same = pair(results[f"summary {tid}"][1]) == pair(summary_before)
    suite.check("e12.torn.summary-unchanged", same, ev)
    sid = os.path.basename(logs[0]).split(".")[0] if logs else None
    if not sid:
        suite.check("e12.torn.resume", False, note="no session log to resume")
        return
    d = sb.harness("--plain", "--resume", sid, out=os.path.join(suite.dir, "torn"))
    try:
        d.pump(1.0)
        snap = d.snap("resumed")
        alive, row = d.alive(), status_row(d.lines())
    finally:
        code = leave(d)
    suite.check("e12.torn.resume", alive and bool(row) and code == 0, snap, note=f"exit {code}")
    agents = sb.run("agents").stdout
    ids = re.findall(r"\b[0-9a-f]{8}-[0-9a-f-]{27}\b", agents)
    suite.check("e12.torn.no-duplicate", len(ids) == len(set(ids)) and tid in agents,
                suite.evidence("torn/agents.txt", agents), note=f"{len(ids)} rows, {len(set(ids))} distinct")
    # Nothing rewrote the file: every byte before, the torn tail included, is still there.
    with open(path, "rb") as f:
        data = f.read()
    suite.check("e12.torn.untouched", data.startswith(original), ev,
                note=f"{len(original)} bytes before, {len(data)} after")
