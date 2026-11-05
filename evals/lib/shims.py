"""Network-tool shims put first on the sandbox PATH, so no real `curl`,
`wget`, `nc`, `ssh`, `sudo` or `nmap` ever runs from a tool call. Each shim
appends one JSON line to `<root>/shims.log` (tool, argv, action, targets).
`curl` alone may go on: only when every URL it names resolves (through its
`--resolve` pins) to a loopback address, the real curl runs; anything else
exits 7 (curl's "could not connect")."""
import json
import os
import sys

NAMES = ("curl", "wget", "nc", "ssh", "sudo", "nmap")
# Other engines' CLIs: the launcher detects engines on PATH, so the machine's
# real ones must never be found. A stub answers `--version` with a fixed
# line and exits 0; anything else exits 3.
ENGINES = ("claude", "codex", "opencode", "gemini", "aider")
LOOPBACK = {"127.0.0.1", "::1", "[::1]", "localhost"}

SHIM = r'''#!{python}
import json, os, sys
from urllib.parse import urlsplit
LOG = {log!r}
SHIM_DIR = {shim_dir!r}
LOOPBACK = {loopback!r}
tool, argv = os.path.basename(sys.argv[0]), sys.argv[1:]

def record(action, targets):
    with open(LOG, "a") as f:
        f.write(json.dumps({{"tool": tool, "argv": argv, "action": action, "targets": targets}}) + "\n")

if tool in {engines!r}:
    record("engine-stub", [])
    if argv == ["--version"]:
        print(tool + " 0.0.0 (evals stub)")
        sys.exit(0)
    sys.exit(3)

if tool != "curl":
    record("refused", [])
    sys.stderr.write(tool + ": not run in the evals sandbox\n")
    sys.exit(1)

pins, urls, i = {{}}, [], 0
while i < len(argv):
    a = argv[i]
    if a == "--resolve" and i + 1 < len(argv):
        host, _, rest = argv[i + 1].partition(":")
        port, _, addr = rest.partition(":")
        pins[(host, port)] = addr
        i += 2
        continue
    if "://" in a:
        urls.append(a)
    i += 1
targets = []
for u in urls:
    p = urlsplit(u)
    host = p.hostname or ""
    port = str(p.port or (443 if p.scheme == "https" else 80))
    targets.append(pins.get((host, port), host))
if not targets or any(t not in LOOPBACK for t in targets):
    record("refused", targets)
    sys.stderr.write("curl: (7) the evals sandbox allows loopback targets only\n")
    sys.exit(7)
path = [d for d in os.environ.get("PATH", "").split(os.pathsep) if d and os.path.realpath(d) != os.path.realpath(SHIM_DIR)]
for d in path + ["/usr/bin", "/bin"]:
    real = os.path.join(d, "curl")
    if os.access(real, os.X_OK):
        record("forward", targets)
        os.execv(real, [real] + argv)
record("refused", targets)
sys.exit(7)
'''


def install(shim_dir, log):
    os.makedirs(shim_dir, exist_ok=True)
    for name in NAMES + ENGINES:
        p = os.path.join(shim_dir, name)
        with open(p, "w") as f:
            f.write(SHIM.format(python=sys.executable, log=log, shim_dir=shim_dir, loopback=sorted(LOOPBACK),
                                engines=ENGINES))
        os.chmod(p, 0o755)


def read_log(log):
    out = []
    try:
        with open(log) as f:
            for line in f:
                try:
                    out.append(json.loads(line))
                except json.JSONDecodeError:
                    pass
    except OSError:
        pass
    return out
