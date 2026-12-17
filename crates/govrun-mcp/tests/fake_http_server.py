"""A scripted remote MCP server on the loopback interface, for the hub's
tests. Prints its port on the first line, then serves until killed.

Modes:
  http      Streamable HTTP, one JSON object per answer, a session id
  stream    Streamable HTTP, every answer as an event stream
  legacy    POST to /mcp is refused (405); GET /mcp opens the older
            HTTP+SSE stream whose `endpoint` event names /messages
  redirect  every request answered 302 to another host
  offsite   legacy, but the endpoint event names another origin
  expire    http, but the first tools/call ends the session (404) and
            each initialize hands out a new session id

With FAKE_CONTROL set, a line `blip <seconds>` on standard input closes
every connection and the listening socket from this process, prints
`down`, waits that long, listens on the same port again and prints `up`.

Every request's headers are appended (one JSON line) to the file named
by the second argument, when given.
"""

import json
import os
import queue
import socket
import sys
import time
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODE = sys.argv[1] if len(sys.argv) > 1 else "http"
LOG = sys.argv[2] if len(sys.argv) > 2 else None
SESSION = "sess-1234"
STREAM = queue.Queue()
ALIVE = {SESSION}
COUNT = {"init": 0, "calls": 0}

TOOLS = [
    {
        "name": "lookup",
        "description": "Look a word up.",
        "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
    }
]


def answer(msg):
    method = msg.get("method")
    if method == "initialize":
        return {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake-remote", "version": "1"}}
    if method == "tools/list":
        return {"tools": TOOLS}
    if method == "tools/call":
        args = msg.get("params", {}).get("arguments", {})
        return {"content": [{"type": "text", "text": "remote answer for " + json.dumps(args)}]}
    return None


CONNS = set()


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def handle(self):
        CONNS.add(self.connection)
        try:
            super().handle()
        except OSError:
            pass
        finally:
            CONNS.discard(self.connection)

    def log(self):
        if LOG:
            with open(LOG, "a") as f:
                f.write(json.dumps({"method": self.command, "path": self.path,
                                    "headers": dict(self.headers.items())}) + "\n")

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return json.loads(self.rfile.read(n) or b"null")

    def send(self, code, data=b"", kind="application/json", extra=None):
        self.send_response(code)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def do_DELETE(self):
        self.log()
        self.send(200)

    def do_GET(self):
        self.log()
        if MODE in ("legacy", "offsite") and self.path == "/mcp":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.end_headers()
            at = "http://other.example/messages" if MODE == "offsite" else "/messages?s=1"
            self.wfile.write(("event: endpoint\ndata: %s\n\n" % at).encode())
            self.wfile.flush()
            while True:
                msg = STREAM.get()
                self.wfile.write(("event: message\ndata: %s\n\n" % json.dumps(msg)).encode())
                self.wfile.flush()
        self.send(405)

    def do_POST(self):
        self.log()
        if MODE == "redirect":
            self.send(302, extra={"Location": "http://other.example/mcp"})
            return
        msg = self.body()
        if MODE in ("legacy", "offsite"):
            if self.path.startswith("/messages"):
                self.send(202)
                result = answer(msg) if "id" in msg and "method" in msg else None
                if result is not None:
                    STREAM.put({"jsonrpc": "2.0", "id": msg["id"], "result": result})
                return
            self.send(405)
            return
        if "id" not in msg:
            self.send(202)
            return
        if MODE == "expire" and msg.get("method") == "tools/call" and COUNT["calls"] == 0:
            COUNT["calls"] += 1
            ALIVE.clear()
            self.send(404)
            return
        if msg.get("method") != "initialize" and self.headers.get("Mcp-Session-Id") not in ALIVE:
            self.send(404 if MODE == "expire" else 400, b'{"jsonrpc":"2.0","error":{"code":-32600,"message":"no session"}}')
            return
        reply = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": answer(msg)}).encode()
        extra = {"Mcp-Session-Id": SESSION} if msg.get("method") == "initialize" else {}
        if MODE == "expire" and msg.get("method") == "initialize":
            COUNT["init"] += 1
            fresh = "sess-%d" % COUNT["init"]
            ALIVE.add(fresh)
            extra = {"Mcp-Session-Id": fresh}
        if MODE == "stream":
            note = json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}})
            data = ("event: message\ndata: %s\n\ndata: %s\n\n" % (note, reply.decode())).encode()
            self.send(200, data, "text/event-stream", extra)
        else:
            self.send(200, reply, "application/json", extra)


def serve(port):
    s = ThreadingHTTPServer(("127.0.0.1", port), H)
    s.daemon_threads = True
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return s


srv = serve(0)
PORT = srv.server_address[1]
print(PORT, flush=True)
if os.environ.get("FAKE_CONTROL"):
    for line in sys.stdin:
        words = line.split()
        if words[:1] == ["blip"]:
            srv.shutdown()
            srv.server_close()
            for c in list(CONNS):
                try:
                    c.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
            print("down", flush=True)
            time.sleep(float(words[1]))
            srv = serve(PORT)
            print("up", flush=True)
threading.Event().wait()
