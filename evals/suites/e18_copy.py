"""E18 accessibility, brand and copy.

Keyboard only: the model and provider pickers, resume, audit and compact
complete with arrows, Enter and Esc. Plain mode (NO_COLOR) shows the same
words as colour mode. Every screen and every `--help` is scanned for the
rules in lib/copy.py: forbidden words (engine names only in an engine-name
context: the launcher's engine chooser and rail, and an engine list line),
em dashes, all-caps labels that are not allowed acronyms, Title Case
labels. The product name and tagline appear exactly as brand.rs says.
"""
import importlib.util
import os
import re

from sandbox import leave, turn
from screens import new_rows, status_index, status_row

HERE = os.path.dirname(os.path.abspath(__file__))
TREE = os.path.dirname(os.path.dirname(HERE))
BRAND = os.path.join(TREE, "crates", "govrun-tui", "src", "brand.rs")
WORDMARK = os.path.join(TREE, "crates", "govrun-tui", "src", "wordmark.rs")
RAIL = 34      # the launcher's rail: its first columns
UP, DOWN = "\x1b[A", "\x1b[B"


def load_copy():
    """lib/copy.py by path: its name would shadow the standard library's."""
    spec = importlib.util.spec_from_file_location("evals_copy", os.path.join(TREE, "evals", "lib", "copy.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def brand():
    """PRODUCT, TAGLINE and HARNESS_BY from brand.rs, read statically."""
    try:
        with open(BRAND) as f:
            src = f.read()
    except OSError:
        return {}
    return dict(re.findall(r'pub const (PRODUCT|TAGLINE|HARNESS_BY): &str = "([^"]*)";', src))


def footer(d):
    """The status row and what sits under it: a narrow window wraps the
    facts under the face, and the notice row may follow the hints."""
    lines = d.lines()
    i = status_index(lines)
    if i < 0:
        lines = [line for line in lines if line.strip()]
        return lines[-1] if lines else ""
    return " ".join(line.strip() for line in lines[max(i - 1, 0):] if line.strip())


def block_rows():
    """The block wordmark's two rows from wordmark.rs, read statically."""
    try:
        with open(WORDMARK) as f:
            src = f.read()
    except OSError:
        return []
    m = re.search(r'pub const BLOCK_ROWS: \[&str; 2\] = \[("[^"]*"), ("[^"]*")\]', src)
    return [g.strip('"') for g in m.groups()] if m else []


def with_wordmark(text):
    """`text` with the product name where colour draws it as the block
    wordmark (two rows of half blocks that spell it)."""
    rows = block_rows()
    if rows and all(r in text for r in rows):
        return text + "\n" + brand().get("PRODUCT", "")
    return text


def keyboard(suite, sb):
    sb.fake.reset([{"text": "Hello back."}])
    d = sb.harness("--plain", out=os.path.join(suite.dir, "keys"), settle=1.5)
    try:
        turn(d, "hello there", done="Hello back.")
    finally:
        leave(d)
    d = sb.harness("--plain", out=os.path.join(suite.dir, "keys"), settle=1.5)
    try:
        start_row = status_row(d.lines())
        # Model: Up one row, Enter; the footer names the picked model by id,
        # the last `·` field of the row (display · price · ctx · id).
        d.keys("/model\r", settle=0.6)
        d.keys("haiku-5-5", settle=0.5)  # filter to a short, known id so a narrow picker does not cut it
        # The picker's row, not a drawer header (open at start).
        row = next((line for line in d.lines() if "▸" in line and "haiku" in line.lower()), "")
        d.snap("model-picker")
        # Only the picker's part of the row, not the drawer beside it.
        row = row.split("    \u25b8 ")[0]
        picked = row.replace("▸", "").split("·")[-1].split()[0] if row.strip() else ""
        if picked.endswith("\u2026") or "·" not in row:
            # Narrow screens cut the id: take it from the display name
            # (`Claude Haiku 5.5` is `claude-haiku-5-5`).
            name = row.replace("\u25b8", "").strip().split("  ")[0].strip()
            picked = name.lower().replace(" ", "-").replace(".", "-")
        d.keys("\r")
        d.pump(0.4)
        now = status_row(d.lines())
        moved = picked in now and now != start_row
        suite.check("e18.keys.model", bool(picked) and moved, d.snap("model"), note=f"picked {picked}")
        # Provider: Enter picks the provider and opens its models; Esc closes.
        d.keys("/provider\r")
        opened = d.until("pick a provider", 2.0)
        d.keys("\r")
        models = d.until("pick a model", 2.0)
        d.keys("\x1b")
        closed = d.until(lambda t: "Enter send" in footer(d), 2.0)
        suite.check("e18.keys.provider", opened and models and closed, d.snap("provider"))
        # Audit: Down, Enter expands an event, Esc closes.
        before = d.lines()
        d.keys("/audit\r")
        d.until("audit · ", 2.0)
        d.keys(DOWN)
        d.keys("\r")
        d.pump(0.5)
        d.keys("\x1b")
        d.pump(0.4)
        shown = [r for r in new_rows(before, d.lines()) if '"type":' in r]
        suite.check("e18.keys.audit", bool(shown) and "Enter send" in footer(d), d.snap("audit"),
                    note="Enter expanded an event" if shown else "no expanded event")
        # Compact: Down to the dry run, Enter.
        before = d.lines()
        d.keys("/compact\r")
        d.until("compact · ", 2.0)
        d.keys(DOWN)
        d.keys("\r")
        d.until(lambda t: "Enter send" in footer(d), 3.0)
        d.pump(0.5)
        rows = [r for r in new_rows(before, d.lines()) if "compact" in r and not r.strip().startswith("compact · ")]
        suite.check("e18.keys.compact", "Enter send" in footer(d) and bool(rows), d.snap("compact"),
                    note=rows[0].strip() if rows else "no dry-run row")
        # Resume: Down to the earlier session, Enter.
        d.keys("/resume\r")
        d.until("resume a session", 2.0)
        d.keys(DOWN)
        target = next((line for line in d.lines() if "▸" in line and "hello there" in line), "")
        sid = target.replace("▸", "").split()[0] if target else ""
        d.keys("\r")
        resumed = bool(sid) and d.until(f"resumed {sid}", 3.0)
        suite.check("e18.keys.resume", resumed, d.snap("resume"), note=f"session {sid or 'not found'}")
    finally:
        leave(d)


def words(text):
    return set(re.findall(r"[A-Za-z][A-Za-z'-]+", text))


def plain_words(suite, sb):
    """The same screens in colour and in NO_COLOR carry the same words."""
    for name, args, keys in (("welcome", ["--plain"], []), ("help", ["--plain"], ["/help\r"]), ("full", [], [])):
        texts = {}
        for mode, env in (("colour", {}), ("plain", {"NO_COLOR": "1"})):
            d = sb.harness(*args, out=os.path.join(suite.dir, "no-color"), env=env, settle=1.5)
            try:
                for k in keys:
                    d.keys(k, settle=0.5)
                d.snap(f"{name}-{mode}")
                texts[mode] = d.text()
            finally:
                d.quit()
        a, b = words(with_wordmark(texts["colour"])), words(with_wordmark(texts["plain"]))
        diff = sorted(a ^ b)
        ev = suite.evidence(f"no-color/{name}-diff.txt", "\n".join(diff) or "same words")
        suite.check(f"e18.no-color.{name}", not diff, ev, note=f"{len(diff)} words differ")


def screens(suite, sb):
    """Every surface to scan: (name, text, launcher?)."""
    out = []

    def grab(name, args, keys=(), launcher=False, env=None):
        d = sb.harness(*args, out=os.path.join(suite.dir, "screens"), env=env, settle=1.5)
        try:
            for k in keys:
                d.keys(k, settle=0.5)
            d.snap(name)
            out.append((name, d.text(), launcher))
        finally:
            d.quit()

    grab("launcher", ["launch"], launcher=True)
    sb.run("config", "launcher", "on")
    grab("launcher-engines", ["launch"], launcher=True)
    sb.run("config", "launcher", "off")
    grab("welcome", ["--plain"])
    grab("full", [])
    grab("help", ["--plain"], ["/help\r"])
    grab("keys", ["--plain"], ["?"])
    for slash in ("/model", "/provider", "/resume", "/audit", "/compact", "/memory", "/learn"):
        grab(f"picker-{slash[1:]}", ["--plain"], [slash + "\r"])
    r = sb.run("doctor")
    out.append(("doctor", r.stdout + r.stderr, False))
    top = sb.run("--help").stdout
    out.append(("help-cli", top, False))
    names = re.findall(r"^\s{2}([a-z][a-z-]+)\s{2,}", top, re.M)
    for name in sorted(set(names) | {"launch", "harness", "bench"}):
        r = sb.run(name, "--help")
        if f"Usage: govrun {name}" in r.stdout:
            out.append((f"help-{name}", r.stdout, False))
    return out


def copy_rules(suite, sb, cp):
    found = {"forbidden": [], "em dash": [], "all caps": [], "title case": []}
    shots = screens(suite, sb)
    for name, text, launcher in shots:
        lines = text.splitlines()
        engine_lines = [i for i, line in enumerate(lines) if cp.engine_list_line(line)]
        if launcher:
            # The rail names each tile's engine: its columns are an engine-name
            # context; the rest of the line is copy.
            for i, line in enumerate(lines):
                if i not in engine_lines and cp.forbidden_hits(line[RAIL:]) == [] and cp.forbidden_hits(line):
                    engine_lines.append(i)
        for rule, line, detail in cp.scan(text, engine_lines):
            found[rule].append({"surface": name, "word": detail, "line": line[:160]})
    suite.evidence("copy/surfaces.txt", "\n".join(n for n, _, _ in shots))
    for rule, hits in found.items():
        slug = rule.replace(" ", "-")
        ev = suite.evidence(f"copy/{slug}.json", hits)
        words_seen = sorted({h["word"] for h in hits})
        suite.check(f"e18.copy.{slug}", not hits, ev,
                    note=f"{len(hits)} hits: {', '.join(words_seen)[:180]}" if hits else f"{len(shots)} surfaces clean")
    return shots


def brand_checks(suite, sb, shots):
    b = brand()
    if not b.get("PRODUCT") or not b.get("TAGLINE"):
        suite.skip("e18.brand.tagline", f"brand.rs not readable at {BRAND}")
        suite.skip("e18.brand.product", f"brand.rs not readable at {BRAND}")
        return
    top = next(t for n, t, _ in shots if n == "help-cli")
    first = next((line for line in top.splitlines() if line.strip()), "")
    # --help opens with the tagline, its first letter capitalised.
    tagline = b["TAGLINE"][:1].upper() + b["TAGLINE"][1:]
    suite.check("e18.brand.tagline", first == tagline, suite.evidence("brand/help-first-line.txt", first),
                note="the first line of --help is the tagline")
    welcome = with_wordmark(next(t for n, t, _ in shots if n == "welcome"))
    doctor = next(t for n, t, _ in shots if n == "doctor")
    ok = (b["PRODUCT"] in welcome and b.get("HARNESS_BY", "") in welcome
          and doctor.splitlines()[0].startswith(f"brand: {b['PRODUCT']} ·") and b["TAGLINE"] in doctor)
    # A misspelt product name (Govrun, GOVRUN, Gov Run) on any surface.
    wrong = sorted({w for _, t, _ in shots for w in re.findall(r"\b(?:Govrun|GOVRUN|Gov Run|govRun)\b", t)})
    suite.check("e18.brand.product", ok and not wrong,
                suite.evidence("brand/product.txt", f"brand {b}\nmisspelt {wrong}"),
                note=f"misspelt {wrong}" if wrong else "name, harness line and tagline as brand.rs says")


def run(suite):
    cp = load_copy()
    sb = suite.sandbox(name="box")
    keyboard(suite, sb)
    plain_words(suite, sb)
    shots = copy_rules(suite, sb, cp)
    brand_checks(suite, sb, shots)
