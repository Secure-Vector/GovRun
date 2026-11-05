"""E24 images in, governed: `@image` attaches a png from the repository
(the chip shows its size and tokens above the input), the fake vision
model receives exactly one image block with the message, and the audit
has the `image` row (source `user`, path, bytes, sha256, never the
bytes). Then the agent reads a png from the repository: the fake gets the
image after the fenced result, the audit row says source `agent`, and the
launcher's governance column marks the read row `img`.
"""
import base64
import hashlib
import os

from audit import audit_files, new_events, of
from sandbox import FULL, leave, open_governance

# A 2x2 png.
PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==")


def write_png(sb, name):
    path = os.path.join(sb.repo, name)
    with open(path, "wb") as f:
        f.write(PNG)
    return path


def attach(suite, sb):
    write_png(sb, "shot.png")
    sb.fake.reset([{"text": "A red square."}])
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, out=os.path.join(suite.dir, "attach"), cols=160, rows=46)
    try:
        d.keys("@image shot.png\r")
        chip = d.until("shot.png · 73 B", 8)
        snap = d.snap("chip")
        lines = d.lines()
        d.keys("what is in this picture\r")
        d.until("A red square.", 12)
        d.pump(1.0)
        after = d.snap("after")
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("attach/events.json", evs)
    suite.check("e24.attach.chip", chip and any("▣ shot.png · 73 B · ~1 tok" in ln or "[img] shot.png · 73 B" in ln
                                                for ln in lines), snap, note="the chip above the input")
    calls = [c for c in sb.fake.calls if c.get("images") is not None]
    imgs = [i for c in calls for i in c["images"]]
    suite.check("e24.attach.one-block", len(imgs) == 1 and imgs[0]["media_type"] == "image/png"
                and imgs[0]["bytes"] == len(PNG), after, note=f"image blocks seen: {imgs}")
    rows = of(evs, "image")
    want = {"source": "user", "path": "shot.png", "bytes": len(PNG),
            "sha256": hashlib.sha256(PNG).hexdigest(), "media_type": "image/png"}
    suite.check("e24.attach.audited", len(rows) == 1 and all(rows[0].get(k) == v for k, v in want.items())
                and "data" not in rows[0], after, note=f"image rows: {rows}")


def agent_read(suite, sb):
    write_png(sb, "screen.png")
    open_governance(sb)
    sb.fake.reset([{"text": "Reading.", "tools": [{"name": "read", "input": {"path": "screen.png"}}]},
                   {"text": "It is a red square."}])
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, out=os.path.join(suite.dir, "read"), cols=160, rows=46)
    try:
        d.keys("look at screen.png\r")
        d.until("It is a red square.", 12)
        d.pump(1.0)
        snap = d.snap("column")
        lines = d.lines()
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("read/events.json", evs)
    second = sb.fake.calls[1] if len(sb.fake.calls) > 1 else {}
    imgs = second.get("images") or []
    fenced = any("image from the repository" in t for t in second.get("tool_results") or [])
    suite.check("e24.read.sent-fenced", len(imgs) == 1 and fenced, snap,
                note=f"images {imgs}, fenced {fenced}")
    rows = of(evs, "image")
    suite.check("e24.read.audited", len(rows) == 1 and rows[0].get("source") == "agent"
                and rows[0].get("path") == "screen.png", snap, note=f"image rows: {rows}")
    # The path may be cut (`…een.png`); the row is the read's.
    col = [ln for ln in lines if "read ·" in ln and "png" in ln]
    suite.check("e24.read.column-img", any(" img" in ln or "[img]" in ln for ln in col), snap,
                note=f"read rows: {[ln.strip()[-80:] for ln in col]}")


def run(suite):
    sb = suite.sandbox(name="images")
    attach(suite, sb)
    agent_read(suite, sb)
