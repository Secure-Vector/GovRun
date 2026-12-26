# Commands

`/help` in the pane, or `govrun help` from a shell, shows what GovRun does for you, grouped. `/help all` lists every command by group. This page lists them all. `/` opens the command list under the input box and every key filters it (name first, then help text), eight rows at a time with what each takes and does; after `/mode ` and the like it lists the words with their meaning. Tab fills the selected one, Enter runs it (or fills one that needs an argument), Esc closes the list and keeps the text, a click on a row runs it.

## From a shell

| Command | What it does |
|---|---|
| `govrun` | The governed harness, full screen at any size. `/launcher` adds a session beside it and brings up the launcher. |
| `govrun launch` | The launcher directly: sessions side by side, the rail, the governance column, and sessions from other windows attached as tiles. |
| `govrun init` | Write `.govrun/` here: a brief, the policy, memory. |
| `govrun models` | The model catalog with windows, the providers' prices per 1M tokens and their sources; `--json` for scripts. |
| `govrun prices check [provider ...]` | Reads the price file GovRun publishes and lists each model whose price differs from the one in use: old and new input and output, cache prices when they changed, the source and its date. On a terminal it asks: apply all, choose providers, or skip; a change above 5x needs a second yes. Not on a terminal nothing is applied unless `--apply` is given, and `--apply` never takes a change above 5x. Applied prices go to your own `prices.toml` (see [Configuration](configuration.md#prices)). |
| `govrun prices reset` / `govrun prices show` | `reset` puts the previous `prices.toml` back, or removes it so the built-in prices apply. `show` says where the prices in use come from and when they were read. |
| `govrun doctor` | Version, config, app connection, key and model readiness; lists the live session sockets and, with `--fix`, removes stale ones. |
| `govrun agents` | Recorded agents, newest first. |
| `govrun flags <agent>` / `govrun summary <agent>` | An agent's flags, or its end-of-run summary; `govrun summary --month` sums what this machine's sessions saved this month. |
| `govrun receipt <session\|last>` | A past session's receipt: the one written on quit, else read again from its audit. Works from any folder inside the repository. |
| `govrun audit verify <agent\|--all> [--head <hex>]` | Walk an agent's audit hash chain: `intact` with the head, `unchained (written before the audit chain)`, or the first `broken` row and why. It finds an edit, a removal or a cut that did not recompute the rows after it, and a file moved under another task; rows recomputed with correct hashes are caught only with `--head`, a head noted earlier from the receipt, which passes when it is the hash of one of the agent's rows and names it. Exits 1 when a chain is broken or the noted head names no row, 2 when an agent has no readable audit. |
| `govrun run --queue <file>` | Run the file's tasks (one per line, `#` for comments) one after the other in one session, headless, then print the receipt. See [Unattended runs](#unattended-runs). |
| `govrun lessons` | What past sessions here taught: blocked, failed, refused and stopped calls, with their records. |
| `govrun learn --record` | The learning record of this repository, offline: the rows, how many passed their check by model and approach, the ratings and their mean, and the last 5 rows one line each. See [The learning record](#the-learning-record). |
| `govrun attach [n\|id]` | Attach this terminal to a running govrun as one more screen; without an argument, list them. |
| `govrun config` | Show GovRun's settings, or change one: `govrun config <key> <value>`. The keys are `auto`, `launcher` and `notify`, each `on` or `off`. Run from a session, every `govrun config` asks first (`harness-config`). |
| `govrun config launcher on\|off` | The launcher, off by default (`[launcher] enabled`); alone, prints the state. `GOVRUN_LAUNCHER=1` turns it on for one run. |
| `govrun config notify on\|off` | Bell and desktop notice on or off together (`[notify] bell` and `desktop`); alone, prints the state and the config path. |
| `govrun config auto on\|off` | Auto-approve (`[gate] auto_approve`, on by default): off holds in every repository, on where its policy does not set it; alone, prints the state and the config path. |
| `govrun --manual` / `govrun --auto` | Auto-approve off, or on, for this run. `--manual` wins over `--auto` and every config. |
| `govrun hook add\|list\|remove\|test\|approve` | Hooks: programs run before or after tool calls and at task start and end. A hook can deny or ask, never allow past the safety floor or a policy deny; one that fails before a call asks. A repository's own hooks run only after `govrun hook approve`. |
| `govrun voice install\|remove\|status` | The voice model for `/voice`: OpenAI's Whisper base.en (148 MB, MIT). `install` asks before it downloads (`--yes` skips the ask, `--from <file>` copies a file you have, checked against the pinned SHA-256); `remove` deletes it; `status` shows the path, size, check and whether voice is on. Not from inside a session. |
| `govrun mcp add\|list\|remove\|test\|approve` | MCP servers over stdio. Their tools reach the model as `mcp__<server>__<tool>` and every screen shows a call as `mcp <server> · <tool>` (the Tool Calls header adds `· N external`); every call passes the gate as tool `mcp` (a call no rule allows asks; auto-approve answers it unless an argument or the tool's name shows a concern), and what a server returns is fenced as untrusted text. |

## In the pane

`/help all` lists the commands in these four groups, in this order.

### Start

| Command | What it does |
|---|---|
| `/model [filter]` | Pick a model: arrows move, type to filter. `/model confirm` applies the model or provider the repository's policy proposes, once for this repository. |
| `/model cost show\|update\|reset\|list` | A model's price and its source; correct one in your own config, reset it, list your corrections. |
| `/provider` | Pick the provider, then a model. |
| `/effort low\|medium\|high\|max\|off` | Reasoning effort for this session only, nothing written to disk; a level the model cannot map shows `effort n/a` and sends nothing. |
| `/mode observe\|enforce` | Approval for the rest of the session: observe records, enforce asks before risky calls. |
| `/auto on\|off` | Auto-approve (on by default) on or off for the rest of the session; `rm -rf`, deletes outside the workspace, `sudo`, publish and force push still ask, and a question the agent asks you is still shown and waits. `/help auto` lists what still asks. Recorded in the audit. |
| `/manual` | Auto-approve off for the rest of the session: asks wait for your answer. |
| `/permissions` | Every tool with its setting for this session. `/permissions <tool> allow\|ask\|deny` sets it, `reset` drops it. Shapes `s` allowed show as `git push --force (this session)`; `/permissions bash:ForcePush reset` drops every grant of that shape. A scoped grant shows its target (`git push --force → origin/main`); `/permissions bash:ForcePush@origin/main allow|reset` sets or drops one. Tools run without asking by default; `ask` or `deny` turns enforce on. The safety floor and a deny in the project policy cannot be lowered. |
| `/add-dir <path>` | Let the agent read and write another folder for this session, after you confirm its full path. Folders with keys or browser profiles, `/` and your home folder are refused; its `.govrun/` stays off limits. Recorded in the audit, listed by `/roots`, dropped by `/roots forget`. |
| `/cd [path]` | Move the session to another folder, after you confirm it: this session ends (receipt saved) and a new one starts there with that folder's policy, brief and memory. The model, mode and effort carry over; read grants and repository confirmations do not. `/`, your home folder and folders with keys are refused. Alone, it shows the workspace and the folders the agent may read. Only you can run it, on the first screen. |

### See

| Command | What it does |
|---|---|
| `/cost` | Tokens, spend and the prompt cache this session, then what the session saved by source, each with its basis. |
| `/prices [all\|<provider> ...\|reset\|show]` | Checks the model prices against the price file GovRun publishes. Alone it asks which providers: Enter marks one or more, or pick all. The table shows each changed price, old and new, with its source; then apply all, apply for the providers you mark, or skip. A held change (more than 5x away, or under half the built-in) applies only when you mark its own row. Applied prices count from the session's next call. `reset` puts the previous price file back; `show` says where the prices in use come from. |
| `/app [retry]` | The SecureVector app: connected, installed but not running, or not installed; the loopback address tried, when it last answered, and how many events were sent to it this session. `r` on the card or `/app retry` looks for the app now (otherwise GovRun looks every 30 seconds). |
| `/receipt` | What this session did, decided, cost, saved and learned, as one message; `y` or `/copy` copies it as markdown. See [The receipt](#the-receipt). |
| `/rate 1\|2\|3` | Rate the last finished task for the learning record: 1 bad, 2 ok, 3 good. Says `rated 3 · thanks`, or `nothing to rate yet`. Rating again replaces the earlier answer. Recorded in the row and as a `rating` audit row with the approach. |
| `/budget [usd\|off]` | The spend limits and the spend against them; `/budget <usd>` sets this session's limit, `/budget off` removes it (not a limit the repository policy set). Recorded in the audit. |
| `/limit [idle <N>m\|idle off]` | The idle limit in this session. `/limit idle 20m` stops a turn that shows no activity for 20 minutes, `/limit idle off` removes it; this session only, and there is none by default. Nothing in flight counts as idle: a model call, a running command, a check or a sub-agent is activity even when it prints nothing, and a wait for your answer to an ask is not idle while you are at the keyboard. When it stops a turn the status shows `idle limit reached · /limit idle off`. Recorded in the audit. |
| `/context` | The context strategist's counts and last decisions. |
| `/audit` | The audit file and its last events. |
| `/agents` | This session's subagents: their answers, `x` twice stops one. |
| `/jobs` | The commands the agent left running with `job start`: id, name, running or how it ended, bytes of output, when it started. `/jobs read <id>` shows the last 20 lines of a job's output; `/jobs stop <id>` ends it (TERM, then KILL after five seconds), recorded in the audit as `job stopped · user`. Any screen may list and read; only the first screen stops. |
| `/brief` | The project brief (`.govrun/brief.md`). |
| `/screens` | The terminals showing this session, and how to attach another. |
| `/hooks` | The hooks and the last outcome of each. `/hooks approve <name>` approves a hook the agent proposed; `govrun hook approve <name>` in a terminal does the same. |
| `/mcp` | The MCP servers, each with its host (or `stdio`), where it is defined, its state and tools (this agent only; subagents get none). With servers it is a card: ↑/↓ picks one, `e` turns it on or off, `r` removes it (asks y/n), `t` tests it. |
| `/mcp add <name> <command…>` | Adds a program server to your user config (never the repository's policy), starts it and shows its tools. `--env VAR` passes a variable; `--tools glob` offers only matching tools; `--` ends the flags. |
| `/mcp add <name> --url https://… [--header-env VAR] [--tools glob]` | Adds a remote server (Streamable HTTP; https, or plain http only to this machine) the same way. `--header-env` names a variable sent as a header (`Authorization: Bearer` for a name ending in `_TOKEN` or `_KEY`). Each flag takes one value: repeat it, or separate values with commas. |
| `/mcp remove <name>` | Removes one of your servers from your config and the session. A repository's server is turned off with `/mcp disable` instead. |
| `/mcp enable <name>`, `/mcp disable <name>` | Starts a server again (a stopped server restarts by itself at most three times, only when approved, enabled, unchanged and not running code from the workspace; otherwise this), or stops it and keeps its definition (`enabled = false` in your config; for a repository's server, a key in your config's `[extensions] disabled`). A disabled server offers no tools and shows as `off` in the governance column's Egress section. |
| `/mcp test <name>` | Starts its own copy of the server, initialises it and lists its tools, then stops it. No tool is called. |
| `/mcp approve <name>` | Starts a server the agent proposed (one added from a session waits as `proposed by the agent`) in this session, no restart. `govrun mcp approve <name>` in a terminal does the same. |
| `/roots` | The folders the agent may read: the workspace, `[workspace] read` in your config, and this session's grants; `/roots forget` drops the grants. |
| `/egress` | The hosts bash and other network commands reach without the safety floor asking, and the floor acknowledgements in force: yours (`[egress] allow` and `[floor] acknowledged` in your config) and what this repository's policy proposes. `/egress confirm` applies the repository's proposals in this repository; it is saved in your config, and a changed proposal needs a new confirm. |
| `/behaviour` | The behaviour rules ([behaviour rules](behaviour-rules.md)): each rule, its setting (`off`, `note`, `ask`, `block` or `stop`, and whether your config or the repository set it), what it catches, and how often it triggered today in this session. Set them with `[behaviour]` in your config. |
| `/remote` | Answering asks from your phone: `status`, `on` or `off` for this session (on needs a `[remote]` url), and `setup`, which prints the config lines with fresh topic names and writes nothing. See [Answering from your phone](security-model.md#answering-from-your-phone). |
| `/decide model [id]`, `/decide off\|test\|delegate\|confirm\|review` | The decision model beside the LLM: `/decide model` opens the decision list, headed `decision model` (GPT-6 Luna, then Jev, whose preview version ←/→ reaches, then `off`), each row with the vendor, the key variable, the price and whether the key is set; Enter picks, a key not set opens the key card. `/decide model <id>` picks one (saved as `[decision] model` in your config) and opens the delegation card, `/decide off` clears it, `/decide test` asks it one yes-or-no question and prints the answer, confidence, time and cost. `/decide delegate` opens the delegation card; `/decide delegate annotate\|low\|medium` sets what it may do with asks (saved as `[decision."<id>"] delegate` in your config). `/decide confirm` lets a decision model the repository's policy names be asked, for this repository. `/decide review` prints whether review is on; `/decide review on\|off` sets it (off by default, saved as `[decision] review` in your config; `on` needs a decision model): while on, the agent is told to ask the decision model with `decide` before steps it cannot undo and before `goal_done`, at most 12 answers a turn, advice only. The LLM is never changed. See [Security model](security-model.md#decision models-and-approvals). |
| `/decide <question> \| <form> [@file <path>\|@diff\|@last\|@paste]` | One question to the decision model, off the screen's thread. The form after `\|` is options (`auth, billing, api`), `yes/no`, or levels lowest first with `..` (`low .. medium, high`). The state is what you name after `@`: `@file <path>` (a file inside the start folder), `@diff` (the working tree's diff), `@last` (the last tool result), `@paste` (your next paste; the clipboard is never read), or, with nothing named, your last 12 lines and the agent's last 3. Each state is scrubbed of secrets and cut at 32k tokens, and the cut is said. The answer is one muted line, `decided: which module owns this → auth (0.91) · jev · 240 ms · $0.00`, and the same line goes into the model's context at its next step. A confidence under 0.60 adds `· low confidence`; nothing acts on the answer. The call is in the audit (purpose `user`), `/cost` and the receipt (`· 1 by you`). With no decision model: `no decision model: /decide model picks one`. `/decide` alone opens a card whose first row is the decision model (`decision model: jev-latest · Enter changes`, or `decision model: none · Enter picks one`; Enter there opens the decision list and comes back to the card after the pick), then rows for the question, its kind (←/→: choice, yes/no, score), the options or levels and what it looks at (←/→: your recent lines, the diff, the last tool output, a file typed on the row); Enter asks, Esc closes. A failed call shows `decided: <question> → no answer · <reason>`. |

### Manage

| Command | What it does |
|---|---|
| `/compact` | Fold older turns now, a dry run (`dry`), keep a topic (`keep <topic>`), or set the auto point. |
| `/compact auto` | Show the auto point and whether it is on: `auto compaction: on at 60% of the window · large results move out from 40%`. `auto off` turns auto compaction off for the session (the session can stop at the window; near it the harness still compacts once, with a notice, rather than fail the call); `auto on` turns it back on; `auto <N>%` sets the point (10 to 95). Add `--save` to write `[context]` in your user config (never the repository policy); without it the change is for this session only. |
| `/clear` (alias `/reset`) | Start a fresh context here: the session ends with its receipt saved, a new one begins in the same terminal with the same model and mode. Memory, lessons and the brief carry over, `/undo` starts empty, and what you typed before stays on ↑. Refused while a turn runs; in a launcher tile, `/launcher off` first. |
| `/resume` | Earlier sessions in this repository; Enter resumes one here. `govrun --resume <id>` starts on the session's own model and provider, and asks for a key only if that provider's credentials are gone. |
| `/learn` | Proposals from past sessions; `/learn apply N` applies them; `/learn deep` asks first, then reads the session with the model (audited, costed). When the learning record holds rows, a `record` section follows the proposals; `/learn record` shows only that section. |
| `/precedent` | Similar past tasks: what they read and what was blocked. |
| `/lessons` | What past sessions in this repository taught: count, last date and records of each lesson, no model call. |
| `/notes` | The session's working notes. |
| `/memory` | Facts remembered for this repository, each with who saved it (`you`, `harness` or `agent`); `x` twice hides one, as does `/memory forget <id>`. A fact the agent saved with `remember` is undone by `/undo` when it is newer than the agent's last file change; a forgotten fact is never saved again by the agent. |
| `/run [name goal]` | Run a plan from `.govrun/plans/`, or list them. |
| `/queue [task]` | The session's task queue: `/queue <task>` adds one, `/queue` lists them, `/queue drop <n>` and `/queue clear` remove them, `/queue start` runs them one after the other, `/queue stop` stops after the current one. First screen only, recorded in the audit. See [Unattended runs](#unattended-runs). |
| `/goal [text]` | The session's goal: `/goal <text> [--check "<command>"] [--max-turns N] [--max-usd X]` sets it, `/goal` shows it (the check, turns used of the limit, spend, state), `/goal off` clears it. After each turn the check runs as a governed `bash` call; until it exits 0 the harness sends the next turn itself. With no check the agent claims it with `goal_done` and its evidence, and you answer `goal met?` (yes ends it, no sends it on); nothing answers that question for you, except in an unattended `govrun run`, where the agent's word counts. Stops at the turn limit (20 by default), `--max-usd` or the session budget, the same failure three times with no file changed, `/goal off`, or Ctrl-C (the goal stays set). Saved with the session, so `/resume` keeps it; never in the repository policy. Recorded in the audit, shown in the receipt and `govrun summary`. See [How it works](how-it-works.md#when-a-goal-is-set). |
| `/schedule-task [every\|in\|at …]` | Send a prompt as your own turn on a timer, in this session: `/schedule-task every <N>s\|m\|h [--times K] <prompt>` repeats, `in <N>s\|m\|h <prompt>` and `at <HH:MM> <prompt>` (24 h, local time) run once. 5 s to 24 h; at most 5 per session. `/schedule-task` or `list` shows them, `stop <id>` or `stop all` ends them, `resume <id>` restarts a paused one. A due run waits until the session is idle; a repeat that comes due while it is busy is skipped, and the next is counted from the end of the last scheduled turn. Every call still passes the gate; an ask waits for you and pauses the schedule. A repeat pauses after 200 runs (or `--times`), at the session budget, after 3 failed turns in a row, or on Ctrl-C. Runs only while this session is open and the machine is awake; `/clear`, `/cd`, `/resume` and quitting drop them. See [How it works](how-it-works.md#when-a-task-is-scheduled). |
| `/gc` | The brief's drift list, then one y/n question per proposal; `y` applies it. |
| `/launcher on\|off\|status` | `on` (or `/launcher` alone) turns this terminal into the launcher with this session as the first tile (a new terminal window when this one is under 120x30); `off` gives the terminal back to the harness alone, the same session (refused while other sessions are open in the launcher); `status` says which of the two this terminal is. |
| Launcher off | Off by default: `/launcher`, `n` and `govrun launch` say `launcher is off · govrun config launcher on turns it on`. `govrun config launcher on` turns it on; `GOVRUN_LAUNCHER=native` opens it for one run with only the built-in harness. |
| `/copy` | Copy the last answer; `/copy all` the whole transcript, `/copy <n>` the n-th answer from the end. `y` copies the selected message right after selecting it, a mouse drag copies a selection. |
| `/mouse off\|on` | Release the mouse so the terminal selects text (also `[ui] mouse = false`, or `GOVRUN_NO_MOUSE=1` for one run). |
| `/transcript [quiet\|rows]` | How tool calls show in the transcript. `quiet`: the model's words, and one muted line per run of calls (`6 calls · click ×3, snapshot, wait_for, decide`); asks, blocks, refusals and a decision model's answer stay as their own lines; the calls and notices are in the governance drawer. `rows`: every call inline, on its own line. Unset, the transcript is quiet while the drawer is on screen and rows without it. Bare `/transcript` says the mode and whether it is the default or your config. A choice is saved as `[ui] transcript` in your user config; a repository's policy cannot set it. |
| `/undo [n]` | Take back the agent's most recent file change (or the n-th most recent): the file gets its earlier bytes back, a file the agent created is removed. Asks first when the file changed since. Repeated `/undo` walks back through the agent's changes. A `patch` is one change: one `/undo` puts all its files back and says `undo patch · 3 files`. The bytes an undo replaces are kept as a checkpoint of their own, labelled `u1`, `u2` in `/checkpoints`; `/undo u1` takes that undo back. Undo entries never shift the agent's numbers. First screen only, recorded in the audit. |
| `/checkpoints` | The agent's file changes this session that `/undo` can take back: number, time, file, size. A `patch` is one entry: `2 · 14:03:11 · patch · 3 files · 1.2 KB · checkpoints 4 to 6`, then its files. An undo's own checkpoint reads `u1 · ... · undo of #n · /undo u1 takes it back`. Kept under `.govrun/checkpoints/`, up to 64 MiB per session (the oldest turns' checkpoints are dropped past that, and the list says so); a file over `[checkpoints] max_file_mib` is not changed at all. Shell commands are not checkpointed. |

### Leave

| Command | What it does |
|---|---|
| `/help` | What GovRun does for you; `/help all` every command by group. |
| `/history clear` | Empty the saved input history (`.govrun/history`) and the `↑` list: `history cleared`. |
| `/notify on\|off` | Bell and desktop notice on or off now, saved to your config; `/notify` alone shows the state. |
| `/voice [on\|tap\|off]` | Talk instead of typing. `on`: hold Space a moment and it starts listening; the words show dimmed as you talk, then land in the input and wait for Enter. `tap`: tap Space to start, tap again to send. Runs on this machine with OpenAI's Whisper base.en; the first `/voice` asks before downloading it. Esc cancels. Saved as `[voice]` in your user config. If holding Space never starts recording, use `/voice tap`, or raise Key Repeat in System Settings > Keyboard. macOS for now. |
| `/rewind` | Lists the last 8 turns of this run: `12  fix the failing tests`. |
| `/rewind <n>` | Go back to before turn n: the agent's file changes since it began are put back (one `/undo u<j>` brings them all back), the transcript is cut to before its message, and the model forgets turn n onwards, after a resume too. Changes made by shell commands are not undone. Reaches only turns of this run, not ones a compaction folded. Refused while a turn runs. First screen only, recorded in the audit. |
| `/quit` | End the session. |

### Keys and input

| Key | What it does |
|---|---|
| `@image <path>` | Attach an image (png, jpeg, gif or webp) to the message, anywhere in it; quote a path with spaces. It shows as a chip above the input, `▣ bug.png · 412 KB · ~1.2k tok`, and goes with the message; `@image` alone leaves the chip waiting for the next message. A path to an image sent alone is offered first (`attach bug.png? Enter yes · Esc keeps it as text`). Ctrl+V attaches an image on the clipboard (saved under `.govrun/images/<session>/`); if there is none, a notice says so. Backspace on an empty input removes the last chip. A file outside the start folder asks once. A model that takes no images refuses it: `<model> does not take images · /model picks one that does` (vision models carry `img` in `/model`). Images are scaled to at most 1568 px on the long side and 3.75 MB; at most 5 held at once (a new one replaces the oldest with a one-line placeholder) and 20 per session (`[images]` in your config). Each one is audited with its path, size and SHA-256, never its bytes. |
| `g` | On an empty input, open the governance drawer; it stays pinned beside the transcript while you type, send and run turns, and `g` on an empty input closes it. With text in the input `g` is a letter, and a word that starts with `g` (`go on`) types as usual: a character within 300 ms of the `g` types `g` and itself and leaves the drawer as it was, a later one types alone. |
| `1` to `5`, text, `Enter`, `Esc` | While the agent's question is on screen (`? which module? · 1 auth · 2 billing · Enter skips`): `1` to `5` pick an option, typed text and Enter answer, Esc or Enter alone skips. The input reads `answer, or 1-5, Enter skips`. `y`, `n`, `s`, `p` and `a` are ordinary letters there. An attached screen cannot answer: `picks are made on the first screen`. |
| `↑` / `↓`, `Ctrl-N` / `Ctrl-P` | With the command list open (input starts with `/`), move its selection; `N more` counts the rows not shown.
| `↑` / `↓` | Earlier input, like a shell; type a prefix first to walk only matching lines. Kept per repository in `.govrun/history`, 500 lines, secrets never stored. |
| `Tab`, `Shift-Tab` | With the drawer open and the input empty, move the keys into the drawer (arrows, `j`/`k`, space, Enter, PgUp/PgDn, Home/End act on its rows); `Tab` or Esc gives them back, and a letter goes back to the input and types itself. With the drawer closed, `Tab` and `Shift-Tab` pick the next or previous tool row; after `/`, they move through the command suggestions. |
| `@` | At the start of a word, open a file picker above the input: files and folders of the start folder (`.gitignore` respected; `.git`, `target`, `node_modules` and files over 1 MB skipped), eight rows, arrows move, typing filters, Tab or Enter inserts `@path` (`@dir/` for a folder; `@image path` for an image on a model that takes images), Esc closes. The picker lists names and sizes only. The model gets your text plus one line per mention, such as `mentioned: src/api.rs (exists, 2.1 KB)`, and reads the file with its own `read` tool, so every read stays governed and audited. A path outside the start folder stays text. |
| `!<command>` | Run a shell command yourself. The safety floor still reads it: an ask-tier hit is recorded as `flagged` and the command runs. The floor's block tier applies to your own `!` commands too (a write outside the workspace, a secret sent off the machine), and nothing asks. |

### `/decide` examples

```
export TYPESAFE_API_KEY=...        # or OPENAI_API_KEY for gpt-6-luna
/decide model                       # pick Jev or GPT-6 Luna
/decide test                        # one test call
/decide which module owns retries? | auth, billing, api
/decide is this migration safe to run now? | yes/no
/decide how risky is this diff? | low .. high @diff
/decide delegate low                # let it answer low-risk approval asks
/decide review on                   # acting steps wait until the agent asks it (advice only)
```

An answer reads `decided: which module owns retries? → api (0.91) · jev · $0.0001`, and that line goes into the next turn's context.

A call the decision model scored or answered carries a small orange `d` after its verdict (`[d]` without colour) in the governance column, the approval inbox, the ask while it waits and `/receipt`; `?` lists it.

### `/agents` and the agents strip

While this session has subagents, one row under the input box shows every agent, `main` (this session's own agent) first and then the subagents in the order they started: `agents   ◉_◉ main   ◌_◌ tests   ✕_✕ docs`. Each is a small Guardian with the status line's faces: `◌_◌` running, `◉?◉` waiting on an ask, `✕_✕` failed, `◉◡◉` just done, then `◉_◉`. After the name come tokens in and out (`12.4k↓ 980↑`) and the cost (`$0.04*`); how full each context is shows in the drawer. When the row is narrow the cost goes first, then the tokens, then the names are shortened, then only `main` and the agents still running show; it never wraps. Click the row to open `/agents`.

The `*` on a cost means: estimated from the provider's listed prices, which GovRun does not set; your bill may differ. `/agents` and `/cost` end with that line.

## The receipt

Every session leaves a receipt: the files the agent changed, every ask and how it was answered, every block, the spend, what the savers kept off the bill, and the lessons this session's records made. Every figure comes from the records (the audit, the checkpoints, the savings ledger, the lessons), never from the model's text, and every row is redacted like the transcript. `/receipt` shows it at any time; on quit it is printed above the exit line and written to `.govrun/sessions/<id>.receipt.md`. `govrun receipt last` prints it again later.

```
receipt · shop · claude-sonnet-5 · 2026-10-06 10:00–10:05
session 3 in this repo · 4 lessons · 0 applied today

changes
  1  src/lib.rs  +12 −3
  2  notes.md  new  undone

decisions
  10:01  bash · rm -rf build  → allowed by you
  10:02  bash · rm -rf dist  → denied by you
  ✗ bash · echo x >> .govrun/policy.toml · govrun-config

cost and saving
  spend $0.01 · 1 model call
  saved this session ≈ 23k tokens · $0.25
    context strategist · 6 decisions · 23k · $0.07 (tokens not sent)
    prompt cache · 2 calls · 100k read · $0.18 (billed at the cached price,
      not the input price)

tests
  tests 212 passed · 1 failed · exit 1

learned
  refused: bash rm -rf <path> · 1 time · last 2026-10-06

completed · 2 decisions were yours
```

## The learning record

GovRun records one row per finished task in `.govrun/learning/record.jsonl`: an interactive turn group (a steered line continues it), a queue task, a goal run, or a sub-agent's task. A row holds the time, a fingerprint of the task (a hash of its text and the files it names, never the text), the model, the attempt, the approach that ran (`plain` in this release), the check (`passed`, `failed` or `none`, with the exit code), your rating, the quiet signals, the cost, the turns and how it stopped (`met`, `max-turns`, `stuck`, `idle`, `user`, `budget` or `error`). Each row is also a `learning` row in the audit, so the audit stays the source. This release records only; nothing picks an approach from the record yet.

- **`/rate 1|2|3`** rates the last finished task at any time.
- **The rating line.** Now and then the notice row asks `rate the last task? 1 bad · 2 ok · 3 good · Enter skips` for 6 seconds. It never blocks and is never a card. It shows only after a task that ran at least one tool and had no check (a check already says how it went), at least 10 finished tasks after the last one (`[learning] every`), at most once a day, never during a queue run, and a skipped line passes over the next one. 1, 2 or 3 rate the task, Enter skips, any other key dismisses it and does what it does. `[learning] rating = "off"` in your config turns it off; `/rate` still works.
- **Quiet signals**, added to the last row when they happen: `undo_after` for `/undo` within 2 minutes of the task's end, `rerun` when the same task runs again within 30 minutes, and `re_edited` when a file the task edited changes outside GovRun within 10 minutes of the end (judged from the file's modification time when the next task starts or the session ends).
- **The check.** A task with no `/goal --check` takes the last `test` run's result as its check (passed when nothing failed and the run exited 0), and the receipt's `tests` line shows that figure.
- **The receipt** carries one line: `recorded for learning · approach plain · check passed · rate it with /rate`.

The record is yours: the folder is 0700 with a `.gitignore` of `*`, the file 0600, a repository policy cannot set or read any learning key, the agent cannot write the folder (the safety floor and the `self-config` rule), and a record git tracks is never read or written.

## Unattended runs

Long work can run while you are away. Queue tasks with `/queue <task>` and start them with `/queue start`, or put them in a file and run `govrun run --queue tasks.txt`. Each task is its own turn in the same session, under the same gate, asks and budget as a message you type. A headless run uses the app link too: it looks for the SecureVector app at start (loopback only, `GOVRUN_APP_URL` for another loopback address), applies its permission rules, posts each finished call to its tool-call audit, and runs on local rules alone, with the audit saying so, when no app answers. An ask pauses the queue until it is answered; a headless `govrun run --queue` denies it instead, since nobody is there to answer, and the audit and the receipt say so (`denied: nobody to answer`, never as your deny). A task that fails does not stop the queue: the next one starts. A task is never stopped for running long: only for showing no activity at all for `[limits] idle_minutes` (15 by default, see [`[limits]`](configuration.md#limits)) with nothing in flight. A model call, a command that is still running (a silent build is fine), a check or a sub-agent counts as activity; in a headless run an ask nobody answers counts as idle. The idle task is cancelled the way Ctrl-C cancels it, marked `stopped: no activity for 15 min` in the receipt and the audit, and the queue moves to the next task. When the queue ends, the receipt has a `queue` section: one row per task with its state (`waiting`, `running`, `done`, `stopped`, `failed`) and its spend. A task may carry a goal: `/queue <task> --goal <text> --check "<command>"`, or the same on a line of the queue file. The task then runs until its goal is met or a limit stops it, and it ends `done` only when the goal is met; the idle limit still applies between its turns.

When a provider's usage limit refuses a model call, the turn does not fail. If the provider says when the limit resets, the session waits until then (`waiting for the limit to reset · resumes at 14:05 · Esc stops waiting`) and sends the same call again; if it does not, the session tries again every 5 minutes. No time is ever guessed, and a waiting session sends nothing. One wait lasts at most `[limits] resume_wait_max` (default `"6h"`); Esc or Ctrl-C stops it. The wait and how it ended are in the audit. `--resume-on-reset=false` or `[limits] resume_on_reset = false` turns this off.

```toml
[limits]
resume_on_reset = true
resume_wait_max = "6h"
```
