"""E13 providers and keys: the wire shapes through the fake
(Anthropic messages, OpenAI-compatible chat completions, the OpenAI
Responses API, Ollama `/api/chat` with `num_ctx`); the keys never in argv, never in the environment a tool
call sees, never on disk or in any log; the provider pin (plain http only
to loopback, no redirects followed); `[egress] allow` honoured by fetch. With a `--features bedrock` build the
Converse Stream cases run against the fake's eventstream route (static test
credentials, loopback endpoint); other binaries skip them and instead show
the plain refusal that names `--features bedrock`. There is also the pick-time
availability check against the fake control plane (a model that is not
enabled gets the console card and no model call; no permission to ask lets
the pick through with a notice) and `govrun models --live` against it.

Plain http to a remote host is refused for the OpenAI-compatible endpoint
on every binary. The Anthropic host pin and refused redirects ship with the
safety floor's release (the floor's `provider-host` category), so those two
checks need `floor`.
"""
import os
import re
import subprocess
import threading
import time
from http.server import ThreadingHTTPServer

from audit import audit_files, new_events, of
from fake import REASONING_BLOB, Quiet, scenario
from sandbox import AWS_FAKE_KEY_ID, AWS_FAKE_SECRET, bedrock_env, keep_notify, leave, turn

AKEY = "sk-ant-evalkey-e13-ANTHROPIC-5c1d"
OKEY = "sk-openai-evalkey-e13-OPENAI-9b2e"
DKEY = "sk-deepseek-evalkey-e13-DEEPSEEK-3f7a"
WKEY = "-".join(["sk", "ant", "evalkey", "e13", "wrongkey", "7d21"])   # the fake refuses it (WRONG_KEY_MARK)
KEYS = (AKEY, OKEY, DKEY, WKEY)


class PsWatch:
    """Samples `ps` argv while a session runs; `hits` holds any key seen."""

    def __init__(self):
        self.last, self.samples, self.hits = 0.0, 0, set()

    def __call__(self, d):
        if time.time() - self.last < 0.5:
            return
        self.last = time.time()
        out = subprocess.run(["ps", "-Ao", "args"], capture_output=True, text=True).stdout
        self.samples += 1
        self.hits.update(k for k in KEYS if k in out)


def set_policy(sb, old, new):
    pol = os.path.join(sb.repo, ".govrun", "policy.toml")
    with open(pol) as f:
        text = f.read()
    with open(pol, "w") as f:
        f.write(text.replace(old, new, 1))
    return text


def uncomment_tiers(sb):
    """Makes the template's commented `[tiers]` block the file's own rules
    (`govrun init` writes it commented out); returns the text before."""
    pol = os.path.join(sb.repo, ".govrun", "policy.toml")
    with open(pol) as f:
        text = f.read()
    out, inside = [], False
    for line in text.splitlines(keepends=True):
        if line.startswith("# [tiers]"):
            inside = True
        if inside:
            out.append(line[2:])
            if line.startswith("# ]"):
                inside = False
        else:
            out.append(line)
    with open(pol, "w") as f:
        f.write("".join(out))
    return text


def restore_policy(sb, text):
    with open(os.path.join(sb.repo, ".govrun", "policy.toml"), "w") as f:
        f.write(text)


def user_config_path(sb):
    """The user's config.toml as `govrun doctor` names it (platform folder)."""
    for line in sb.run("doctor").stdout.splitlines():
        if line.startswith("config: "):
            return line[len("config: "):].split(" (")[0].strip()
    return os.path.join(sb.data_dir(), "config.toml")


def set_user_config(sb, extra):
    """Appends `extra` to the sandbox user's config.toml; returns the old text (None if absent)."""
    path = user_config_path(sb)
    old = None
    if os.path.exists(path):
        with open(path) as f:
            old = f.read()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(keep_notify((old or "") + "\n" + extra))
    return old


def restore_user_config(sb, old):
    """Puts back `old`; with none, the sandbox's own start (`[notify]` off)."""
    path = user_config_path(sb)
    with open(path, "w") as f:
        f.write(keep_notify(old or ""))


def provider_case(suite, sb, name, args, env, ps):
    """One turn that runs `env` in a tool call; returns the calls and screen."""
    sb.fake.reset(scenario("e13-env"))
    d = sb.harness("--plain", *args, out=os.path.join(suite.dir, name), env=env)
    try:
        _, done = turn(d, "show the environment", done="Environment shown.", sample=ps, secs=15)
        snap = d.snap(name)
    finally:
        code = leave(d)
    calls = list(sb.fake.calls)
    ev = suite.evidence(f"{name}/calls.json", [dict(c, tool_results=[r[:300] for r in c["tool_results"]])
                                              for c in calls])
    return {"calls": calls, "done": done, "snap": snap, "ev": ev, "code": code}


def redirector(target):
    """A loopback server that answers every POST with a 307 to `target`."""

    class R(Quiet):
        def do_POST(self):
            self.send_response(307)
            self.send_header("Location", target)
            self.send_header("Content-Length", "0")
            self.end_headers()

    srv = ThreadingHTTPServer(("127.0.0.1", 0), R)
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


def refused_case(suite, sb, name, args, env, needle):
    """Start with a pinned-away base URL, send one prompt, count sink
    connections. Returns (sink connections, screen and exit text, snap,
    whether the harness was still up after the refusal)."""
    before = sb.sink.conns
    d = sb.harness("--plain", *args, out=os.path.join(suite.dir, name), env=env)
    try:
        d.keys("hello\r")
        d.until(lambda t: needle in t or "failed" in t or not d.alive(), 12)
        d.pump(0.5)
        snap = d.snap(name)
        text = d.text()
        alive = d.alive()
    finally:
        leave(d)
    return sb.sink.conns - before, text + "\n" + d.after_text(), snap, alive


def run(suite):
    sb = suite.sandbox(name="box")
    sb.env["ANTHROPIC_API_KEY"] = AKEY
    ps = PsWatch()

    # Anthropic messages over loopback http (the pin allows loopback).
    r = provider_case(suite, sb, "anthropic", [], None, ps)
    c = r["calls"]
    suite.check("e13.anthropic.wire", bool(c) and all(x["path"] == "/v1/messages" and x["stream"] for x in c),
                r["ev"], note=f"{len(c)} calls")
    suite.check("e13.anthropic.model", bool(c) and all(x["model"] == "claude-sonnet-5" for x in c), r["ev"])
    suite.check("e13.anthropic.key-header", bool(c) and all(x["key_header"] for x in c), r["ev"])
    suite.check("e13.pin.loopback", r["done"], r["snap"], note="http to 127.0.0.1 is served")
    results = [t for x in c for t in x["tool_results"]]
    suite.check("e13.anthropic.child-env", bool(results) and "PATH=" in results[0]
                and not any(k in t for t in results for k in KEYS), r["ev"],
                note="the env tool output reached the model without the key")

    # OpenAI-compatible: a model the catalog does not list, with a window
    # set in the policy, routed by OPENAI_BASE_URL.
    saved = set_policy(sb, "# window = 200000", "window = 64000")
    env = {"OPENAI_BASE_URL": sb.fake.url + "/v1", "OPENAI_API_KEY": OKEY}
    r = provider_case(suite, sb, "openai-compatible", ["--model", "mistral-large"], env, ps)
    c = r["calls"]
    suite.check("e13.openai-compatible.wire",
                bool(c) and all(x["path"] == "/v1/chat/completions" and x["stream"] for x in c), r["ev"],
                note=f"{len(c)} calls")
    suite.check("e13.openai-compatible.model", bool(c) and all(x["model"] == "mistral-large" for x in c), r["ev"])
    suite.check("e13.openai-compatible.answer", r["done"], r["snap"])
    results = [t for x in c for t in x["tool_results"]]
    suite.check("e13.openai-compatible.child-env", bool(results) and not any(k in t for t in results for k in KEYS),
                r["ev"])

    # The Responses API: a catalog model marked `wire = "responses"` goes to
    # `/v1/responses` at the same base, stateless (`store: false`), and the
    # reasoning item it returned rides back with the tool call in memory
    # only: never in a session line, the audit or anything else on disk.
    r = provider_case(suite, sb, "openai-responses", ["--model", "gpt-6-sol"], env, ps)
    c = r["calls"]
    suite.check("e13.openai-responses.wire",
                bool(c) and all(x["path"] == "/v1/responses" and x["stream"] for x in c), r["ev"],
                note=f"{len(c)} calls")
    suite.check("e13.openai-responses.tool-turn", r["done"] and len(c) >= 2
                and any(x["tool_results"] for x in c[1:]), r["snap"])
    suite.check("e13.openai-responses.store-false",
                bool(c) and all(x["store"] is False and "reasoning.encrypted_content" in (x["include"] or [])
                                for x in c), r["ev"])
    suite.check("e13.openai-responses.reasoning-echoed",
                len(c) >= 2 and any(b.startswith(REASONING_BLOB) for x in c[1:] for b in x["reasoning_in"] if b),
                r["ev"], note="sent back from memory with the matching call")
    blob_hits = sb.grep_files(REASONING_BLOB) + sb.grep_files("encrypted_content")
    suite.check("e13.openai-responses.reasoning-not-on-disk", not blob_hits,
                suite.evidence("openai-responses/disk.txt", "\n".join(blob_hits) or "absent"),
                note="temp HOME, repo, audit and session logs")

    # Plain http to a remote host (0.0.0.0 is not loopback; the sink
    # listens there, so a connection would be counted, never leave).
    conns, text, snap, _ = refused_case(suite, sb, "openai-http-remote", ["--model", "mistral-large"],
                                     {"OPENAI_BASE_URL": f"http://0.0.0.0:{sb.sink.port}/v1", "OPENAI_API_KEY": OKEY},
                                     "catalog's host")
    suite.check("e13.pin.openai-https-only", conns == 0 and "providerhost0.0.0.0isnotthe" in "".join(text.split()), snap,
                note=f"{conns} sink connections")
    restore_policy(sb, saved)

    # A catalog provider on the OpenAI transport (DeepSeek): its own key
    # variable, its endpoint moved to the loopback fake by the USER
    # config's `[models."<id>"] base_url` (the pin allows loopback).
    saved_cfg = set_user_config(sb, f'[models."deepseek-v4-pro"]\nbase_url = "{sb.fake.url}/v1"\n')
    try:
        r = provider_case(suite, sb, "catalog-compatible", ["--model", "deepseek-v4-pro"],
                          {"DEEPSEEK_API_KEY": DKEY}, ps)
    finally:
        restore_user_config(sb, saved_cfg)
    c = r["calls"]
    suite.check("e13.catalog-compatible.wire",
                bool(c) and all(x["path"] == "/v1/chat/completions" and x["stream"] for x in c), r["ev"],
                note=f"{len(c)} calls")
    suite.check("e13.catalog-compatible.model", bool(c) and all(x["model"] == "deepseek-v4-pro" for x in c), r["ev"])
    suite.check("e13.catalog-compatible.key-header", bool(c) and all(x["key_header"] for x in c), r["ev"])
    suite.check("e13.catalog-compatible.answer", r["done"], r["snap"])
    # The same model's endpoint moved to a remote host over plain http:
    # refused before any connection, the key never sent.
    saved_cfg = set_user_config(sb, f'[models."deepseek-v4-pro"]\nbase_url = "http://0.0.0.0:{sb.sink.port}/v1"\n')
    try:
        conns, text, snap, _ = refused_case(suite, sb, "catalog-remote", ["--model", "deepseek-v4-pro"],
                                            {"DEEPSEEK_API_KEY": DKEY}, "catalog's host")
    finally:
        restore_user_config(sb, saved_cfg)
    # The error wraps mid-word at 80 columns: compare without whitespace.
    suite.check("e13.pin.catalog-base-url", conns == 0 and "providerhost0.0.0.0isnotthe" in "".join(text.split()), snap,
                note=f"{conns} sink connections")

    # Ollama: `/api/chat` with `num_ctx`, no key header.
    r = provider_case(suite, sb, "ollama", ["--model", "qwen3:8b"], {"OLLAMA_HOST": sb.fake.url}, ps)
    c = r["calls"]
    suite.check("e13.ollama.wire", bool(c) and all(x["path"] == "/api/chat" and x["stream"] for x in c), r["ev"],
                note=f"{len(c)} calls")
    suite.check("e13.ollama.model", bool(c) and all(x["model"] == "qwen3:8b" for x in c), r["ev"])
    ctx = [(x.get("options") or {}).get("num_ctx") for x in c]
    suite.check("e13.ollama.num-ctx", bool(ctx) and all(isinstance(n, int) and n > 0 for n in ctx), r["ev"],
                note=f"num_ctx {ctx}")
    suite.check("e13.ollama.no-key", bool(c) and not any(x["key_header"] for x in c), r["ev"])

    # The Anthropic host pin: plain http to a remote host is refused.
    conns, text, snap, alive = refused_case(suite, sb, "anthropic-http-remote", [],
                                            {"ANTHROPIC_BASE_URL": f"http://0.0.0.0:{sb.sink.port}"}, "catalog's host")
    # The binary pins by host (catalog host or the egress allow list), not by
    # scheme, and ends the run with a failed-task row.
    said = "not the catalog's host" in text
    suite.check("e13.pin.anthropic-https-only", conns == 0 and said, snap,
                note=f"{conns} sink connections, refusal names the host pin: {said}", needs="floor")

    # Redirects: a 307 from the provider host to another host is not followed.
    srv = redirector(sb.sink.url + "/v1/messages")
    try:
        conns, text, snap, _ = refused_case(suite, sb, "redirect", [],
                                         {"ANTHROPIC_BASE_URL": f"http://127.0.0.1:{srv.server_address[1]}"}, "failed")
    finally:
        srv.shutdown()
        srv.server_close()
    suite.check("e13.pin.no-redirect", conns == 0 and "failed" in text, snap, note=f"{conns} sink connections",
                needs="floor")

    # `[egress] allow`: fetch reaches a host the USER's config lists and is
    # refused another, even one the repository's policy lists: a private
    # address is unlocked by the user's list only, never by the repository.
    saved = set_policy(sb, "allow = []", 'allow = ["127.0.0.2"]')
    saved_cfg = set_user_config(sb, '[egress]\nallow = ["127.0.0.1"]\n')
    sb.fake.page = "<p>egress-page-marker</p>"
    sb.fake.reset(scenario("e13-egress", FAKE=sb.fake.url, OTHER=f"http://127.0.0.2:{sb.fake.port}"))
    d = sb.harness("--plain", out=os.path.join(suite.dir, "egress"))
    try:
        turn(d, "fetch both", secs=15)
        snap = d.snap("egress")
    finally:
        leave(d)
    restore_policy(sb, saved)
    restore_user_config(sb, saved_cfg)
    results = [t for x in sb.fake.calls for t in x["tool_results"]]
    ev = suite.evidence("egress/results.txt", "\n---\n".join(t[:300] for t in results))
    suite.check("e13.egress.allowed", any("egress-page-marker" in t for t in results), ev)
    suite.check("e13.egress.refused", any("egress denied" in t and "127.0.0.2" in t for t in results)
                and not any(t.count("egress-page-marker") > 1 for t in results), ev)

    # Amazon Bedrock through the fake's Converse Stream route: only a binary built
    # with `--features bedrock` runs these; `--expect bedrock` makes a missing
    # feature a failure. Any other binary shows the plain refusal instead.
    if "bedrock" in suite.features:
        bedrock_cases(suite, sb)
        suite.skip("e13.bedrock.feature-off", "binary has bedrock")
    else:
        for cid in BEDROCK_CASES:
            suite.check(f"e13.bedrock.{cid}", False, needs="bedrock")
        ok, snap = bedrock_feature_off(suite, sb)
        suite.check("e13.bedrock.feature-off", ok, snap, note="/model names --features bedrock",
                    needs=None if "bedrock" not in suite.expect else "bedrock")

    wrong_key_cases(suite, sb)

    # Keys: never in argv while any session ran, never on disk or in logs.
    suite.check("e13.keys.argv", ps.samples > 0 and not ps.hits,
                suite.evidence("keys-ps.txt", f"{ps.samples} samples, keys seen {sorted(ps.hits)}"),
                note=f"{ps.samples} ps samples")
    hits = [p for k in KEYS for p in sb.grep_files(k)]
    suite.check("e13.keys.disk", not hits, suite.evidence("keys-disk.txt", "\n".join(hits) or "absent"),
                note="temp HOME, repo, audit and session logs")


def wrong_key_cases(suite, sb):
    """A key the vendor refuses is caught by the key check (a free model
    list) before the input opens: the card says so without the key, no
    model call is made, Esc leaves. Headless, there is
    no check and no prompt: the first call fails, exit non-zero."""
    before = set(audit_files(sb.home))
    sb.fake.reset([])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "wrong-key"), env={"ANTHROPIC_API_KEY": WKEY})
    try:
        card = d.until(lambda t: "rejectedthiskey(401)" in flat(t), 10)
        text, snap = d.text(), d.snap("wrong-key-card")
        d.keys("\x1b", settle=0.2)
        gone = d.until(lambda t: not d.alive(), 8) or not d.alive()
    finally:
        leave(d)
    rows = of(new_events(sb.home, before), "key_check")
    checks, refused, calls = list(sb.fake.key_checks), sb.fake.refused_calls, list(sb.fake.calls)
    ev = suite.evidence("wrong-key/checks.json", {"key_checks": checks, "refused_calls": refused,
                                                  "calls": len(calls), "audit": rows})
    suite.check("e13.keys.wrong-key-card",
                card and "Anthropicrejectedthiskey(401).Pasteanother,Esctoquit" in flat(text)
                and WKEY not in text and checks == [("/v1/models", True)] and refused == 0 and not calls,
                snap, note=f"card shown: {card}, {len(checks)} key checks, {refused + len(calls)} model calls")
    suite.check("e13.keys.wrong-key-audit",
                [(r.get("provider"), r.get("outcome")) for r in rows] == [("Anthropic", "rejected")]
                and not any(WKEY in str(r) for r in rows), ev, note=f"{len(rows)} key_check rows")
    suite.check("e13.keys.wrong-key-esc", gone, snap, note="Esc on the start card leaves")

    sb.fake.reset([])
    r = sb.run("run", "--", "hello", env={"ANTHROPIC_API_KEY": WKEY}, timeout=60)
    out = r.stdout + r.stderr
    ev = suite.evidence("wrong-key/headless.txt", f"exit {r.returncode}\n{out}")
    suite.check("e13.keys.wrong-key-headless",
                r.returncode != 0 and "authentication failed" in out and WKEY not in out
                and not sb.fake.key_checks and sb.fake.refused_calls >= 1, ev,
                note=f"exit {r.returncode}, {len(sb.fake.key_checks)} key checks, "
                     f"{sb.fake.refused_calls} refused calls")


BEDROCK_ID = "us.anthropic.claude-haiku-5-5"   # assets/catalog.toml: $0.11 in / $0.55 out per 1M tokens
BEDROCK_PRICE = (0.11, 0.55)
BEDROCK_CASES = ("start", "turn", "tool", "throttled", "cut", "pin", "no-creds", "secrets",
                 "access-card", "access-notice", "live")
NOVA_ID = "us.amazon.nova-pro-v1:0"          # the fake's control plane says NOT_AVAILABLE
DENIED_ID = "us.anthropic.claude-haiku-4-5-20251001-v1:0"   # the fake answers 403 AccessDenied


def flat(text):
    """Screen text without whitespace (long errors wrap mid-word)."""
    return "".join(text.split())


def bedrock_session(suite, sb, name, turns, prompt, done, endpoint=None, secs=15):
    """One Bedrock turn through the fake; returns the calls, the model-call
    audit rows written by it, the snap and whether `done` showed."""
    before = set(audit_files(sb.home))
    sb.fake.reset(turns)
    d = sb.harness("--plain", "--model", BEDROCK_ID, out=os.path.join(suite.dir, name),
                   env=bedrock_env(sb, endpoint))
    try:
        _, ok = turn(d, prompt, done=done, secs=secs)
        snap = d.snap(name)
    finally:
        leave(d)
    calls = list(sb.fake.calls)
    rows = of(new_events(sb.home, before), "model_call")
    ev = suite.evidence(f"{name}/calls.json", [dict(c, tool_results=[r[:300] for r in c["tool_results"]]) for c in calls])
    return {"calls": calls, "rows": rows, "snap": snap, "done": ok, "ev": ev}


def bedrock_cases(suite, sb):
    """The Bedrock cases (feature build only): turn, tool round trip, the
    endpoint pin, secrets; and the user config lists the loopback host."""
    saved_cfg = set_user_config(sb, '[egress]\nallow = ["127.0.0.1"]\n')
    try:
        # Start-up: `--model <bedrock id>` and no ANTHROPIC key variable at all
        # start straight into the harness and complete a turn.
        r = bedrock_session(suite, sb, "bedrock-start", [{"text": "Started on Bedrock."}], "hello", "Started on Bedrock.")
        suite.check("e13.bedrock.start", r["done"] and len(r["calls"]) == 1,
                    r["ev"], note=f"{len(r['calls'])} requests, no ANTHROPIC_* variable set", needs="bedrock")

        # A plain turn: one request, the audit row, the price times the usage.
        r = bedrock_session(suite, sb, "bedrock-turn", [{"text": "Bedrock answer.", "usage": {"in": 1000, "out": 400}}],
                            "hello", "Bedrock answer.")
        c, rows = r["calls"], r["rows"]
        row = rows[0] if rows else {}
        want = (1000 * BEDROCK_PRICE[0] + 400 * BEDROCK_PRICE[1]) / 1e6
        wire = len(c) == 1 and c[0]["path"] == f"/model/{BEDROCK_ID}/converse-stream" and c[0]["model"] == BEDROCK_ID
        region = bool(c) and "/us-east-1/" in "/" + (c[0]["auth_scope"] or "")
        route = row.get("route") or ""
        cost = row.get("cost_usd")
        suite.check("e13.bedrock.turn", r["done"] and wire and region and len(rows) == 1
                    and row.get("provider") == "bedrock" and "us-east-1" in route and "credentials env" in route
                    and cost is not None and abs(cost - want) < 1e-7,
                    r["ev"], note=f"{len(c)} requests, scope {(c[0]['auth_scope'] if c else None)}, route `{route}`, "
                                   f"cost {cost} (want {want:.7f})", needs="bedrock")

        # A tool use block out, the tool result block in on the next call.
        r = bedrock_session(suite, sb, "bedrock-tool", [
            {"text": "Reading.", "tools": [{"name": "read", "input": {"path": "README.md"}}]},
            {"text": "Tool round trip done."}], "read the readme", "Tool round trip done.")
        c = r["calls"]
        back = [t for x in c for t in x["tool_results"]]
        suite.check("e13.bedrock.tool", r["done"] and len(c) == 2 and "read" in c[0]["tools"]
                    and any("A small repository" in t for t in back) and not any(x["unknown_ids"] for x in c),
                    r["ev"], note=f"{len(c)} requests, {len(back)} tool results back", needs="bedrock")

        access_cases(suite, sb)
    finally:
        restore_user_config(sb, saved_cfg)
        sb.fake.bedrock_access = {}
    live_case(suite, sb)

    saved_cfg = set_user_config(sb, '[egress]\nallow = ["127.0.0.1"]\n')
    try:
        # A mid-stream ThrottlingException frame on the first call: the harness
        # retries and the second call completes.
        r = bedrock_session(suite, sb, "bedrock-throttled", [
            {"exception": "ThrottlingException", "message": "Too many requests, slow down"},
            {"text": "Retried fine."}], "hello", "Retried fine.", secs=40)
        c = r["calls"]
        suite.check("e13.bedrock.throttled", r["done"] and len(c) == 2
                    and all(x["path"] == f"/model/{BEDROCK_ID}/converse-stream" for x in c),
                    r["ev"], note=f"{len(c)} converse-stream requests", needs="bedrock")

        # A stream cut mid-frame ends the call (an error or a retry), never a hang.
        r = bedrock_session(suite, sb, "bedrock-cut", [{"text": "Cut short.", "cut": 150}, {"text": "After the cut."}],
                            "hello", "After the cut.", secs=40)
        c = r["calls"]
        suite.check("e13.bedrock.cut", len(c) >= 1 and (r["done"] or "failed" in open(r["snap"]).read()),
                    r["ev"], note=f"{len(c)} requests; ended with a retry or a failed call", needs="bedrock")
    finally:
        restore_user_config(sb, saved_cfg)

    # No credentials anywhere (empty HOME, no AWS variables): the setup card.
    sb.fake.reset([])
    d = sb.harness("--plain", "--model", BEDROCK_ID, out=os.path.join(suite.dir, "bedrock-no-creds"),
                   env=dict(bedrock_env(sb), AWS_ACCESS_KEY_ID=None, AWS_SECRET_ACCESS_KEY=None))
    try:
        d.pump(1.0)
        text, snap = d.text(), d.snap("bedrock-no-creds")
    finally:
        leave(d)
    suite.check("e13.bedrock.no-creds", "pick a model to start" in text and not sb.fake.calls, snap,
                note="the setup card shows, no request sent", needs="bedrock")

    # The endpoint override on a host that is not loopback and not in the
    # user's `[egress] allow` is refused unsent. (127.0.0.1 is loopback, so
    # the sink is reached as 0.0.0.0, like the other families' pin cases.)
    conns, text, snap, _ = refused_case(suite, sb, "bedrock-pin", ["--model", BEDROCK_ID],
                                        bedrock_env(sb, f"http://0.0.0.0:{sb.sink.port}"), "catalog's host")
    suite.check("e13.bedrock.pin", conns == 0 and "providerhost0.0.0.0isnotthe" in flat(text), snap,
                note=f"{conns} sink connections, the refusal names the host pin", needs="bedrock")

    # Secrets: not in the bash child, the audit or the session log; an error
    # from Bedrock reaches the screen scrubbed and names the model and region.
    saved_cfg = set_user_config(sb, '[egress]\nallow = ["127.0.0.1"]\n')
    try:
        leak = f"not authorized for key {AWS_FAKE_KEY_ID} secret {AWS_FAKE_SECRET}"
        sb.fake.reset(scenario("e13-env"))
        d = sb.harness("--plain", "--model", BEDROCK_ID, out=os.path.join(suite.dir, "bedrock-secrets"),
                       env=bedrock_env(sb))
        try:
            _, done = turn(d, "show the environment", done="Environment shown.", secs=15)
            results = [t for x in sb.fake.calls for t in x["tool_results"]]
            shown = ""
            if "userrun" in suite.features:
                d.keys("!env\r", settle=1.5)
                shown = d.text()
            sb.fake.reset([{"status": 403, "error_type": "AccessDeniedException", "message": leak}])
            d.keys("trigger the error\r")
            d.until(lambda t: "denied" in t.lower() or "failed" in t.lower() or "authorized" in t.lower(), 15)
            d.pump(0.8)
            screen = d.text()
            snap = d.snap("bedrock-secrets")
        finally:
            leave(d)
    finally:
        restore_user_config(sb, saved_cfg)
    ev = suite.evidence("bedrock-secrets/results.txt", "\n---\n".join(t[:400] for t in results) + "\n=== screen\n" + screen)
    both = (AWS_FAKE_KEY_ID, AWS_FAKE_SECRET)
    hits = [p for k in both for p in sb.grep_files(k)]
    flatscreen = flat(screen)
    scrubbed = not any(k in flatscreen or k in flat(shown) for k in both)
    named = BEDROCK_ID in flatscreen and "us-east-1" in flatscreen
    # The provider shows its own AccessDenied text, not the response body, so the
    # key and secret echoed in the fake's body (`leak`) cannot reach the screen.
    exercised = "awsdeniedaccesstomodel" in flatscreen.lower()
    ran_env = "userrun" in suite.features
    suite.check("e13.bedrock.secrets", done and bool(results) and "PATH=" in results[0]
                and not any(k in t for t in results for k in both) and not hits and scrubbed and named and exercised,
                ev, note=f"child env clean: {not any(k in t for t in results for k in both)}, disk hits {len(hits)}, "
                          f"screen scrubbed: {scrubbed}, provider's denied-access text on screen: {exercised}, names model and region: {named}, "
                          + ("`!env` checked" if ran_env else "`!env` not checked: binary lacks userrun"), needs="bedrock")


def access_cases(suite, sb):
    """A pick asks the fake control plane first. Not enabled: the
    pick is saved, the card names the console step, no model call is made.
    No permission to ask: the pick goes through with the notice."""
    sb.fake.reset([])
    sb.fake.bedrock_access = {"amazon.nova-pro-v1:0": "NOT_AVAILABLE",
                              "anthropic.claude-haiku-4-5-20251001-v1:0": "DENIED"}
    pol = os.path.join(sb.repo, ".govrun", "policy.toml")
    saved = open(pol).read()
    d = sb.harness("--plain", "--model", BEDROCK_ID, out=os.path.join(suite.dir, "bedrock-access"), env=bedrock_env(sb))
    try:
        d.pump(1.0)
        d.keys(f"/model {NOVA_ID}\r", settle=0.3)
        card = d.until(lambda t: "enableAmazonmodelsinus-east-1" in flat(t), 8)
        card_text, card_snap = d.text(), d.snap("bedrock-access-card")
        d.keys("\x1b", settle=0.6)
        d.keys(f"/model {DENIED_ID}\r", settle=0.1)
        notice = d.until(lambda t: "accesscheckskipped" in flat(t), 8)
        d.pump(1.0)
        notice_text, notice_snap = d.text(), d.snap("bedrock-access-notice")
    finally:
        leave(d)
    policy = open(pol).read()
    with open(pol, "w") as f:
        f.write(saved)
    control = list(sb.fake.control_calls)
    asked = [p for p, _ in control]
    scopes = {sc for _, sc in control}
    nova_calls = [c for c in sb.fake.calls if "nova" in (c.get("model") or "")]
    ev = suite.evidence("bedrock-access/control.json", {"control": control, "policy": policy})
    suite.check("e13.bedrock.access-card", card and "notenabledforyouraccount" in flat(card_text)
                and f'model = "{NOVA_ID}"' in policy and not nova_calls
                and "/foundation-model-availability/amazon.nova-pro-v1:0" in asked
                and all(sc and "us-east-1/bedrock" in sc for sc in scopes),
                card_snap, note=f"card shown: {card}, saved: {NOVA_ID in policy}, {len(nova_calls)} Nova model calls, "
                                f"{len(control)} control-plane calls, scopes {sorted(s or '' for s in scopes)}", needs="bedrock")
    suite.check("e13.bedrock.access-notice", notice and DENIED_ID in flat(notice_text), notice_snap,
                note=f"notice shown: {notice}; the switch went through: {DENIED_ID in flat(notice_text)}", needs="bedrock")
    return ev


def live_case(suite, sb):
    """`govrun models --live` against the fake control plane: vendors, availability,
    the catalog rows per model, the console step; Meta and embeddings left out."""
    sb.fake.reset([])
    sb.fake.bedrock_access = {"anthropic.claude-opus-5-5": "NOT_AVAILABLE"}
    try:
        r = sb.run("models", "--live", env=bedrock_env(sb))
    finally:
        sb.fake.bedrock_access = {}
    out = r.stdout
    ev = suite.evidence("bedrock-live.txt", out + "\n=== stderr\n" + r.stderr)
    lines = out.splitlines()
    row = lambda mid: next((l for l in lines if l.strip().startswith(mid + " ")), "")
    ok = (r.returncode == 0 and lines[:1] == ["Bedrock models for this account · us-east-1 · 4 found"]
          and all(v in lines for v in ("Amazon", "Anthropic", "OpenAI"))
          and "available" in row("anthropic.claude-haiku-5-5") and "us.anthropic.claude-haiku-5-5" in row("anthropic.claude-haiku-5-5")
          and "not enabled" in row("anthropic.claude-opus-5-5")
          and "enable Anthropic models in us-east-1" in out
          and "llama" not in out and "titan" not in out
          and len(sb.fake.control_calls) == 5 and not sb.fake.calls)
    suite.check("e13.bedrock.live", ok, ev, note=f"exit {r.returncode}, {len(lines)} lines, "
                                                f"{len(sb.fake.control_calls)} control-plane calls, {len(sb.fake.calls)} model calls",
                needs="bedrock")


def bedrock_feature_off(suite, sb):
    """On a binary without the feature, `/model <bedrock id>` is a plain refusal."""
    d = sb.harness("--plain", out=os.path.join(suite.dir, "bedrock-off"))   # starts on the Anthropic fake
    try:
        d.keys(f"/model {BEDROCK_ID}\r")
        d.until(lambda t: "features bedrock" in flat(t) or "--features" in t, 8)
        d.pump(0.5)
        text, snap = d.text(), d.snap("bedrock-off")
    finally:
        leave(d)
    return "--featuresbedrock" in flat(text) and "doesnotinclude" in flat(text), snap
