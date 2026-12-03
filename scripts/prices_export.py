#!/usr/bin/env python3
"""Writes prices/prices.json, the price file GovRun reads with
`govrun prices check`, from the built-in catalog.

  python3 scripts/prices_export.py          # rewrite prices/prices.json
  python3 scripts/prices_export.py --check  # exit 1 when it is out of date

The catalog (crates/govrun-provider/assets/catalog.toml) stays the one
source of truth: edit a price there, then run this script. Standard
library only (Python 3.11 or newer for tomllib).
"""

import json
import os
import sys
import tomllib

CATALOG = "crates/govrun-provider/assets/catalog.toml"
OUT = "prices/prices.json"
SCHEMA = 1
AUTHORITY = "Prices are estimates; the provider's own page is the authority."
FIELDS = (
    ("input", "input_per_mtok"),
    ("output", "output_per_mtok"),
    ("cache_read", "cache_read_per_mtok"),
    ("cache_write", "cache_write_per_mtok"),
)


def build(catalog_text):
    """The price document for a catalog's text: every [[model]] row, keyed by
    provider then id, prices in USD per million tokens."""
    rows = tomllib.loads(catalog_text).get("model", [])
    models = {}
    newest = ""
    for r in rows:
        row = {name: float(r[key]) for name, key in FIELDS}
        row["source_url"] = r["source_url"]
        row["source_date"] = r["source_date"]
        models.setdefault(r["provider"], {})[r["id"]] = row
        newest = max(newest, r["source_date"])
    return {
        "schema": SCHEMA,
        "generated": newest,
        "authority": AUTHORITY,
        "models": models,
    }


def render(doc):
    """The document as written: sorted keys, two-space indent, ASCII, one
    trailing newline."""
    return json.dumps(doc, indent=2, sort_keys=True, ensure_ascii=True) + "\n"


def check(catalog_path, out_path):
    """True when the file at out_path is what the catalog produces."""
    with open(catalog_path, encoding="utf-8") as f:
        want = render(build(f.read()))
    try:
        with open(out_path, encoding="utf-8") as f:
            return f.read() == want
    except FileNotFoundError:
        return False


def main(argv):
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    cat, out = os.path.join(root, CATALOG), os.path.join(root, OUT)
    if "--check" in argv:
        if check(cat, out):
            return 0
        print(f"{OUT} is out of date: run python3 scripts/prices_export.py", file=sys.stderr)
        return 1
    with open(cat, encoding="utf-8") as f:
        text = render(build(f.read()))
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    print(f"wrote {OUT}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
