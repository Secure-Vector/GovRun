#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.md from `cargo metadata` and npm/package.json.

Usage:
  python3 scripts/third_party_notices.py          # (re)write the file
  python3 scripts/third_party_notices.py --check  # exit 1 when it is stale
  python3 scripts/third_party_notices.py --flag   # exit 1 on a licence outside the allowed set

The output is sorted and carries no dates, so a re-run with the same
Cargo.lock produces no diff. `cargo metadata` is run without a platform
filter, so every target's dependencies are listed whatever the host.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD-PARTY-NOTICES.md"

# Dependencies outside ALLOWED that were reviewed and signed off
# (name, licence). Anything else outside ALLOWED fails `--flag`.
ALLOWED_EXCEPTIONS = {
    # Mozilla's root certificate list, via rustls; reviewed.
    ("webpki-roots", "CDLA-Permissive-2.0"),
    # The Rust bindings to whisper.cpp for /voice (public-domain
    # dedication); the speech engine behind /voice.
    ("whisper-rs", "Unlicense"),
    ("whisper-rs-sys", "Unlicense"),
}

# Code and model weights that are not a crate: compiled in, or downloaded
# on the user's yes. (name, licence, copyright, source, how GovRun uses it)
OTHER = [
    (
        "whisper.cpp and ggml", "MIT", "Copyright (c) 2023-2024 The ggml authors",
        "https://github.com/ggml-org/whisper.cpp",
        "the speech engine for /voice, compiled in through whisper-rs-sys",
    ),
    (
        "OpenAI Whisper base.en model weights", "MIT", "Copyright (c) 2022 OpenAI",
        "https://github.com/openai/whisper",
        "downloaded only after the user's yes, converted to whisper.cpp's format "
        "from OpenAI's official checkpoint; not shipped in the binary",
    ),
]

# Licence identifiers accepted without review; anything else is flagged.
ALLOWED = {
    "MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause",
    "ISC", "Zlib", "Unicode-3.0", "Unicode-DFS-2016", "MPL-2.0",
}


def cargo_packages():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--all-features"],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    meta = json.loads(out)
    members = set(meta["workspace_members"])
    rows = []
    for p in meta["packages"]:
        if p["id"] in members:
            continue
        licence = p.get("license") or ("see " + p["license_file"] if p.get("license_file") else "unknown")
        source = p.get("repository") or f"https://crates.io/crates/{p['name']}/{p['version']}"
        rows.append((p["name"], p["version"], " ".join(licence.split()), source))
    return sorted(set(rows))


def _licence_name(entry):
    """One npm licence entry: a string, or an object with a `type`."""
    if isinstance(entry, str):
        return entry.strip() or None
    if isinstance(entry, dict) and isinstance(entry.get("type"), str):
        return entry["type"].strip() or None
    return None


def npm_licence(meta, default):
    """The licence of an npm package.json: the `license` string, the
    object form `{"type": ..., "url": ...}`, or the legacy `licenses`
    array (its entries joined with OR). `default` when none is usable."""
    name = _licence_name(meta.get("license"))
    if name:
        return name
    legacy = meta.get("licenses")
    if isinstance(legacy, (str, dict)):
        legacy = [legacy]
    if isinstance(legacy, list):
        names = [n for n in map(_licence_name, legacy) if n]
        if len(names) == 1:
            return names[0]
        if names:
            return " OR ".join(f"({n})" if " " in n else n for n in names)
    return default


def npm_packages():
    pkg = json.loads((ROOT / "npm" / "package.json").read_text())
    rows = []
    for field in ("dependencies", "optionalDependencies"):
        for name, version in sorted(pkg.get(field, {}).items()):
            meta = ROOT / "npm" / "node_modules" / name / "package.json"
            licence = "see the package"
            if meta.is_file():
                licence = npm_licence(json.loads(meta.read_text()), licence)
            rows.append((name, version, licence, f"https://www.npmjs.com/package/{name}"))
    return rows


def _tokens(expr):
    return re.findall(r"\(|\)|[^\s()]+", expr.replace("/", " OR "))


def allowed(expr):
    """True when the SPDX expression is satisfiable from ALLOWED alone:
    OR needs one allowed side, AND needs both, brackets group. Anything
    that does not parse is not allowed (so it gets flagged)."""
    toks = _tokens(expr)
    pos = 0

    def peek():
        return toks[pos] if pos < len(toks) else None

    def take():
        nonlocal pos
        pos += 1
        return toks[pos - 1]

    def or_expr():
        value = and_expr()
        while peek() == "OR":
            take()
            value = and_expr() or value
        return value

    def and_expr():
        value = atom()
        while peek() == "AND":
            take()
            value = atom() and value
        return value

    def atom():
        tok = take() if peek() is not None else None
        if tok == "(":
            value = or_expr()
            if take() != ")":
                raise ValueError("unbalanced bracket")
            return value
        if tok is None or tok in ("AND", "OR", "WITH", ")"):
            raise ValueError(f"unexpected {tok!r}")
        if peek() == "WITH":
            take()
            return f"{tok} WITH {take()}" in ALLOWED
        return tok in ALLOWED

    try:
        value = or_expr()
        return value and pos == len(toks)
    except (ValueError, IndexError):
        return False


def render(cargo, npm):
    lines = [
        "# Third-party notices",
        "",
        "GovRun by SecureVector is built on the open-source packages below. Each",
        "remains under its own licence, as listed. This file is generated by",
        "`scripts/third_party_notices.py`; do not edit it by hand.",
        "",
        f"## Rust crates ({len(cargo)})",
        "",
        "| name | version | licence | source |",
        "|---|---|---|---|",
    ]
    for name, version, licence, source in cargo:
        lines.append(f"| {name} | {version} | {licence.replace('|', '/')} | {source} |")
    lines += ["", "## Other code and model weights", ""]
    lines += ["| name | licence | copyright | source | use |", "|---|---|---|---|---|"]
    for name, licence, holder, source, use in OTHER:
        lines.append(f"| {name} | {licence} | {holder} | {source} | {use} |")
    lines += ["", "## npm wrapper", ""]
    if npm:
        lines += ["| name | version | licence | source |", "|---|---|---|---|"]
        for name, version, licence, source in npm:
            lines.append(f"| {name} | {version} | {licence} | {source} |")
    else:
        lines.append("The npm wrapper (`npm/`) has no runtime dependencies.")
    return "\n".join(lines) + "\n"


def main(argv):
    cargo, npm = cargo_packages(), npm_packages()
    text = render(cargo, npm)
    if "--flag" in argv:
        bad = 0
        for name, version, licence, _ in cargo + npm:
            if allowed(licence):
                continue
            if (name, licence) in ALLOWED_EXCEPTIONS:
                print(f"{name} {version}: {licence} (signed-off exception)")
            else:
                print(f"{name} {version}: {licence} NOT ALLOWED")
                bad += 1
        return 1 if bad else 0
    if "--check" in argv:
        current = OUT.read_text() if OUT.is_file() else ""
        if current != text:
            print("THIRD-PARTY-NOTICES.md is stale: run python3 scripts/third_party_notices.py")
            return 1
        print("THIRD-PARTY-NOTICES.md is current")
        return 0
    OUT.write_text(text)
    print(f"wrote {OUT.name}: {len(cargo)} crates, {len(npm)} npm packages")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
