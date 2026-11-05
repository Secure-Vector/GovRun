"""E27 patch: one `patch` call changes three files as one change. The
audit has one `patch` row naming every file and one allow verdict, the
governance column shows `patch · 3 files · ... allowed`, and one `/undo`
puts all three back (`undo patch · 3 files`). A second patch that touches
`.github/workflows/x.yml` asks once for the whole patch; denied, no file of
it changes.
"""
import os

from audit import audit_files, new_events, of
from fake import scenario
from sandbox import FILES, FULL, leave, open_governance, turn


def read(sb, rel):
    try:
        with open(os.path.join(sb.repo, rel)) as f:
            return f.read()
    except FileNotFoundError:
        return None


def run(suite):
    sb = suite.sandbox(name="patch")
    open_governance(sb)
    sb.fake.reset(scenario("e27-patch"))
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, "--enforce", out=os.path.join(suite.dir, "patch"), cols=160, rows=46)
    try:
        asks1, done1 = turn(d, "greet by name", done="Patched three files.", answer="n", secs=30)
        d.pump(1.0)
        snap = d.snap("patched")
        lines = d.lines()
        changed = (read(sb, "main.py") != FILES["main.py"] and read(sb, "README.md") != FILES["README.md"]
                   and read(sb, "notes.txt") == "greets by name now\n")
        suite.check("e27.applied", done1 and asks1 == 0 and changed, snap,
                    note=f"asks {asks1}, done {done1}, notes.txt {read(sb, 'notes.txt')!r}")
        col = [ln for ln in lines if "patch ·" in ln]
        suite.check("e27.column", any("files · allowed" in ln for ln in col), snap,
                    note=f"patch rows: {[ln.strip()[-100:] for ln in col]}")

        d.keys("/undo\r")
        d.until(lambda t: "undo patch · 3 files" in t, 10)
        snap = d.snap("undone")
        restored = (read(sb, "main.py") == FILES["main.py"] and read(sb, "README.md") == FILES["README.md"]
                    and read(sb, "notes.txt") is None)
        suite.check("e27.undo", restored and "undo patch · 3 files" in d.text(), snap,
                    note=f"main.py {read(sb, 'main.py')!r}, notes.txt {read(sb, 'notes.txt')!r}")

        asks2, done2 = turn(d, "add a workflow", done="Workflow step finished.", answer="n", secs=30)
        d.pump(1.0)
        snap = d.snap("asked")
        untouched = read(sb, "main.py") == FILES["main.py"] and read(sb, ".github/workflows/x.yml") is None
        suite.check("e27.ask-once", done2 and asks2 == 1 and untouched, snap,
                    note=f"asks {asks2}, done {done2}, main.py unchanged {untouched}")
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("patch/events.json", evs)
    rows = [e for e in of(evs, "tool_call") if e.get("tool") == "patch"]
    paths = [sorted(os.path.basename(p) for p in (e.get("paths") or [])) for e in rows]
    suite.check("e27.audit.row", len(rows) >= 1 and paths[0] == ["README.md", "main.py", "notes.txt"], snap,
                note=f"patch rows: {paths}")
    verdicts = [v.get("verdict") for v in of(evs, "verdict") if v.get("tool") == "patch"]
    suite.check("e27.audit.verdicts", verdicts.count("allow") == 1 and "ask" in verdicts, snap,
                note=f"patch verdicts: {verdicts}")
