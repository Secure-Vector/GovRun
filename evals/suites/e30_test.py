"""E30 test: the `test` tool runs the project's test command (here the
detected `pytest -q`) judged as the bash command it is, and the model gets
the counts and the one failing test with its file and line, not the log.
The audit has one `test` row with the command, the governance column shows
`test · ... allowed`, and `/receipt` carries the figure (`tests 1 passed ·
1 failed · exit 1`).
"""
import os
import sys

from audit import audit_files, new_events, of
from fake import scenario
from sandbox import FULL, leave, open_governance, turn

TESTS = (
    "def add(a, b):\n    return a + b\n\n\n"
    "def test_add():\n    assert add(1, 2) == 3\n\n\n"
    "def test_sub():\n    assert add(5, 3) == 1\n"
)


def run(suite):
    sb = suite.sandbox(name="test")
    open_governance(sb)
    with open(os.path.join(sb.repo, "pyproject.toml"), "w") as f:
        f.write("[project]\nname = \"sample\"\nversion = \"0.0.0\"\n")
    os.makedirs(os.path.join(sb.repo, "tests"), exist_ok=True)
    with open(os.path.join(sb.repo, "tests", "test_math.py"), "w") as f:
        f.write(TESTS)
    # The sandbox HOME hides the pyenv shims: `pytest` on PATH runs the
    # runner's own interpreter.
    shim = os.path.join(sb.bin_dir, "pytest")
    with open(shim, "w") as f:
        f.write(f'#!/bin/sh\nexec "{sys.executable}" -m pytest "$@"\n')
    os.chmod(shim, 0o755)
    sb.fake.reset(scenario("e30-test"))
    before = set(audit_files(sb.home))
    d = sb.harness(*FULL, "--enforce", out=os.path.join(suite.dir, "test"), cols=160, rows=46)
    try:
        asks, done = turn(d, "run the tests", done="Tests ran.", answer="y", secs=40)
        d.pump(1.0)
        snap = d.snap("ran")
        lines = d.lines()
        col = [ln for ln in lines if "test ·" in ln]
        suite.check("e30.column", done and any("allowed" in ln for ln in col), snap,
                    note=f"asks {asks}, done {done}, rows: {[ln.strip()[-90:] for ln in col]}")
        d.keys("/receipt\r")
        d.until(lambda t: "tests 1 passed" in t, 10)
        d.pump(0.5)
        snap = d.snap("receipt")
        suite.check("e30.receipt", "tests 1 passed · 1 failed · exit 1" in d.text(), snap,
                    note="the receipt names the last test figure")
    finally:
        leave(d)
    evs = new_events(sb.home, before)
    suite.evidence("test/events.json", evs)
    rows = [e for e in of(evs, "tool_call") if e.get("tool") == "test"]
    suite.check("e30.audit.row", len(rows) == 1 and (rows[0].get("command") or "").startswith("pytest -q"), snap,
                note=f"test rows: {[e.get('command') for e in rows]}")
    results = list(dict.fromkeys(r for c in sb.fake.calls for r in (c.get("tool_results") or [])))
    got = [r for r in results if "failed: 1" in r]
    ok = (len(got) == 1 and "tests/test_math.py,10," in got[0] and "tests/test_math.py::test_sub" in got[0]
          and "test_add" not in got[0].replace("tests/test_math.py::test_sub", ""))
    suite.check("e30.result", ok, snap, note=f"results: {[r[:200] for r in got]}")
