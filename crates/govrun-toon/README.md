# govrun-toon

TOON encoding for GovRun tool results and context blocks: the same data as
JSON in fewer tokens, with a lossless round trip.

This crate implements the **TOON (Token-Oriented Object Notation)** format
from its public specification. The code here is GovRun's own; no code was
taken from any reference implementation.

What it covers:

- `encode(&Value, Opts)` and `decode(&str)`: objects as indented `key: value`
  lines, inline primitive arrays (`tags[3]: a,b,c`), tables for uniform arrays
  of objects (`items[2]{id,name}:` then one row per element), `- ` list items
  for everything else, and quoting only where a value would otherwise be
  misread. Delimiters `,`, `|` and tab.
- Rows and inline arrays wider than `Opts::max_row` (200) fall back to list
  items, so no line of structure runs on.
- `inline` / `decode_inline`: a flat object on one line (`file: a.rs, lines:
  1-40, total: 120`) for headers beside plain text; `stub` builds the
  byte-stable stub that replaces a demoted tool result.
- `token_estimate`: ceil(chars / 3.5), the heuristic the context ledger uses.
- `LEGEND`: the one paragraph that explains the notation to the model.

Extensions beyond the base format, both decoded by this crate: control
characters other than `\n`, `\r` and `\t` are escaped as `\uXXXX`; numbers are
written without exponents (`1.0` round-trips as `1`).

Size fixtures (`benches/sizes.rs`, run with
`cargo test -p govrun-toon --test sizes -- --nocapture`) check that TOON is at
least 30% smaller than pretty JSON and 15% smaller than minified JSON in
estimated tokens for grep, glob, todo, repo map, memory digest and learn
report shapes.
