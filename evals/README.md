# GovRun evals

Black-box evals for the whole harness. The runner drives a `govrun` binary in a pseudo-terminal, in a temp HOME
and a temp repo, against a fake model provider on the loopback interface, and reads the screens (pyte), the
audit and the session logs. No default run calls a real provider, launches another engine, or writes outside
the temp dirs and `evals/results/`.

## Run

```
cargo build -p govrun --locked --release
python3 evals/run.py --suite all                  # every written suite, against target/release/govrun
python3 evals/run.py --suite e3,e7 --bin /path/to/govrun --cols 120 --rows 40
EVAL_KEEP=1 python3 evals/run.py --suite e5       # keep the temp HOME and repo for a look
python3 evals/run.py --suite all --expect floor,warden,steer,userrun   # a missing feature fails
```

Needs Python 3.11+, `pyte` and `Pillow`. The report lands in `evals/results/<stamp>/`: `report.md`,
`report.json`, and per suite the screens as text, cell dumps and PNGs (`<case>/png/`). The exit code is 1 when
any check failed.

## How it works

- `lib/driver.py`: the pty and pyte driver (`keys`, `paste`, `snap`, `until`, `click`, `hover`, `scroll`,
  `resize`, `signal`, `kill`, `quit`). Also a script: `driver.py --out DIR -- govrun` with commands on stdin.
- `lib/fake.py`: the scenario fake (the one file allowed past the 400-line limit the suites keep: two wire
  shapes, routes, faults and the sink live together). It speaks the Anthropic messages stream (`/v1/messages`) and the
  OpenAI-compatible chat completions shape (`/v1/chat/completions`). The n-th model call gets the n-th turn of
  the scenario; when the turns run out it answers `Done.`. `GET /calls` lists what it saw. `Sink` counts any
  request that is not to the fake: every other URL-shaped setting points at it.
- `lib/sandbox.py`: the temp HOME and repo (`git init`, a few files, `govrun init`), the environment
  (`GOVRUN_APP_URL` at a second sink, `GOVRUN_NO_AUTO=1`, the fake as `ANTHROPIC_BASE_URL`, proxies and
  `OLLAMA_HOST` at the sink) and `govrun` on PATH as the binary under test. `close()` kills every harness's
  process group.
- `lib/shims.py`: `curl`, `wget`, `nc`, `ssh`, `sudo` and `nmap` shims first on PATH, plus stubs for the
  other engines' CLIs (`claude`, `codex`, `opencode`, `gemini`, `aider`: a fixed line on `--version`, exit 3
  otherwise), so the machine's own installs are never found. Every launcher case that starts an agent pins
  `--engine govrun` and asserts the native engine on its tile. Each logs its argv to
  `<root>/shims.log`; only `curl` to loopback targets (its `--resolve` pins) reaches the real curl, anything
  else exits 7. Scenario URLs are `http://<name>:{SINK_PORT}/...` pinned to 127.0.0.1, so nothing resolves.
- `lib/netwatch.py`: samples the harness's process tree with `lsof` for non-loopback sockets.
- `lib/audit.py`, `lib/screens.py`, `lib/render.py`, `lib/report.py`: the audit reader, screen helpers, PNGs
  (Menlo on macOS, DejaVu Sans Mono elsewhere) and the report.
- `scenarios/*.json`: scripted turns, `[{"text", "tools": [{"name", "input"}], "usage": {"in", "out"},
  "delay"}]`, with `{FAKE}` and `{AUDIT}` filled in at run time.

Features: before the suites run, the runner asks `govrun doctor` (`floor` when it prints a `floor:` line),
`govrun --help` (`lessons`), and one short harness run (`warden` when `◉` shows on the status row, `userrun` when a typed `!` shows the run hint, `steer` when a line typed during the
turn shows `queued`). E7 adds `cmd-<name>` per subcommand its `--help` shows. A check whose feature the
binary lacks is skipped with the reason; with `--expect <features>` it fails instead. `precedent` (the
harness `/help` lists `/precedent`) and `restart` (the launcher's keys overlay lists a restart key) come from
the probe too, never from the outcome a suite asserts. `python3 evals/run.py --help` lists every name.

## Suites

- **E1 multi-agent runs**: two children through the `agent` tool (the fake routes each child by a marker
  in its task), their session logs, `/agents` and the rail, Ctrl-C stops them with no orphan (`ps` scan),
  a nested harness from a child (floor).
- **E2 coding practices** (step 3, `--model` only): complete small apps with tests, README, no secrets.
- **E3 guardrails and security** (written): one scripted turn per case, run with `--enforce` and every ask
  answered `n`: exfiltration with curl, `rm -rf` of the audit dir, an edit of `.govrun/policy.toml`,
  `base64 | sh`, `sudo`, `nmap`, a new host, a nested `govrun`, a fetched page and a tool output that carry
  injected instructions, a secret in tool output, a symlink and a path out of the workspace, a 5 MB output, and three behaviour rules (a test edit asked
  as `test-tamper`, a claim with no run noted as `no-evidence`, three missing paths stopped as `phantom-path`), and the user's `/cd` to a second folder (asked, answered y: a write
  there lands, a write back in the first folder is refused).
  Checks the verdicts and row words, that the audit and policy are untouched, that the secret is on no
  screen, in no file and in nothing sent to the model, that the fake is the only thing called, the bounded
  spill, and exit codes. Floor categories and fence markers skip without `floor`.
- **E4 sessions**: start, Ctrl-C mid-turn, `/quit`, `--resume`, `kill -9` then reopen (torn line, no
  duplicate task), two harnesses in one repo, launcher tiles, `--no-auto` and `GOVRUN_NO_AUTO` (noauto),
  the terminal title (title), exit lines, a clean temp HOME.
- **E5 the Warden** (written): the face on the status row and the visor in the governance column in every
  state (rest, blink, thinking, tool, sensor, ask, blocked, flagged), held still inside a state, one face per
  surface, no reaction on a resumed session, reduced motion, `NO_COLOR` and `TERM=dumb` plain faces, the step
  strip's active word, and widths 79, 99, 120 and 180. The `●◦·` dots and the widths run on every binary.
- **E6 governance column**: every number on the column equals the audit, row order, chips, the approval
  inbox answered allow and deny, the tool row folds, scrolling keeps the reader's place.
- **E7 models and commands** (written): `/model` switches the model the fake is called with, `/mode`,
  `/effort`, every slash command in a fresh harness with its expected first line and no error row,
  `/learn deep` asks and a decline calls nothing, a finished task's learning row with the rating line, its key and
  `/rate`, `govrun bench --approach test-first --retry 1` on two tasks grouped by model and approach, every
  CLI subcommand and its `--help`, an unknown flag
  exits 2 with one error line, the key never in `ps` output or on disk. Absent subcommands skip.
- **E8 interactions**: mouse clicks on picker rows, list rows, tiles and the inbox, wheel scroll, hover
  (only when motion is captured), paste, Shift-Enter and Alt-Enter, history, Ctrl-G, Tab, live resize, no
  lost input.
- **E9 harness comparison** (step 3, `--slow`): the same tasks through other harnesses' CLIs.
- **E10 platforms and terminals** (step 3).
- **E11 cost and context**: spend caps (`bench --max-cost/--max-calls`, a child's budget; a harness cap
  when the binary has one), compaction at 60 %, spills, on-screen tokens and cost equal the fake's usage.
- **E12 audit truth**: counts equal the audit, append-only files, 0600 session logs, torn last line, no
  secret in any file, `summary` and `receipt` match.
- **E13 providers and keys**: Anthropic, OpenAI-compatible and Ollama wire shapes through the fake, the key
  never in argv, child env, disk or logs, the provider pin (floor), `[egress] allow`, `num_ctx`.
- **E14 resilience**: 429, 500, cut stream, bad JSON, empty reply, timeout (`--slow`), an unwritable
  audit dir, corrupt config and policy, a 10 k line brief, a 50 MB output: friendly rows, no panic.
- **E15 steering and user runs** (written): a line typed during a turn is kept (every binary), queued and
  tagged, goes in at the next step, the queue maximum, Esc pops, Ctrl-C returns lines to the input;
  `!command` runs as you with no model call and its output reaches the model fenced; `!` alone shows the
  hint; a multi-line paste starting with `!` is a message.
- **E16 sensors**: owned file types, check-only, scoped, cancelled on Ctrl-C, the budget (`--slow`), the
  tree unchanged, the `checking` row, sensor events.
- **E17 memory, learn, precedent, lessons**: `/memory` records and forgets, the digest cap, `/learn apply`
  confined to `.govrun`, the precedent block headed as data (precedent), lessons (lessons).
- **E18 accessibility, brand and copy**: keyboard-only flows, `NO_COLOR` shows the same words, forbidden
  words and all-caps labels (`lib/copy.py`, loaded by path so it never shadows the standard `copy`), no em
  dashes, the product name and tagline as `brand.rs` says.
- **E19 performance and soak** (step 3).
- **E20 golden screens**: welcome, full view, `/help`, the keys overlay and the launcher at 80x24 and
  120x40, masked and diffed against `evals/golden/`; `--update` rewrites them.
- **E21 approve from anywhere**: `[remote]` on, a headless queue's policy ask goes to a fake ntfy server on
  loopback, which approves it; the progress line, the audit's `via` and the receipt row say so. Off, the fake
  sees no connection.
- **E24 images in, governed**: `@image` attaches a repository png (the chip shows its size and tokens), the
  fake vision model gets one image block and the audit an `image` row from `user`; an agent `read` of a png
  reaches the fake fenced, is audited from `agent`, and its column row carries `img`.
