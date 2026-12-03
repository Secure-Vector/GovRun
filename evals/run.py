#!/usr/bin/env python3
"""GovRun evals runner.

  python3 evals/run.py --suite all --bin target/release/govrun
  python3 evals/run.py --suite e3,e7 --cols 120 --rows 40

Black-box: drives the binary in a temp HOME and a temp repo against a
loopback fake provider. Writes evals/results/<stamp>/report.md, report.json
and png/. Exit 1 on any failed check. A check whose feature the binary
lacks is skipped with the reason, never failed.
"""
import sys

if sys.version_info < (3, 11):
    sys.exit("the evals need Python 3.11 or newer")

import argparse
import datetime
import importlib
import os
import re
import time

HERE = os.path.dirname(os.path.abspath(__file__))
# lib goes last: lib/copy.py (the E18 word list) must never shadow the
# standard `copy` module that pyte uses; E18 loads it by path.
sys.path.append(os.path.join(HERE, "lib"))
sys.path.insert(0, HERE)

from report import Report, Suite  # noqa: E402
from sandbox import Sandbox  # noqa: E402
from screens import status_row  # noqa: E402

# id -> (module, title). E2, E9, E10 and E19 come in step 3.
SUITES = {
    "e1": ("suites.e01_agents", "multi-agent runs"),
    "e2": (None, "coding practices, complete app"),
    "e3": ("suites.e03_security", "guardrails and security"),
    "e4": ("suites.e04_sessions", "sessions"),
    "e5": ("suites.e05_warden", "the Warden"),
    "e6": ("suites.e06_governance", "governance column"),
    "e7": ("suites.e07_commands", "models and commands"),
    "e8": ("suites.e08_interactions", "interactions"),
    "e9": (None, "harness comparison"),
    "e10": (None, "platforms and terminals"),
    "e11": ("suites.e11_cost", "cost and context"),
    "e12": ("suites.e12_audit", "audit truth"),
    "e13": ("suites.e13_providers", "providers and keys"),
    "e14": ("suites.e14_resilience", "resilience"),
    "e15": ("suites.e15_steering", "steering and user runs"),
    "e16": ("suites.e16_sensors", "sensors"),
    "e17": ("suites.e17_learning", "memory, learn, precedent, lessons"),
    "e18": ("suites.e18_copy", "accessibility, brand and copy"),
    "e19": (None, "performance and soak"),
    "e20": ("suites.e20_golden", "golden screens"),
    "e21": ("suites.e21_remote", "approve from anywhere"),
    "e22": ("suites.e22_offline", "offline profile"),
    "e23": ("suites.e23_decision", "approval routing with a decision model"),
    "e24": ("suites.e24_images", "images in, governed"),
    "e25": ("suites.e25_jobs", "jobs"),
    "e26": ("suites.e26_lsp", "language server"),
    "e27": ("suites.e27_patch", "patch, one change"),
    "e29": ("suites.e29_notebook", "notebooks by cell"),
    "e30": ("suites.e30_test", "test, only the failures"),
    "e31": ("suites.e31_remember", "remember, one fact, undoable"),
    "e32": ("suites.e32_prices", "price refresh, without the network"),
}
EYE = "◉"
# Every feature name a check may need (for --expect). The probe detects the
# first eight and `bedrock`; suites add the rest from their own static signals.
FEATURES = ("floor", "warden", "lessons", "steer", "userrun", "precedent", "restart", "noauto", "title",
            "team", "bench-caps", "harness-cap", "sensor-check", "cmd-receipt", "bedrock", "decision")



def features(binary, scratch, cols, rows):
    """The feature set of the binary, from `govrun doctor`, `govrun --help`
    and one short harness run against the fake."""
    feats, notes = set(), {}
    sb = Sandbox(binary, "probe", os.path.join(scratch, "probe"),
                 [{"text": "Probe.", "tools": [{"name": "bash", "input": {"command": "sleep 1"}}], "delay": 1.5}],
                 cols=cols, rows=rows)
    try:
        doctor = sb.run("doctor").stdout
        if any(line.startswith("floor:") for line in doctor.splitlines()):
            feats.add("floor")
        # `bedrock`: the model list shows a Bedrock row that is in this build
        # (a build without the cargo feature marks every such row "not in this build").
        models = sb.run("models").stdout
        rows = [ln for ln in models.splitlines() if " bedrock " in ln]
        if rows and any("not in this build" not in ln for ln in rows):
            feats.add("bedrock")
        # `decision`: `govrun models` lists the decision models beside the LLMs.
        if "decision models" in models:
            feats.add("decision")
        helptext = sb.run("--help").stdout
        if "/lessons" in helptext or re.search(r"^\s+lessons\s", helptext, re.M):
            feats.add("lessons")
        version = sb.run("--version").stdout.strip()
        d = sb.harness(settle=2.0)
        try:
            idle = status_row(d.lines())
            seen_eye = EYE in idle
            # `!` typed (not sent) shows the user-run hint when runs exist.
            d.keys("!", settle=0.4)
            if "runs it here" in d.text():
                feats.add("userrun")
            d.keys("\x1b", settle=0.3)
            d.keys("probe\r")
            d.pump(0.5)
            d.keys("probe line\r", settle=0.4)  # during the turn: queued when steering exists
            if "queued" in d.text():
                feats.add("steer")
            end = time.time() + 6
            while time.time() < end and "Done." not in d.text():
                d.pump(0.15)
            d.pump(0.6)
            seen_eye = seen_eye or EYE in status_row(d.lines())
            d.snap("probe")
        finally:
            d.quit()
        # Static signals, read from the binary's own lists before any suite
        # runs (never from the outcome a suite then asserts).
        # `precedent`: a fresh harness's `/help all` lists /precedent.
        d = sb.harness("--plain", settle=1.5)
        try:
            d.keys("/help all\r", settle=0.8)
            if "/precedent" in d.text():
                feats.add("precedent")
            # `harness-cap`: the same list names /budget (`[budget] session_usd`).
            if "/budget" in d.text():
                feats.add("harness-cap")
            d.snap("probe-help")
        finally:
            d.quit()
        # `restart`: the launcher's keys overlay lists a restart key.
        d = sb.harness("launch", cols=160, rows=44, settle=1.5)
        try:
            d.keys("\x1b", settle=0.4)
            d.keys("?", settle=0.6)
            if re.search(r"\brestart", d.text()):
                feats.add("restart")
            d.snap("probe-launcher-keys")
        finally:
            d.quit()
        if seen_eye:
            feats.add("warden")
        notes["idle status row"] = idle.strip()
    finally:
        sb.close()
    return feats, version, notes


def main():
    ap = argparse.ArgumentParser(description="run the GovRun evals")
    ap.add_argument("--suite", default="all", help="e3,e5 or all")
    ap.add_argument("--bin", default=os.path.join(os.path.dirname(HERE), "target", "release", "govrun"))
    ap.add_argument("--model", default="", help="ollama:<name> for E2/E9 (step 3)")
    ap.add_argument("--cols", type=int, default=120)
    ap.add_argument("--rows", type=int, default=40)
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--expect", default="", help="features the binary must have, comma separated: "
                    f"{', '.join(FEATURES)}, cmd-<subcommand>; their checks fail instead of skipping when not "
                    "detected")
    ap.add_argument("--slow", action="store_true", help="also E2 and E9 (step 3)")
    ap.add_argument("--update", action="store_true", help="E20: write the golden screens instead of diffing")
    ap.add_argument("--soak", action="store_true", help="also the E19 soak (step 3)")
    a = ap.parse_args()
    binary = os.path.abspath(a.bin)
    if not os.access(binary, os.X_OK):
        print(f"no binary at {binary}: build it or pass --bin", file=sys.stderr)
        return 2
    wanted = list(SUITES) if a.suite == "all" else [s.strip().lower() for s in a.suite.split(",") if s.strip()]
    unknown = [s for s in wanted if s not in SUITES]
    if unknown:
        print(f"unknown suite: {', '.join(unknown)}", file=sys.stderr)
        return 2
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    out = os.path.join(a.out, stamp)
    started = time.time()
    feats, version, notes = features(binary, out, a.cols, a.rows)
    expect = {f.strip() for f in a.expect.split(",") if f.strip()}
    meta = {"govrun": version, "binary": binary, "model": a.model or "fake (loopback)",
            "terminal": f"{a.cols}x{a.rows} xterm-256color", "features": sorted(feats) or ["none"],
            "suites": [s for s in wanted if SUITES[s][0]], "started": stamp, "probe": notes,
            "not yet written": [s for s in wanted if not SUITES[s][0]],
            "expected": sorted(expect) or ["none"],
            "expected but missing": sorted(expect - feats) or ["none"]}
    rep = Report(out, meta)
    print(f"govrun: {version} · features: {', '.join(sorted(feats)) or 'none'}")
    for sid in wanted:
        module, title = SUITES[sid]
        if module is None:
            if a.suite != "all":
                rep.rows.append({"suite": sid, "check": f"{sid}.suite", "result": "skip", "evidence": "",
                                 "note": "suite not written yet (later step)"})
            continue
        suite = Suite(rep, sid, title, binary, feats, a.cols, a.rows, expect)
        suite.slow, suite.update = a.slow, a.update
        t0 = time.time()
        try:
            importlib.import_module(module).run(suite)
        except Exception as exc:  # a crash is a failed row, and the run goes on
            rep.crash(sid, exc)
        finally:
            suite.close()
        s = rep.summary().get(sid, {"pass": 0, "fail": 0, "skip": 0})
        print(f"{sid:4} {title:32} pass {s['pass']:3}  fail {s['fail']:3}  skip {s['skip']:3}  ({time.time() - t0:.0f} s)")
    rep.meta["seconds"] = round(time.time() - started)
    rep.meta["features"] = sorted(feats) or ["none"]  # suites may add what they probed
    rep.write()
    print(f"report: {os.path.join(out, 'report.md')}")
    return 1 if rep.failed() else 0


if __name__ == "__main__":
    sys.exit(main())
