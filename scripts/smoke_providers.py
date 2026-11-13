#!/usr/bin/env python3
"""One live turn per provider, with your own keys.

For each catalog provider whose key variable is set in the environment, runs
the release binary (`govrun run --queue`, headless) once with the provider's first catalog model, in a temp
repo, and prints one row: provider, model, result, seconds. A provider whose
key is not set is skipped and nothing is sent to it. A maintainer runs this by
hand; evals and CI never do.

    python3 scripts/smoke_providers.py [--provider NAME] [--model ID]
                                       [--all-models] [--binary PATH]

Amazon Bedrock (a `--features bedrock` binary, your AWS credentials):

    python3 scripts/smoke_providers.py --provider bedrock --family nova|gpt|claude [--model ID]

runs every catalog row of the family (or the one `--model`) for one turn that
must make one `read` tool call, and prints one row per model: ok only when the
turn finished and the audit shows the read. Nothing is sent without
AWS_PROFILE or AWS_ACCESS_KEY_ID in the environment. When a family passes
once, a maintainer removes its `smoke = "pending"` from the catalog.

Tool calls and usage on any keyed provider:

    python3 scripts/smoke_providers.py --provider openai --wire responses
                                       --all-models --tools [--twice]

`--wire responses|chat` keeps only the models with that catalog wire.
`--tools` uses the read-tool prompt, counts a run ok only when the turn
finished and the audit shows the read, and prints after each row the usage
the audit recorded (input, cache read, cache write, output tokens) and the
cost GovRun computed. `--twice` runs each model a second time in the same
repo, so the second row shows what the provider cached.
"""
import argparse
import glob
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time

try:
    import tomllib
except ModuleNotFoundError:  # Python before 3.11
    tomllib = None

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CATALOG = os.path.join(ROOT, "crates", "govrun-provider", "assets", "catalog.toml")
PROMPT = "Reply with the single word ok. Call no tools."
TIMEOUT = 90
HEADER = "Live smoke: only providers whose key variable is set are called; with no key set nothing is sent."
BEDROCK_PROMPT = "Use the read tool once to read README.md, then reply with the single word ok."
BEDROCK_HEADER = "Bedrock tool-call smoke: one turn per model with one read call, signed with your AWS credentials."
FAMILIES = ("claude", "gpt", "nova")


def bedrock_rows(path=CATALOG, family=None):
    """[(id, smoke)] of the catalog's Bedrock rows, of `family` when given, in catalog order."""
    if tomllib is None:
        raise SystemExit("python 3.11 or newer is needed (tomllib)")
    with open(path, "rb") as f:
        data = tomllib.load(f)
    return [(m["id"], m.get("smoke", "")) for m in data.get("model", [])
            if m.get("api") == "bedrock" and (family is None or m.get("family") == family)]


def aws_signal(env):
    """True when the environment names AWS credentials (never reads ~/.aws)."""
    return any(env.get(v, "").strip() for v in ("AWS_PROFILE", "AWS_ACCESS_KEY_ID"))


def bedrock_env(env, real_home):
    """The run's environment: the temp HOME hides ~/.aws, so the AWS SDK is
    pointed at the user's own files by path (it reads them; this script never does)."""
    out = dict(env)
    out.setdefault("AWS_CONFIG_FILE", os.path.join(real_home, ".aws", "config"))
    out.setdefault("AWS_SHARED_CREDENTIALS_FILE", os.path.join(real_home, ".aws", "credentials"))
    return out


def event(row):
    """The event of one audit row: rows nest it under `kind`."""
    if not isinstance(row, dict):
        return {}
    kind = row.get("kind")
    return kind if isinstance(kind, dict) else row


def read_calls(home):
    """How many audit events under the temp HOME name the `read` tool."""
    n = 0
    for p in glob.glob(os.path.join(home, "**", "audit", "*.jsonl"), recursive=True):
        with open(p, errors="replace") as f:
            for line in f:
                try:
                    e = json.loads(line)
                except ValueError:
                    continue
                e = event(e)
                n += e.get("tool") == "read" and e.get("type") == "verdict"
    return n


def usage_totals(home):
    """The sums of the `model_call` audit rows under the temp HOME: input,
    cache read, cache write and output tokens and the cost in USD."""
    t = {"input": 0, "cache_read": 0, "cache_write": 0, "output": 0, "cost": 0.0, "calls": 0}
    for p in glob.glob(os.path.join(home, "**", "audit", "*.jsonl"), recursive=True):
        with open(p, errors="replace") as f:
            for line in f:
                try:
                    e = json.loads(line)
                except ValueError:
                    continue
                e = event(e)
                if e.get("type") != "model_call":
                    continue
                t["calls"] += 1
                t["input"] += int(e.get("input_tokens") or 0)
                t["cache_read"] += int(e.get("cache_read_tokens") or 0)
                t["cache_write"] += int(e.get("cache_write_tokens") or 0)
                t["output"] += int(e.get("output_tokens") or 0)
                t["cost"] += float(e.get("cost_usd") or 0)
    return t


def usage_delta(before, after):
    """What one run added to the audit totals."""
    return {k: after[k] - before[k] for k in after}


def format_usage(u):
    """`  usage: 2 calls · in 9000 (cache read 6000, cache write 2000) · out 300 · cost $0.012345`;
    `input` is the audit's `input_tokens`, which includes the cached parts."""
    return (f"  usage: {u['calls']} calls · in {u['input']} (cache read {u['cache_read']}, "
            f"cache write {u['cache_write']}) · out {u['output']} · cost ${u['cost']:.6f}")


def load_catalog(path=CATALOG):
    """{provider: {"key_env": str, "models": [id, ...], "wires": {id: wire}}}
    in catalog order, local providers (no key_env) left out. A row without
    `wire` is `chat`."""
    if tomllib is None:
        raise SystemExit("python 3.11 or newer is needed (tomllib)")
    with open(path, "rb") as f:
        data = tomllib.load(f)
    out = {}
    for m in data.get("model", []):
        key = m.get("key_env")
        if not key:
            continue
        p = out.setdefault(m["provider"], {"key_env": key, "models": [], "wires": {}})
        p["models"].append(m["id"])
        p["wires"][m["id"]] = m.get("wire", "chat")
    return out


def plan(catalog, env, provider=None, model=None, all_models=False, wire=None):
    """[(provider, model)] to run: key set, filtered by --provider and
    --wire, first model unless --model or --all-models."""
    rows = []
    for name, p in catalog.items():
        if provider and name != provider:
            continue
        if not env.get(p["key_env"], "").strip():
            continue
        models = p["models"]
        if wire:
            wires = p.get("wires", {})
            models = [m for m in models if wires.get(m, "chat") == wire]
        if not models:
            continue
        if model:
            if model in models:
                rows.append((name, model))
        elif all_models:
            rows.extend((name, m) for m in models)
        else:
            rows.append((name, models[0]))
    return rows


def owner_of(catalog, model):
    """The provider whose catalog row has this model id, or None."""
    return next((n for n, p in catalog.items() if model in p["models"]), None)


def mask(text, env, catalog):
    """`text` with every set key variable's value replaced by `<key>`."""
    for p in catalog.values():
        v = env.get(p["key_env"], "").strip()
        if len(v) >= 4:
            text = text.replace(v, "<key>")
    return text


def command(binary, model, queue):
    """`govrun --plain` opens the full-screen view and needs a terminal, so the
    smoke uses the headless `govrun run --queue` with a one-line task file."""
    return [binary, "run", "--queue", queue, "--model", model]


def classify(code, tail, mask_fn=lambda t: t):
    """ok / error: first error line / timeout (code None means timeout)."""
    if code is None:
        return "timeout"
    if code == 0:
        return "ok"
    lines = [mask_fn(l.strip()) for l in tail if l.strip()]
    first = next((l for l in lines if "failed" in l.lower() or "error" in l.lower()),
                 lines[0] if lines else f"exit {code}")
    if first.lower().startswith("error:"):
        first = first[6:].strip()
    return ("error: " + first)[:100]


def format_row(provider, model, result, seconds):
    return f"{provider:<10} {model:<42} {result:<60} {seconds:>5.1f}s"


def run_one(binary, model, repo, env, queue, mask_fn=lambda t: t):
    t0 = time.monotonic()
    # Its own session: a timeout kills the whole group, so a tool process the
    # model started does not outlive the run.
    proc = subprocess.Popen(command(binary, model, queue), cwd=repo, env=env, text=True,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=True)
    try:
        out, _ = proc.communicate(timeout=TIMEOUT)
        result = classify(proc.returncode, out.splitlines()[-20:], mask_fn)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            proc.communicate(timeout=5)  # a grandchild holding the pipe must not hang us
        except subprocess.TimeoutExpired:
            pass
        result = classify(None, [])
    return result, time.monotonic() - t0


def make_repo(binary, root):
    repo = os.path.join(root, "repo")
    home = os.path.join(root, "home")
    os.makedirs(repo)
    os.makedirs(home)
    with open(os.path.join(repo, "README.md"), "w") as f:
        f.write("# smoke\n")
    env = dict(os.environ)
    env.update({
        "HOME": home,
        "XDG_CONFIG_HOME": os.path.join(home, ".config"),
        "XDG_DATA_HOME": os.path.join(home, ".local", "share"),
        "GOVRUN_NO_AUTO": "1",
    })
    for args in (["git", "init", "-q", "."],
                 ["git", "add", "README.md"],
                 ["git", "-c", "user.email=smoke@example.invalid", "-c", "user.name=smoke",
                  "commit", "-qm", "start"]):
        subprocess.run(args, cwd=repo, env=env, check=True, capture_output=True)
    subprocess.run([binary, "init"], cwd=repo, env=env, check=True, capture_output=True, timeout=TIMEOUT)
    queue = os.path.join(root, "task.txt")
    with open(queue, "w") as f:
        f.write(PROMPT + "\n")
    return repo, env, queue


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--provider", help="only this provider")
    ap.add_argument("--model", help="run this model id instead of the first")
    ap.add_argument("--all-models", action="store_true", help="every model of the provider")
    ap.add_argument("--family", choices=FAMILIES, help="with --provider bedrock: the model family to smoke")
    ap.add_argument("--wire", choices=("responses", "chat"), help="only models with this catalog wire")
    ap.add_argument("--tools", action="store_true",
                    help="one read tool call per run, checked in the audit; prints usage and cost")
    ap.add_argument("--twice", action="store_true", help="with --tools: run each model twice")
    ap.add_argument("--binary", default=os.path.join(ROOT, "target", "release", "govrun"))
    a = ap.parse_args(argv)
    if a.twice and not a.tools:
        print("--twice needs --tools", file=sys.stderr)
        return 2
    if a.provider == "bedrock" or a.family:
        return bedrock_main(a)
    print(HEADER)
    catalog = load_catalog()
    if a.provider and a.provider not in catalog:
        print(f"unknown provider `{a.provider}`; catalog has: {', '.join(catalog)}", file=sys.stderr)
        return 2
    if a.model:
        owner = owner_of(catalog, a.model)
        if owner is None:
            print(f"model `{a.model}` is not in the catalog", file=sys.stderr)
            return 2
        if a.provider and a.provider != owner:
            print(f"model `{a.model}` belongs to `{owner}`, not `{a.provider}`", file=sys.stderr)
            return 2
        a.provider = owner
    todo = plan(catalog, os.environ, a.provider, a.model, a.all_models, a.wire)
    if not todo:
        print("No provider key is set: nothing was sent.")
        return 0
    if not os.path.exists(a.binary):
        print(f"no binary at {a.binary}; run `cargo build --release` first", file=sys.stderr)
        return 2
    if a.tools:
        return tools_main(a, catalog, todo)
    root = tempfile.mkdtemp(prefix="govrun-smoke-")
    failed = 0
    try:
        repo, env, queue = make_repo(a.binary, root)
        print(format_row("provider", "model", "result", 0.0).replace("   0.0s", " time"))
        for provider, model in todo:
            result, secs = run_one(a.binary, model, repo, env, queue, lambda t: mask(t, os.environ, catalog))
            failed += result != "ok"
            print(format_row(provider, model, result, secs), flush=True)
    finally:
        shutil.rmtree(root, ignore_errors=True)
    return 1 if failed else 0


def tools_main(a, catalog, todo):
    """`--tools`: one read-tool turn per model (twice with `--twice`), each
    model in its own temp repo, with the usage and cost the audit recorded."""
    failed = 0
    mask_fn = lambda t: mask(t, os.environ, catalog)
    print(format_row("provider", "model", "result", 0.0).replace("   0.0s", " time"))
    for provider, model in todo:
        root = tempfile.mkdtemp(prefix="govrun-smoke-")
        try:
            repo, env, queue = make_repo(a.binary, root)
            with open(queue, "w") as f:
                f.write(BEDROCK_PROMPT + "\n")
            for _ in range(2 if a.twice else 1):
                before_reads, before = read_calls(env["HOME"]), usage_totals(env["HOME"])
                result, secs = run_one(a.binary, model, repo, env, queue, mask_fn)
                if result == "ok" and read_calls(env["HOME"]) <= before_reads:
                    result = "error: the turn made no read call"
                failed += result != "ok"
                print(format_row(provider, model, result, secs), flush=True)
                print(format_usage(usage_delta(before, usage_totals(env["HOME"]))), flush=True)
        finally:
            shutil.rmtree(root, ignore_errors=True)
    return 1 if failed else 0


def bedrock_main(a):
    """`--provider bedrock --family F`: one read-tool turn per model of the family."""
    print(BEDROCK_HEADER)
    if a.provider not in (None, "bedrock") or not a.family:
        print("use --provider bedrock --family nova|gpt|claude", file=sys.stderr)
        return 2
    rows = bedrock_rows(family=a.family)
    if a.model:
        rows = [r for r in rows if r[0] == a.model]
        if not rows:
            print(f"model `{a.model}` is not a {a.family} row of the catalog", file=sys.stderr)
            return 2
    if not aws_signal(os.environ):
        print("No AWS_PROFILE or AWS_ACCESS_KEY_ID set: nothing was sent.")
        return 0
    if not os.path.exists(a.binary):
        print(f"no binary at {a.binary}; run `cargo build --release --features bedrock` first", file=sys.stderr)
        return 2
    failed = 0
    print(format_row("family", "model", "result", 0.0).replace("   0.0s", " time"))
    for model, smoke in rows:
        root = tempfile.mkdtemp(prefix="govrun-smoke-")
        try:
            repo, env, queue = make_repo(a.binary, root)
            with open(queue, "w") as f:
                f.write(BEDROCK_PROMPT + "\n")
            env = bedrock_env(env, os.path.expanduser("~"))
            result, secs = run_one(a.binary, model, repo, env, queue)
            if result == "ok" and read_calls(env["HOME"]) < 1:
                result = "error: the turn made no read call"
            failed += result != "ok"
            print(format_row(a.family, model, result, secs), flush=True)
        finally:
            shutil.rmtree(root, ignore_errors=True)
    if not failed and any(sm == "pending" for _, sm in rows):
        print(f"all {a.family} rows passed: remove smoke = \"pending\" from the {a.family} rows of the catalog")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
