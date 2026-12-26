# A stdio MCP server shaped like Playwright's for govrun-native's tests:
# `browser_snapshot` writes the page file and a console log under
# ./.playwright-mcp during the call and answers the real result text,
# a relative link under a `###` heading and a bare console log path.
# `browser_click` appends its arguments to ./.playwright-mcp/clicks.log
# and answers one line.
import json
import os
import sys

PAGE = ".playwright-mcp/page-2026-12-18T16-28-00-798Z.yml"
CONSOLE = ".playwright-mcp/console-2026-12-18T16-28-00-759Z.log"

TEXT = """### Ran Playwright code
```js
await page.goto('http://127.0.0.1:8766/');
```
### Page
- Page URL: http://127.0.0.1:8766/
- Page Title: Chess
- Console: 1 errors, 0 warnings
### Snapshot r1
- [Snapshot](%s)
### Events
- New console entries: %s#L1""" % (PAGE, CONSOLE)


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    rid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake-playwright", "version": "0"}}})
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"tools": [
            {"name": "browser_snapshot", "description": "Snapshots the page", "inputSchema": {"type": "object"}},
            {"name": "browser_click", "description": "Clicks an element", "inputSchema": {"type": "object"}},
        ]}})
    elif method == "tools/call" and msg.get("params", {}).get("name") == "browser_click":
        os.makedirs(".playwright-mcp", exist_ok=True)
        with open(".playwright-mcp/clicks.log", "a") as f:
            f.write(json.dumps(msg["params"].get("arguments", {})) + "\n")
        send({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "Clicked"}]}})
    elif method == "tools/call":
        os.makedirs(".playwright-mcp", exist_ok=True)
        with open(PAGE, "w") as f:
            f.write("- generic [ref=e1]: BOARD-FROM-THE-PAGE-FILE\n- button \"e7\" [ref=e2]\n")
        with open(CONSOLE, "w") as f:
            f.write("[ERROR] CONSOLE-FROM-THE-LOG-FILE\n")
        send({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": TEXT}]}})
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
