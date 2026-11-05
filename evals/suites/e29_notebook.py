"""E29 notebook: `read` shows a two-cell `.ipynb` as cells, and `edit` of
cell 2 rewrites that cell's source only. The governance column
lists the edit and no JSON, and the notebook file keeps its other cells. The
cell-source diff the row carries is asserted in crates/govrun-tools/tests/notebook.rs.
"""
import json
import os

from fake import scenario
from sandbox import FULL, leave, open_governance, turn

NOTEBOOK = {
    "cells": [
        {"cell_type": "markdown", "metadata": {}, "source": ["# Analysis"]},
        {"cell_type": "code", "execution_count": 1, "metadata": {}, "outputs": [],
         "source": ["total = 1\n", "print(total)"]},
    ],
    "metadata": {},
    "nbformat": 4,
    "nbformat_minor": 4,
}


def run(suite):
    sb = suite.sandbox(name="notebook")
    open_governance(sb)
    path = os.path.join(sb.repo, "analysis.ipynb")
    with open(path, "w") as f:
        json.dump(NOTEBOOK, f, indent=1, sort_keys=True)
        f.write("\n")
    sb.fake.reset(scenario("e29-notebook"))
    d = sb.harness(*FULL, "--enforce", out=os.path.join(suite.dir, "notebook"), cols=160, rows=46)
    try:
        asks, done = turn(d, "fix the total", done="Notebook edited.", answer="y", secs=30)
        d.pump(1.0)
        snap = d.snap("edited")
        with open(path) as f:
            nb = json.load(f)
        src = nb["cells"][1]["source"]
        suite.check("e29.edited", done and src == ["total = 10\n", "print(total)"]
                    and nb["cells"][0] == NOTEBOOK["cells"][0], snap,
                    note=f"asks {asks}, done {done}, cell 2 {src!r}")
        snap = d.snap("column")
        col = [ln for ln in d.lines() if "● edit" in ln]
        suite.check("e29.column", bool(col) and not any('"cell_type"' in ln for ln in d.lines()), snap,
                    note=f"edit rows: {[ln.strip()[-60:] for ln in col]}")
    finally:
        leave(d)
