# govrun-sense

Guides before the model acts, sensors after it edits. Part of GovRun's
native harness, by SecureVector.

## `.govrun/brief.md`

```
# Brief
## Goal
One paragraph: what this project is for.
## Rules
- one rule per line, starting with "- "
## Commands
fmt: cargo fmt --all
lint: cargo clippy --workspace -- -D warnings
typecheck: cargo check
test: cargo test -p {crate}
## Never touch
- vendor/**
## Structure
- max-file-lines: 800
- no-import: crate_a -> crate_b
- boundary: crates/x/** may not use reqwest
## Options
check-first: true
sensor-timeout: 120
map-tokens: 3000
```

* Every section is optional. Unknown section names are kept in
  `Brief::unknown_sections` (a warning in `doctor`); a malformed line in a
  known section is an error naming the line.
* Commands may sit in a fenced block. `{crate}` is the Cargo package of the
  edited file, `{file}` its workspace-relative path.
* Commands run without a shell: each is split into arguments like shell
  words (quotes group, backslash escapes) and started directly, with a
  scrubbed environment. Pipes, `&&`, `;` and redirections are refused;
  wrap them explicitly, `test: sh -c "cargo test && npm test"`, or point the
  command at a script. A placeholder may not sit inside a shell's script
  string; pass it as its own argument: `sh -c 'pytest "$1"' _ {file}`. A
  bad command is dropped with a warning and the rest of the brief applies.
* Without a `## Commands` section the commands are detected: Cargo.toml,
  package.json scripts (`format`, `lint`, `typecheck`, `test`; jest runs
  `--findRelatedTests {file}`), pyproject.toml (ruff, mypy, pytest), go.mod
  (gofmt, go vet, go test).

## Sensors

After the last edit of a response: fmt (a formatter that rewrites files
reports each rewritten edited file as `formatted`), lint, typecheck (skipped
when the lint is clippy and the typecheck is `cargo check`), the narrowest
tests (skipped when lint or typecheck failed), then the structure rules and
never-touch globs in process. `cargo clippy|check|build` get
`--message-format json`. Findings are one line each, at most 20 per report;
the correction message groups them by sensor within 1,200 characters.

## Issue ledger

A fire is one sensor round reporting a rule. Second fire of a rule (any
file): a one-line guide `guide: <rule> · <hint or message>` is pinned into
L0. Third fire: the turn pauses (`stuck`). `formatted` and `timeout` never
count. `proposals()` lists rules to add to the brief; nothing is written.

## Repository map

`.govrun/map.json` caches each file's mtime, size, line count and top-level
symbols; `refresh()` re-outlines changed files only. `slice(focus, budget)`
lists the focus directories' files first, then the nearest directories,
breadth-first, until the budget; with no focus, one line per directory.

## Known gaps

* The fence keeps the file tools out of `.govrun/` (compared without
  case); the floor blocks shell writes into `.govrun`, such as
  `echo x > .govrun/brief.md`.
