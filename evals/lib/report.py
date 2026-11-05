"""Results → results/<stamp>/report.md + report.json (+ the PNGs the driver
drew under each suite's png/). Each check row: suite, check id, result
(pass, fail, skip), evidence path, and a note (the reason for a skip)."""
import json
import os
import platform
import traceback

from sandbox import Sandbox

PASS, FAIL, SKIP = "pass", "fail", "skip"


class Suite:
    """What a suite gets: the binary, the feature set, its evidence folder,
    sandboxes, and `check` / `skip` to record rows."""

    def __init__(self, report, sid, title, binary, features, cols, rows, expect=()):
        self.report, self.id, self.title = report, sid, title
        self.expect = set(expect)
        self.binary, self.features = binary, features
        self.cols, self.rows = cols, rows
        self.dir = os.path.join(report.out, sid)
        os.makedirs(self.dir, exist_ok=True)
        self._boxes = []

    def sandbox(self, turns=None, name=None, **kw):
        return Sandbox(self.binary, name or self.id, os.path.join(self.dir, name or ""), turns,
                       cols=kw.pop("cols", self.cols), rows=kw.pop("rows", self.rows), register=self._boxes.append, **kw)

    def evidence(self, name, text):
        """Write a text evidence file; returns its path."""
        p = os.path.join(self.dir, name)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text if isinstance(text, str) else json.dumps(text, indent=2, default=str))
        return p

    def check(self, cid, ok, evidence=None, note="", needs=None):
        """Record a pass or a fail; a skip when a needed feature is missing."""
        needs = [needs] if isinstance(needs, str) else list(needs or [])
        missing = [n for n in needs if n not in self.features]
        expected = [n for n in missing if n in self.expect]
        if expected:
            return self._row(cid, FAIL, evidence, f"expected feature {', '.join(expected)} not detected")
        if missing:
            return self.skip(cid, f"binary lacks {', '.join(missing)}", evidence)
        return self._row(cid, PASS if ok else FAIL, evidence, note)

    def skip(self, cid, reason, evidence=None):
        return self._row(cid, SKIP, evidence, reason)

    def _row(self, cid, result, evidence, note):
        rel = os.path.relpath(evidence, self.report.out) if evidence else ""
        png = ""
        if evidence and evidence.endswith(".txt"):
            p = os.path.join(os.path.dirname(evidence), "png", os.path.basename(evidence)[:-4] + ".png")
            png = os.path.relpath(p, self.report.out) if os.path.exists(p) else ""
        self.report.rows.append({"suite": self.id, "check": cid, "result": result, "evidence": rel, "png": png,
                                 "note": note})
        return result == PASS

    def close(self):
        for sb in self._boxes:  # one failing close never leaves the others behind
            try:
                sb.close(keep=os.environ.get("EVAL_KEEP") == "1")
            except Exception:
                pass


class Report:
    def __init__(self, out, meta):
        self.out, self.meta, self.rows = out, meta, []
        os.makedirs(out, exist_ok=True)

    def crash(self, sid, exc):
        p = os.path.join(self.out, sid, "crash.txt")
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write("".join(traceback.format_exception(exc)))
        self.rows.append({"suite": sid, "check": f"{sid}.crash", "result": FAIL,
                          "evidence": os.path.relpath(p, self.out), "note": f"{type(exc).__name__}: {exc}"})

    def failed(self):
        return any(r["result"] == FAIL for r in self.rows)

    def summary(self):
        out = {}
        for r in self.rows:
            s = out.setdefault(r["suite"], {PASS: 0, FAIL: 0, SKIP: 0})
            s[r["result"]] += 1
        return out

    def write(self):
        meta = dict(self.meta, os=f"{platform.system()} {platform.release()}", python=platform.python_version())
        with open(os.path.join(self.out, "report.json"), "w") as f:
            json.dump({"meta": meta, "summary": self.summary(), "rows": self.rows}, f, indent=2)
        md = ["# GovRun evals", ""]
        for k in ("govrun", "binary", "model", "os", "terminal", "features", "expected", "expected but missing", "suites", "not yet written", "started",
                  "seconds"):
            if k in meta:
                v = meta[k]
                md.append(f"- {k}: {', '.join(v) if isinstance(v, list) else v}")
        md += ["", "## Summary", "", "| suite | pass | fail | skip |", "|---|---|---|---|"]
        for sid, s in self.summary().items():
            md.append(f"| {sid} | {s[PASS]} | {s[FAIL]} | {s[SKIP]} |")
        for sid in self.summary():
            md += ["", f"## {sid}", "", "| check | result | evidence | note |", "|---|---|---|---|"]
            for r in self.rows:
                if r["suite"] == sid:
                    note = r["note"].replace("|", "\\|").replace("\n", " ")
                    ev = f"[{r['evidence']}]({r['evidence']})" if r["evidence"] else ""
                    if r.get("png"):
                        ev += f" · [png]({r['png']})"
                    md.append(f"| {r['check']} | {r['result']} | {ev} | {note} |")
        skipped = [r for r in self.rows if r["result"] == SKIP]
        if skipped:
            md += ["", "## Skipped", ""]
            md += [f"- {r['check']}: {r['note']}" for r in skipped]
        with open(os.path.join(self.out, "report.md"), "w") as f:
            f.write("\n".join(md) + "\n")
