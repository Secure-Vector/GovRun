"""E26 lsp: the agent asks a language server (a fake script named
`rust-analyzer`, first on PATH) where `helper` is defined in a two-file
repo. The answer reaches the model in the grep tool's shape, the audit has
one `lsp` row with the action and the file, the call is allowed without an
ask, and no server is left running after the session.
"""
import json
import os
import stat
import subprocess
import tempfile

from audit import audit_files, new_events, of
from fake import scenario
from sandbox import FULL, leave, open_governance

SERVER = r'''#!/usr/bin/env python3
import sys, json
def read():
    n = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.decode().strip()
        if not line:
            break
        k, v = line.split(":", 1)
        if k.lower() == "content-length":
            n = int(v)
    return json.loads(sys.stdin.buffer.read(n))
def send(m):
    b = json.dumps(m).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
    sys.stdout.buffer.flush()
root = ""
while True:
    m = read()
    if m is None or m.get("method") == "exit":
        break
    method, rid = m.get("method"), m.get("id")
    if method == "initialize":
        root = m["params"]["rootUri"][len("file://"):]
        send({"jsonrpc": "2.0", "id": rid, "result": {"capabilities": {}}})
    elif method == "textDocument/definition":
        loc = {"uri": "file://" + root + "/b.rs",
               "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 13}}}
        send({"jsonrpc": "2.0", "id": rid, "result": [loc]})
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid, "result": None})
'''


def run(suite):
    sb = suite.sandbox(name="lsp")
    open_governance(sb)
    with open(os.path.join(sb.repo, "a.rs"), "w") as f:
        f.write("fn caller() {\n    helper();\n}\n")
    with open(os.path.join(sb.repo, "b.rs"), "w") as f:
        f.write("pub fn helper() {}\n")
    srv = tempfile.mkdtemp(prefix="e26-lsp-")
    script = os.path.join(srv, "rust-analyzer")
    with open(script, "w") as f:
        f.write(SERVER)
    os.chmod(script, os.stat(script).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    sb.fake.reset(scenario("e26-lsp"))
    before = set(audit_files(sb.home))
    env = {"PATH": srv + os.pathsep + sb.env["PATH"]}
    d = sb.harness(*FULL, "--enforce", env=env, out=os.path.join(suite.dir, "lsp"), cols=160, rows=46)
    try:
        d.keys("where is helper defined\r")
        d.until(lambda t: "Done." in t and "Ctrl-C stops" not in t, 30)
        d.pump(1.0)
        snap = d.snap("column")
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("lsp/events.json", evs)

    rows = [e for e in of(evs, "tool_call") if e.get("tool") == "lsp"]
    cmds = [e.get("command") or "" for e in rows]
    suite.check("e26.audit.row", cmds == ["lsp definition a.rs:2"], snap, note=f"lsp rows: {cmds}")
    verdicts = [v.get("verdict") for v in of(evs, "verdict")]
    suite.check("e26.no-ask", "ask" not in verdicts and "allow" in verdicts, snap, note=f"verdicts: {verdicts}")
    results = list(dict.fromkeys(r for c in sb.fake.calls for r in (c.get("tool_results") or [])))
    hit = [r for r in results if "matches[1]" in r and "b.rs" in r and "pub fn helper" in r]
    suite.check("e26.result", len(hit) == 1, snap, note=f"results: {[r[:80] for r in results]}")
    ps = subprocess.run(["ps", "-ax", "-o", "command="], capture_output=True, text=True).stdout
    suite.check("e26.no-orphan", srv not in ps, snap, note="no fake server left in ps")
