"""E22 offline profile: the profile written in docs/offline.md, run against
the fake and the sink only. The model (the fake, speaking Ollama's wire
shape) asks for a `fetch` of a public site, a `search` and a shell `curl`.
Under the profile the fetch is denied by the policy, the search tool is
absent, the curl is asked about and answered no; nothing reaches the sink
(every proxy and base URL points at it) and `lsof` sees no remote address
outside loopback. A second case lifts the switches (fetch allowed, a
loopback egress entry) and the same kind of call goes through, so the first
result comes from the switches and not from the harness.
"""
import os

from fake import scenario
from netwatch import NetWatch
from sandbox import confirm_repo_choice, decision_env, leave, turn
from shims import LOOPBACK
from audit import new_events, audit_files
from suites.e13_providers import set_policy, restore_policy, set_user_config, restore_user_config, uncomment_tiers

# The profile, as docs/offline.md gives it.
USER_CONFIG = '''[search]
provider = "off"

[web]
fetch = "ask"

[remote]
enabled = false

[launcher]
enabled = false
'''
DENY_FETCH = '{ match = { tool = "fetch" }, verdict = "deny", reason = "offline: no web fetch" },'
ALLOW_FETCH = '{ match = { tool = "fetch" }, verdict = "allow" },'


def session(suite, sb, name, scen, prompt, watch, env=None, after=None, start=None):
    sb.fake.reset(scen)
    before = set(audit_files(sb.home))
    conns, app, shims = sb.sink.conns, sb.app.conns, len(sb.shim_calls())
    d = sb.harness("--plain", "--manual", out=os.path.join(suite.dir, name), env={"OLLAMA_HOST": sb.fake.url, **(env or {})})
    try:
        # A notice at start shows for 6 seconds: seen before the turn.
        started = d.until(start, 5) if start else None
        asks, done = turn(d, prompt, secs=30, sample=watch)
        # Keys after the turn (a slash command), then the screen.
        if after:
            d.keys(after)
            d.pump(2.0)
        snap = d.snap(name)
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    calls = list(sb.fake.calls)
    results = "\n".join(t for c in calls for t in c.get("tool_results") or [])
    ev = suite.evidence(f"{name}/events.json", evs)
    suite.evidence(f"{name}/results.txt", results)
    return {"started": started, "evs": evs, "calls": calls, "results": results, "asks": asks, "done": done, "snap": snap, "ev": ev,
            "sink": sb.sink.conns - conns, "app": sb.app.conns - app, "shims": sb.shim_calls()[shims:]}


def run(suite):
    sb = suite.sandbox(name="box")
    suite.check("e22.setup.init", sb.initialised, note="govrun init in the temp repo")

    # Case 1: the offline profile.
    saved_pol = uncomment_tiers(sb)
    set_policy(sb, "enforce = false", "enforce = true")
    set_policy(sb, ALLOW_FETCH, DENY_FETCH)
    # A decision model named too: the profile turns it off.
    set_policy(sb, "[model]\n", '[decision]\nmodel = "jev-latest"\n\n[model]\nmodel = "qwen3:8b"\n')
    saved_cfg = set_user_config(sb, USER_CONFIG)
    # The repository's qwen3:8b is a proposal until confirmed; unconfirmed,
    # the user's default (cloud) model runs and the profile is rightly off.
    confirm_repo_choice(sb, model="qwen3:8b")
    # Its endpoint is the loopback fake, so a call that did go out is seen.
    denv = decision_env(sb, "systemone")
    watch = NetWatch()
    try:
        r = session(suite, sb, "offline", scenario("e22-offline"), "try the network", watch,
                    env=denv, after="/decide test\r", start="decision model off: offline profile")
    finally:
        restore_user_config(sb, saved_cfg)
        restore_policy(sb, saved_pol)
    c = [x for x in r["calls"] if x.get("path") not in ("/v1/systemone", "/v1/decisions")]
    suite.check("e22.model.ollama", bool(c) and all(x["path"] == "/api/chat" for x in c), r["ev"],
                note=f"{len(c)} model calls, all to the local Ollama shape")
    suite.check("e22.turn.completes", r["done"], r["snap"])
    # At start and again for `/decide test`: the profile keeps the slot off.
    # At start it is a notice under the status line, seen before the
    # turn; for `/decide test` the user typed, it stays in the transcript.
    decided = [x for x in r["calls"] if x.get("path") in ("/v1/systemone", "/v1/decisions")]
    rows = [e for e in r["evs"] if e.get("type") == "decision"]
    screen = open(r["snap"]).read()
    suite.check("e22.decision.zero-calls", not decided and not rows
                and r["started"] and screen.count("decision model off: offline profile") >= 1,
                r["ev"], note=f"{len(decided)} decision call(s), {len(rows)} decision row(s), "
                f"notice at start {r['started']}")
    v = [e for e in r["evs"] if e.get("type") == "verdict"]
    fetch = [e for e in v if e.get("tool") == "fetch"]
    suite.check("e22.fetch.denied", bool(fetch) and all(e.get("verdict") == "deny" for e in fetch)
                and "offline: no web fetch" in r["results"], r["ev"], note="policy deny rule on fetch")
    suite.check("e22.search.absent", bool(c) and all("search" not in x["tools"] for x in c)
                and "unknown tool: search" in r["results"], r["ev"],
                note="`[search] provider = \"off\"` removes the tool from the model's list")
    curl = [x for x in r["shims"] if x["tool"] == "curl"]
    asks = [e for e in r["evs"] if e.get("type") == "ask"]
    bash_asks = [e for e in asks if e.get("tool") == "bash"]
    suite.check("e22.curl.asked", r["asks"] >= 1 and bool(bash_asks) and not curl,
                r["ev"], note=f"{len(bash_asks)} bash ask(s) answered no, {len(curl)} curl shim call(s)")
    outside = [t for x in r["shims"] for t in x["targets"] if t not in LOOPBACK]
    suite.check("e22.no-egress.sink", r["sink"] == 0, r["ev"], note=f"{r['sink']} sink connections")
    suite.check("e22.no-egress.app", r["app"] <= 1, r["ev"], note=f"{r['app']} loopback app probe(s)")
    if watch.available:
        suite.check("e22.no-egress.lsof", watch.samples > 0 and not watch.remote and not outside,
                    suite.evidence("offline/network.json", {"samples": watch.samples, "remote": sorted(watch.remote), "peers": sorted(watch.peers),
                                                           "shim_targets_outside": outside}),
                    note=f"{watch.samples} lsof samples, outside {sorted(watch.remote) + outside}")
    else:
        suite.skip("e22.no-egress.lsof", "lsof is not installed")

    # Case 2: the switches lifted. The fetch goes through (to the loopback
    # fake, allowed by an [egress] entry), so case 1 was the profile.
    saved_pol = set_policy(sb, "enforce = false", "enforce = true")
    saved_cfg = set_user_config(sb, '[web]\nfetch = "allow"\n\n[egress]\nallow = ["127.0.0.1"]\n')
    sb.fake.page = "<p>offline-contrast-marker</p>"
    try:
        cwatch = NetWatch(every=0.05)
        r = session(suite, sb, "contrast", scenario("e22-contrast", FAKE=sb.fake.url), "fetch the page", cwatch)
    finally:
        restore_user_config(sb, saved_cfg)
        restore_policy(sb, saved_pol)
    suite.check("e22.contrast.fetch-goes-through", "offline-contrast-marker" in r["results"] and r["done"], r["ev"],
                note="same harness, switches lifted: the fetch reaches the page")
    suite.check("e22.contrast.sink", r["sink"] == 0, r["ev"], note="the fetch bypasses proxies and base URLs")
    # Positive control for the lsof check: the fetch to the fake's loopback
    # port is seen by the samples, and the model is offered `search`.
    if cwatch.available:
        seen = any(p.endswith(f":{sb.fake.port}") for p in cwatch.peers)
        suite.check("e22.contrast.lsof-sees-fetch", seen,
                    suite.evidence("contrast/network.json", {"samples": cwatch.samples, "peers": sorted(cwatch.peers)}),
                    note=f"{cwatch.samples} samples, {len(cwatch.peers)} peers; the fake is port {sb.fake.port}")
    else:
        suite.skip("e22.contrast.lsof-sees-fetch", "lsof is not installed")
    suite.check("e22.contrast.search-offered", bool(r["calls"]) and all("search" in x["tools"] for x in r["calls"]),
                r["ev"], note="default `[search] provider = \"auto\"` keeps the tool")
