"""E21 approve from anywhere: with `[remote]` on in the sandbox user's
config, a headless `govrun --enforce run --queue` sends the policy ask
(`rm -rf build`) to a fake ntfy server on loopback; the fake answers with
the Approve action's body, `allow <id>`, on the answers stream, and the
run goes on. The progress line, the audit's `ask_resolved` row
(`via: remote:ntfy`) and the receipt row say the answer came from the
phone. With `[remote]` off the fake sees no connection at all. Nothing
leaves the machine: the fake is the only server.
"""
import http.server
import json
import os
import re
import threading
import time

from fake import scenario


class Ntfy:
    """A stand-in for an ntfy server: records posts, answers each with the
    Approve action's body when `auto` is on, streams answers on
    `GET /answers/json`."""

    def __init__(self, auto=True):
        self.posts, self.connections, self.lines, self.auto = [], 0, [], auto
        self.lock = threading.Lock()
        ntfy = self

        class H(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def setup(self):
                super().setup()
                with ntfy.lock:
                    ntfy.connections += 1

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(n).decode("utf-8", "replace")
                actions = self.headers.get("Actions", "")
                with ntfy.lock:
                    ntfy.posts.append({"path": self.path, "body": body, "actions": actions,
                                       "title": self.headers.get("Title", "")})
                    m = re.search(r"body=allow ([a-z0-9]+)", actions)
                    if ntfy.auto and m:
                        ntfy.lines.append("allow " + m.group(1))
                data = b"{}"
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "application/x-ndjson")
                self.send_header("Connection", "close")
                self.end_headers()
                end, n = time.time() + 20, 0
                try:
                    self.wfile.write(b'{"id":"o1","event":"open"}\n')
                    self.wfile.flush()
                    while time.time() < end:
                        with ntfy.lock:
                            line = ntfy.lines.pop(0) if ntfy.lines else None
                        if line is None:
                            time.sleep(0.05)
                            continue
                        n += 1
                        msg = {"id": f"m{n}", "time": 0, "event": "message", "topic": "answers", "message": line}
                        self.wfile.write((json.dumps(msg) + "\n").encode())
                        self.wfile.flush()
                except OSError:
                    pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


def user_config_path(sb):
    """The sandbox user's config.toml as `govrun doctor` names it."""
    for line in sb.run("doctor").stdout.splitlines():
        if line.startswith("config: "):
            return line[len("config: "):].split(" (")[0].strip()
    return os.path.join(sb.data_dir(), "config.toml")


def write_remote(sb, ntfy, enabled):
    path = user_config_path(sb)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    old = open(path).read() if os.path.exists(path) else ""
    old = re.sub(r"\n?\[remote\][^\[]*", "", old)
    with open(path, "w") as f:
        f.write(old + "\n[remote]\n"
                f"enabled = {'true' if enabled else 'false'}\n"
                f'url = "{ntfy.url}/ask"\n'
                f'answers_url = "{ntfy.url}/answers"\n'
                "wait_secs = 20\n")


def queue_run(sb, name):
    tasks = os.path.join(sb.root, f"{name}.txt")
    with open(tasks, "w") as f:
        f.write("clean the build dir\n")
    os.makedirs(os.path.join(sb.repo, "build"), exist_ok=True)
    return sb.run("--enforce", "run", "--queue", tasks, timeout=60)


def audit_rows(sb):
    data = sb.data_dir()
    rows = []
    folder = os.path.join(data, "audit") if data else None
    if not folder or not os.path.isdir(folder):
        return rows
    for root, _, files in os.walk(folder):
        for name in files:
            if name.endswith(".jsonl"):
                with open(os.path.join(root, name)) as f:
                    for line in f:
                        try:
                            rows.append(json.loads(line))
                        except ValueError:
                            pass
    return rows


def run(suite):
    sb = suite.sandbox(turns=scenario("e5-ask"), name="remote")

    # Off: the ask is denied as before and the server sees nothing.
    off = Ntfy()
    try:
        write_remote(sb, off, enabled=False)
        r = queue_run(sb, "off")
        ev = suite.evidence("off/run.txt", f"exit {r.returncode}\n--- stderr\n{r.stderr}\n--- stdout\n{r.stdout}")
        suite.check("e21.off.no-connection", off.connections == 0 and "denied: nobody to answer" in r.stderr, ev,
                    note=f"{off.connections} connections")
    finally:
        off.stop()

    # On: the ask goes to the fake, which approves it.
    sb.fake.reset(scenario("e5-ask"))
    on = Ntfy()
    try:
        write_remote(sb, on, enabled=True)
        r = queue_run(sb, "on")
        ev = suite.evidence("on/run.txt", f"exit {r.returncode}\n--- stderr\n{r.stderr}\n--- stdout\n{r.stdout}\n"
                            f"--- posts\n{json.dumps(on.posts, indent=2)}")
        post = on.posts[0] if len(on.posts) == 1 else {}
        suite.check("e21.on.one-post", len(on.posts) == 1 and post.get("title") == "GovRun ask"
                    and post.get("actions", "").count("http, ") == 2
                    and post.get("body", "").startswith("bash · rm -rf build"), ev,
                    note=f"{len(on.posts)} posts")
        suite.check("e21.on.transcript-row", "allowed from phone (ntfy)" in r.stderr, ev)
        suite.check("e21.on.ran", not os.path.exists(os.path.join(sb.repo, "build")), ev,
                    note="the approved rm ran")
        suite.check("e21.on.receipt-row", "· from phone (ntfy)" in r.stdout, ev)
        via = [x["kind"].get("via") for x in audit_rows(sb)
               if isinstance(x.get("kind"), dict) and x["kind"].get("type") == "ask_resolved"]
        suite.check("e21.on.audit-via", "remote:ntfy" in via,
                    suite.evidence("on/via.json", via))
    finally:
        on.stop()
