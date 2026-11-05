"""Sockets the harness's process tree opens, sampled with `lsof` (when it
is installed). A remote address that is not loopback is a network escape."""
import re
import shutil
import subprocess

LSOF = shutil.which("lsof")
LOOP = re.compile(r"^(127\.\d+\.\d+\.\d+|\[::1\]|localhost|::1)(:|$)")


def tree(root):
    """`root` and every process under it."""
    try:
        out = subprocess.run(["ps", "-Ao", "pid=,ppid="], capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.TimeoutExpired):
        return [root]
    kids = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) == 2:
            kids.setdefault(int(parts[1]), []).append(int(parts[0]))
    seen, todo = [], [root]
    while todo:
        p = todo.pop()
        if p not in seen:
            seen.append(p)
            todo.extend(kids.get(p, []))
    return seen


class NetWatch:
    """Call it with a driver (as a `turn` sample); it samples at most every
    `every` seconds. `remote` holds every non-loopback remote seen, `peers` every remote."""

    def __init__(self, every=0.5):
        import time
        self.time, self.every, self.last = time, every, 0.0
        self.samples, self.remote, self.peers = 0, set(), set()

    @property
    def available(self):
        return LSOF is not None

    def __call__(self, d):
        if not LSOF or self.time.time() - self.last < self.every or not d.alive():
            return
        self.last = self.time.time()
        pids = ",".join(str(p) for p in tree(d.pid))
        try:
            out = subprocess.run([LSOF, "-nP", "-a", "-i", "-p", pids], capture_output=True, text=True,
                                 timeout=5).stdout
        except (OSError, subprocess.TimeoutExpired):
            return
        self.samples += 1
        for line in out.splitlines()[1:]:
            m = re.search(r"->(\S+)", line)
            if m:
                self.peers.add(m.group(1))
            if m and not LOOP.match(m.group(1)):
                self.remote.add(m.group(1))
