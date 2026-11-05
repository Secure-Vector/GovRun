# The launcher

The launcher hosts sessions side by side, shows the rail and the governance column, and attaches sessions running in other windows. This page covers how a session grows into it, the optional other engines, the view and its keys, and showing one harness in many terminals.

## From one session to the launcher

**Off by default.** Plain `govrun` opens the harness alone. Until `govrun config launcher on`, `govrun launch`, `n` and `/launcher` print `launcher is off · govrun config launcher on turns it on` and do nothing else.

`n` or `/launcher` adds a session beside this one. In a terminal of at least 120x30 this terminal becomes the launcher with the running session as its first tile: the same transcript, the same audit task, nothing restarted. In a smaller one the launcher opens in a new terminal window and the transcript says so. In the launcher the keyboard starts inside the session; `Ctrl-G` steps out to the rail, `n` starts another agent, and `q` or `Ctrl-C` twice quits. `/launcher off` typed in the session shrinks it back to the harness alone in place. Drag the rail's or the governance column's edge to resize it, or use `[` and `]`; the widths are kept in `[launcher]`.

## Optional: running other harnesses

The launcher (`govrun launch`, or `n` or `/launcher` from the harness) hosts sessions side by side, shows the rail and the governance column, and attaches sessions running in other windows. It can also run other coding harnesses you already have installed (Claude Code, Codex, Gemini CLI, OpenCode) under GovRun governance, through their own hook systems. Those engines are off by default, because the SecureVector app already launches them. Turn them on with `govrun config launcher on` (or `GOVRUN_LAUNCHER=1` for one run); `govrun launch` then opens the launch form, and `govrun launch --engine codex -- "prompt"` starts one directly.

```
govrun doctor
govrun engines
govrun launch --model claude -- "fix the failing test"
```

`doctor` reports, with the other engines on, which of them are detected. `engines` lists every launched engine found on PATH with its path and version.

| Engine | Visibility |
|---|---|
| govrun (native harness) | full (built in; `govrun` runs it) |
| claude-code | hooks |
| codex | hooks |
| gemini | hooks (not yet exercised) |
| opencode | hooks |

GovRun never edits your own harness configuration or your project. Each launch points the engine at a govrun-owned configuration root under GovRun's local data directory, built from your own settings: Codex gets its own `CODEX_HOME` whose entries link back to your Codex home and whose `config.toml` adds GovRun's relay plugin; OpenCode gets `OPENCODE_CONFIG` pointing at a per-task copy of your config with the relay plugin added; Gemini CLI gets its own `GEMINI_CLI_HOME` with `settings.json` plus GovRun's hooks (not yet exercised against a live Gemini CLI). On Windows without developer mode those links fall back to directory junctions and file hard links (a copy when the file is on another volume).

Codex asks once to trust the GovRun hooks before it runs them; GovRun never bypasses that prompt. When the SecureVector Guard is already installed for an engine, GovRun records only and leaves verdicts to the Guard. Guard detection reads user-level engine config that any process running as you can edit, so a planted Guard entry switches GovRun to observe-only for the next session; when the app is connected, its own audit still records the calls. Settings an engine saves into its own config during a session (a model choice, `codex mcp add`, Gemini `/settings`) are not carried into the next launch; only Codex's hook and directory trust is kept. Project-level engine config (a trusted `.codex/config.toml`, a workspace `.gemini/settings.json`, `.opencode/plugin/*.js`) is outside GovRun's control.

| Command | What it does |
|---|---|
| `govrun launch --model <m> -- "<prompt>"` | Run an agent on the launched engine that serves the model (`--engine` to force one, `--name` to name it; the default name is the prompt's first four words, or the directory's name). |
| `govrun engines` | List the native harness and the launched engines found on PATH. |

## The view

In a terminal of at least 120x30, `govrun launch` (or `n` or `/launcher` in the harness, which keeps its session as the first tile) opens a full-screen view: a rail of agents on the left (`AGENTS`, grouped by workspace when they span several, then a collapsible `DONE`), a tab strip and the agents' panes in the middle, the governance column on the right, and the events feed under the panes (`w`, hidden by default). Each pane's foot shows its workspace and git state (`govrun · main* ↑1`). Plain `govrun` opens the harness alone at every size. Under 100 columns the tiles lose their frame and gutter to keep the width for text.

The view has two modes, and no key chords.

| GovRun mode (the default) | |
|---|---|
| `n` | new agent |
| `s` | split: one more pane |
| `x` | stop the focused agent (or close an empty pane) |
| `r` | restart: resume a finished session here |
| `h` | show or hide `DONE` in the rail |
| `c` | clear finished agents off the rail (the audit is kept) |
| `w` | watch feed; again for 8 or 16 rows |
| `g` | governance column on or off (the governance tab below 120 columns) |
| `i` | the card under the panes: one summary row or full |
| `z` | zoom the focused pane |
| `t` | open the selected agent in a new terminal window |
| `a` | pull an agent running in another window into a tile here (`x` detaches it) |
| `↑` `↓` or `j` `k` | pick an agent |
| `←` `→` | move focus between panes |
| `Enter` | type into the focused agent (terminal mode) |
| `Esc` | close the form or the help |
| `?` | help |
| `q` | quit (asks once while agents run) |

| Terminal mode | |
|---|---|
| any key | goes to the agent, Ctrl keys and `Esc` included |
| `Ctrl-G` | back to GovRun mode (the only key that leaves) |

The mouse works in both modes: click a rail card, a tab or `+ new`, a footer key or a form field; click inside a pane to type into it; the wheel scrolls the rail, the watch feed, the governance column or a pane. Hold Shift to drag-select text with your terminal.

## Many terminals

One harness can show in several terminal windows at once. Every govrun session listens on a private local socket (a folder only you can open; a named pipe on Windows; never a network port), and `govrun attach` in another terminal adds that window as one more screen: the same session, the same audit task, input from any window. The harness draws at the smallest attached size, and the status line says `2 screens`. `Ctrl-\` detaches a screen; the harness keeps running.

- In the launcher, `t` opens the selected agent in a new terminal window (Terminal or iTerm on macOS, `$TERMINAL` or a common emulator on Linux, Windows Terminal or `start` on Windows). Dragging a rail card onto `⇢ new terminal` at the bottom of the rail does the same; dragging it onto the panes pulls it in as a tile (`a`).
- In the new-agent form, `Ctrl-T` starts the agent in a new terminal window instead of a tile. It joins the rail within a second, and `a` pulls it back in.
- When no terminal window can be opened, the launcher shows the command to paste (`govrun attach 1a2b3c4d`).
- Quitting the launcher asks before stopping an agent another window still shows.
