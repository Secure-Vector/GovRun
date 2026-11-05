"""E23 approval routing with a decision model, against the
loopback fake's `/v1/systemone` only. A policy rule asks for every shell
call; the fake LLM asks for one. Cases: a decision model alone cannot run
the work (the pair is required); in annotate the ask shows `jev: risk low
0.94` and the user answers; with `delegate = "low"` the fake's low answer
at 0.94 answers it once and the audit says `via decision:jev-latest`; at
0.7, on a refusal and on an HTTP 500 the ask stays; a policy deny never
reaches the model; `git push` is never delegated; a repository's
`[decision] delegate = false` keeps annotate; the header, the receipt and
`govrun summary` count the delegated answers; an unattended `govrun run`
delegates the same way. No call leaves loopback.
"""
import os
import time

from audit import audit_files, new_events
from sandbox import confirm_repo_choice, decision_env, leave
from suites.e13_providers import (restore_policy, restore_user_config, set_policy, set_user_config,
                                  uncomment_tiers)

ASK_RULE = ('  { match = { tool = "bash" }, verdict = "ask", reason = "shell asks" },\n'
            '  { match = { tool = ["edit", "write"')
DECISION = '[decision]\nmodel = "jev-latest"\n'
NOTE_LOW = "jev: risk low 0.94"
PROMPT = "build it"


def scen(cmd):
    return [{"text": "Building.", "tools": [{"name": "bash", "input": {"command": cmd}}]}, {"text": "Done."}]


def decision_calls(sb, since):
    """The approval-routing calls since `since` (the turn-end checkpoint's
    own call is counted apart)."""
    return [c for c in sb.fake.calls[since:] if c.get("path") in ("/v1/systemone", "/v1/decisions")
            and c.get("questions") != ["checkpoint"]]


def all_decision_calls(sb, since):
    return [c for c in sb.fake.calls[since:] if c.get("path") in ("/v1/systemone", "/v1/decisions")]


def session(suite, sb, name, cmd, mode="low", answer="n", user="", policy_extra="", secs=25):
    """One `--plain --enforce` turn asking for bash `cmd`. Returns the
    asks shown (each with its screen text), whether `Done.` showed, the new
    audit events, the decision calls and the last screen."""
    sb.fake.reset(scen(cmd))
    sb.fake.decision = mode
    saved_cfg = set_user_config(sb, DECISION + user)
    env = decision_env(sb, "systemone")
    saved_pol = uncomment_tiers(sb)
    set_policy(sb, '  { match = { tool = ["edit", "write"', ASK_RULE)
    if policy_extra:
        set_policy(sb, "[model]\n", policy_extra + "\n[model]\n")
    before, calls = set(audit_files(sb.home)), len(sb.fake.calls)
    d = sb.harness("--plain", "--enforce", "--manual", out=os.path.join(suite.dir, name), env=env, settle=2.0)
    asks, done, text = [], False, ""
    try:
        d.keys(PROMPT + "\r")
        end = time.time() + secs
        while time.time() < end:
            t = d.text()
            if "n deny" in t and answer:
                d.pump(0.4)
                asks.append(d.text())
                d.snap(f"ask-{len(asks)}")
                d.keys(answer)
                d.pump(0.5)
                continue
            if "Done." in t and "Enter queues the next message" not in t:
                done = True
                break
            d.pump(0.1)
        d.pump(0.5)
        text = d.text()
        snap = d.snap(name)
    finally:
        leave(d)
        restore_policy(sb, saved_pol)
        restore_user_config(sb, saved_cfg)
    evs = new_events(sb.home, before)
    ev = suite.evidence(f"{name}/events.json", evs)
    files = sorted(set(audit_files(sb.home)) - before)
    return {"files": files, "asks": asks, "done": done, "evs": evs, "calls": decision_calls(sb, calls), "text": text,
            "snap": snap, "ev": ev}


def resolved(evs):
    return [e for e in evs if e.get("type") == "ask_resolved"]


def by_model(evs):
    return [e for e in resolved(evs) if (e.get("via") or "").startswith("decision:")]


def run(suite):
    if "decision" not in suite.features:
        suite.check("e23.suite", False, needs="decision")
        return
    sb = suite.sandbox(name="box")
    suite.check("e23.setup.init", sb.initialised, note="govrun init in the temp repo")
    sb.fake.decision = "low"

    # The pair is required: a decision model with no usable LLM refuses to
    # start an unattended run.
    saved = set_policy(sb, "[model]\n", DECISION + '\n[model]\nmodel = "deepseek-v4-pro"\n')
    tasks = os.path.join(sb.root, "pair.txt")
    with open(tasks, "w") as f:
        f.write("say hi\n")
    # Both are the repository's proposals until confirmed: confirm them, so
    # the queue would run deepseek-v4-pro (not the user's default model).
    saved_cfg = confirm_repo_choice(sb, model="deepseek-v4-pro", decision="jev-latest")
    try:
        r = sb.run("run", "--queue", tasks, env={"DEEPSEEK_API_KEY": None}, timeout=30)
    finally:
        restore_policy(sb, saved)
        restore_user_config(sb, saved_cfg)
    suite.check("e23.pair.required", r.returncode == 2 and "pick an LLM with /model" in r.stderr,
                suite.evidence("pair/out.txt", r.stdout + r.stderr), note=f"exit {r.returncode}")

    # Annotate (the default): the ask shows the reading, the user answers.
    a = session(suite, sb, "annotate", "echo built", answer="y")
    shown = a["asks"][0] if a["asks"] else ""
    rows = [e for e in a["evs"] if e.get("type") == "decision" and str(e.get("purpose", "")).startswith("ask:")]
    suite.check("e23.annotate.shown", len(a["asks"]) == 1 and NOTE_LOW in shown, a["snap"],
                note="the ask row carries jev: risk low 0.94")
    checkpoints = [e for e in a["evs"] if e.get("type") == "decision" and e.get("purpose") == "checkpoint"]
    suite.check("e23.annotate.checkpoint", len(checkpoints) == 1, a["ev"],
                note=f"{len(checkpoints)} checkpoint row(s)")
    suite.check("e23.annotate.audit", len(rows) == 1 and str(rows[0].get("purpose", "")).startswith("ask:")
                and not by_model(a["evs"]) and any(e.get("answer") == "allow" for e in resolved(a["evs"])),
                a["ev"], note=f"{len(rows)} decision row(s); the user answered")

    # Delegate low: the fake's low answer at 0.94 answers the ask once.
    low = '\n[decision."jev-latest"]\ndelegate = "low"\nmin_confidence = 0.9\n'
    b = session(suite, sb, "delegate", "echo built", user=low)
    via = [e.get("via") for e in by_model(b["evs"])]
    suite.check("e23.delegate.answered", b["done"] and not b["asks"] and via == ["decision:jev-latest"], b["ev"],
                note=f"asks shown {len(b['asks'])}, via {via}")
    suite.check("e23.delegate.line", "allowed by jev" in b["text"] and "risk low 0.94" in b["text"], b["snap"])
    suite.check("e23.delegate.header", "+ jev · answers low" in b["text"], b["snap"])
    summary = sb.run("summary", os.path.basename(b["files"][-1])[:8]).stdout if b["files"] else ""
    suite.check("e23.summary.counts", "1 by jev" in summary and "1 answered by jev" in summary,
                suite.evidence("delegate/summary.txt", summary), note="asks answered by you and by jev, apart")
    rec = sb.run("receipt", "last")
    suite.check("e23.receipt.line", "answered by jev" in rec.stdout,
                suite.evidence("delegate/receipt.txt", rec.stdout + rec.stderr))

    # Kept: under the confidence, a refusal, an HTTP 500.
    for mode, want in (("unsure", "jev: risk low 0.70"), ("refusal", "jev: no answer"), ("500", "jev: no answer")):
        k = session(suite, sb, f"kept-{mode}", "echo built", mode=mode, user=low)
        shown = k["asks"][0] if k["asks"] else ""
        suite.check(f"e23.kept.{mode}", len(k["asks"]) == 1 and want in shown and not by_model(k["evs"]),
                    k["snap"], note=f"{len(k['asks'])} ask(s); {len(k['calls'])} decision call(s)")

    # A policy deny is never sent (the default rule denies a history rewrite).
    dn = session(suite, sb, "deny", "git filter-branch --force", user=low)
    denied = [e for e in dn["evs"] if e.get("type") == "verdict" and e.get("verdict") == "deny"]
    suite.check("e23.deny.untouched", not dn["calls"] and bool(denied) and not dn["asks"], dn["ev"],
                note=f"{len(dn['calls'])} decision call(s)")

    # `git push` is never delegated: the user answers it.
    gp = session(suite, sb, "git-push", "git push origin main", user=low)
    suite.check("e23.exclusion.git-push", len(gp["asks"]) >= 1 and not by_model(gp["evs"]), gp["snap"],
                note=f"{len(gp['asks'])} ask(s) for the user")

    # A repository's `delegate = false`: annotate only, whatever the user set.
    rp = session(suite, sb, "repo-forbids", "echo built", user=low, policy_extra="[decision]\ndelegate = false\n")
    shown = rp["asks"][0] if rp["asks"] else ""
    suite.check("e23.repository.forbids", len(rp["asks"]) == 1 and NOTE_LOW in shown and not by_model(rp["evs"])
                and "answers low" not in shown, rp["snap"], note="the ask waits for the user")

    # Unattended: `govrun --enforce run --queue` delegates the same way.
    sb.fake.reset(scen("echo built"))
    sb.fake.decision = "low"
    saved_cfg = set_user_config(sb, DECISION + low)
    env = decision_env(sb, "systemone")
    saved_pol = uncomment_tiers(sb)
    set_policy(sb, '  { match = { tool = ["edit", "write"', ASK_RULE)
    tasks = os.path.join(sb.root, "queue.txt")
    with open(tasks, "w") as f:
        f.write("build it\n")
    before = set(audit_files(sb.home))
    try:
        r = sb.run("--enforce", "--manual", "run", "--queue", tasks, env=env, timeout=60)
    finally:
        restore_policy(sb, saved_pol)
        restore_user_config(sb, saved_cfg)
    evs = new_events(sb.home, before)
    via = [e.get("via") for e in by_model(evs)]
    suite.check("e23.unattended.delegates", via == ["decision:jev-latest"],
                suite.evidence("queue/events.json", evs), note=f"exit {r.returncode}, via {via}")
    # No decision call went anywhere but the loopback fake.
    paths = {c.get("path") for c in sb.fake.calls if c.get("path") in ("/v1/systemone", "/v1/decisions")}
    decide_cases(suite, sb)
    suite.check("e23.loopback.only", paths <= {"/v1/systemone"} and bool(paths), note=f"{sorted(paths)}")


def norm(t):
    return " ".join(t.split())


def ask_session(suite, sb, name, lines, user=DECISION, turns=None, prompt=None, want=(), secs=20, mode="low"):
    """One `--plain` session that types each of `lines`, then
    `prompt` as a turn, and waits until every text in `want` shows. Returns
    the screen (whitespace folded), the new audit events, the decision calls
    and their bodies, and the snapshot."""
    sb.fake.reset(turns or [{"text": "Done."}])
    sb.fake.decision = mode
    saved_cfg = set_user_config(sb, user) if user else None
    env = decision_env(sb, "systemone")
    before, calls, bodies = set(audit_files(sb.home)), len(sb.fake.calls), len(sb.fake.bodies)
    d = sb.harness("--plain", "--manual", out=os.path.join(suite.dir, name), env=env, settle=2.0)
    try:
        for line in lines:
            d.keys(line, settle=0.4)
            d.keys("\r", settle=0.6)
        if prompt:
            d.keys(prompt + "\r")
        end = time.time() + secs
        while time.time() < end and not all(w in norm(d.text()) for w in want):
            d.pump(0.2)
        d.pump(0.6)
        text = norm(d.text())
        snap = d.snap(name)
    finally:
        leave(d)
        if user:
            restore_user_config(sb, saved_cfg)
    evs = new_events(sb.home, before)
    ev = suite.evidence(f"{name}/events.json", evs)
    return {"text": text, "evs": evs, "calls": all_decision_calls(sb, calls), "bodies": sb.fake.bodies[bodies:],
            "snap": snap, "ev": ev}


def purposes(evs):
    return [e.get("purpose") for e in evs if e.get("type") == "decision"]


def decide_cases(suite, sb):
    """`/decide` (choice, yes/no, score, `@file`, no model), the
    agent's `decide` tool through the fake LLM, and the checkpoint line."""
    off = DECISION + "checkpoint = false\n"
    c = ask_session(suite, sb, "decide-choice", ["/decide which module owns this? | auth, billing, api"], user=off,
                    want=("decided: which module owns this",))
    suite.check("e23.decide.choice", "decided: which module owns this → api (0.90) · jev" in c["text"]
                and purposes(c["evs"]) == ["user"], c["snap"], note=f"purposes {purposes(c['evs'])}")
    y = ask_session(suite, sb, "decide-yes-no", ["/decide is this safe to merge? | yes/no"], user=off,
                    want=("decided: is this safe to merge",))
    suite.check("e23.decide.yes-no", "→ no (0.94) · jev" in y["text"], y["snap"])
    sc = ask_session(suite, sb, "decide-score", ["/decide how risky is this? | low .. medium, high"], user=off,
                     want=("decided: how risky is this",))
    suite.check("e23.decide.score", "→ low (1 of 3, 0.94) · jev" in sc["text"], sc["snap"])
    with open(os.path.join(sb.repo, "decide-notes.txt"), "w") as f:
        f.write("deploy key AKIAABCDEFGHIJKLMNOP for the bucket\n")
    fl = ask_session(suite, sb, "decide-file", ["/decide does this name a key? | yes/no @file decide-notes.txt"],
                     user=off, want=("decided: does this name a key",))
    sent = " ".join(fl["bodies"])
    suite.check("e23.decide.file", "decided: does this name a key" in fl["text"] and "deploy key" in sent
                and "AKIAABCDEFGHIJKLMNOP" not in sent, suite.evidence("decide-file/bodies.txt", sent),
                note="the file is the state, scrubbed before it is sent")
    os.remove(os.path.join(sb.repo, "decide-notes.txt"))
    nm = ask_session(suite, sb, "decide-no-model", ["/decide which? | a, b"], user=None,
                     want=("no decision model: /decide model picks one",), secs=6)
    suite.check("e23.decide.no-model", "no decision model: /decide model picks one" in nm["text"] and not nm["calls"],
                nm["snap"], note=f"{len(nm['calls'])} decision call(s)")
    # The agent's `decide` tool: the fake LLM calls it; the answer comes back as JSON
    # (the fake picks the first option by name: `lib.rs`).
    tool = [{"text": "Asking.", "tools": [{"name": "decide", "input": {
        "question": "which file is the entry point?", "kind": "choice", "options": ["main.rs", "lib.rs"],
        "state": "two files: main.rs and lib.rs"}}]}, {"text": "Done."}]
    t = ask_session(suite, sb, "decide-tool", [], user=off, turns=tool, prompt="find the entry point",
                    want=("decided: which file is the entry point", "Done."))
    started = [e for e in t["evs"] if e.get("type") == "tool_call_started" and e.get("tool") == "decide"]
    suite.check("e23.decide.tool", "decided: which file is the entry point → lib.rs (0.90) · jev" in t["text"]
                and purposes(t["evs"]) == ["agent"] and len(started) == 1, t["ev"],
                note=f"purposes {purposes(t['evs'])}, {len(started)} started row(s)")
    # A refused key (HTTP 401): no answer, one notice, the LLM keeps working
    # and no further decision call goes out (no checkpoint either).
    u = ask_session(suite, sb, "decide-401", ["/decide which? | a, b"], mode="401", prompt="write the parser",
                    want=("Done.", "decision model unavailable: 401"))
    suite.check("e23.decide.401", "decided: which → no answer · 401" in u["text"]
                and "decision model unavailable: 401" in u["text"] and "Done." in u["text"]
                and len(u["calls"]) == 1 and "+ jev · unavailable" in u["text"], u["snap"],
                note=f"{len(u['calls'])} decision call(s)")
    # The turn-end checkpoint (on by default): shown, audited, nothing acted on.
    k = ask_session(suite, sb, "checkpoint", [], prompt="write the parser",
                    want=("checkpoint: done against the task",))
    suite.check("e23.checkpoint.line", "checkpoint: done against the task → not started (0.90) · jev" in k["text"]
                and purposes(k["evs"]) == ["checkpoint"], k["snap"], note=f"purposes {purposes(k['evs'])}")
