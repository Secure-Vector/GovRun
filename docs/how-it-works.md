# How GovRun works

This page is the long form of the README: what the harness is, how one turn runs, how it keeps the context small, what it learns, and what lives in `.govrun/`.

## What it is

Type `govrun` in a repository and you get a coding agent that runs on the model you pick, reads and edits your code through its own tools, and writes every step to an audit log you can read. It is one binary. It talks only to your model's provider, plus any host you add to the policy's egress allow list for the `fetch` tool; a shell command the safety floor sees reaching another host asks you first.

- **A loop you can predict.** Each turn goes think, act, check, decide. It pauses when a call needs your answer, gives one corrective note when the model repeats the same call three times or fails three edits in a row, and stops on its own limits (call count, context budget, repeats). The agent answers general questions too; when the answer is on your machine (a slow computer, disk space, a process, a port) it looks with read-only shell commands first and answers from what it saw, with the safety floor judging each command and writes kept inside the workspace.
- **Guides before, checks after.** Before the model acts, GovRun hands it your project brief (`.govrun/brief.md`), its memory of the repository and per-tool guidance. After it acts, the harness checks what happened and records each guide it applied.
- **A fenced action space.** Thirteen tools: read, edit, write, patch, glob, grep, lsp, bash, test, job, fetch, search and todo, plus working notes and child agents. `patch` makes several related edits, writes and deletes across files as one change: every entry is checked and matched before any file is written, so one bad entry changes nothing, and the gate decides once, the audit writes one row and one `/undo` takes it all back. `read` and `edit` understand Jupyter notebooks by cell: `read` shows each cell's source and a one-line summary of its outputs (never the image data), and `edit` changes one cell's source, adds a cell or deletes one while the rest of the file stays as it was. `lsp` asks a language server for a definition, the references, a hover, the symbols or the diagnostics of a file, when rust-analyzer, pyright, typescript-language-server or gopls is installed; without one it says so and `grep` is the fallback. `job` starts a command that keeps running after the call (a dev server, a watcher, a long build), reads its output, and stops it; every job ends with the session. `test` runs the project's test command (the brief's, else `cargo test`, `pytest -q`, `npm test` or `go test ./...`; `command` names another, `filter` narrows by test name) judged as the bash command it is, and returns the counts and only the failures, each with its file, line and message, and the path of the full log; a runner it cannot read returns the exit code and the last 40 lines. `fetch` asks once per session for each new public host (hosts on your own `[egress] allow` list never ask) and never reaches a private address unless that list names it; `[web] fetch = "allow"` in your config skips the ask and `"deny"` refuses new hosts. Paths stay inside the workspace unless the policy allows more, and shell commands are classified by shape (recursive deletes, force pushes and the like) before they run.
- **Managed context.** A ledger tracks what is in the model's window, spills large tool output to `.govrun/spill/` with a pointer the model can follow, and folds older turns into a summary before the window fills.

## Governance on screen

- **Observed by default.** Every tool call is checked against `.govrun/policy.toml` and recorded with its verdict: `recorded`, or `would block` when a rule would have stopped it. Nothing is blocked except by the safety floor (below).
- **Enforced when you ask.** `govrun --enforce` (or `enforce = true` in the policy) stops denied calls and pauses asked ones until you answer `y` or `n`, in the pane or in the drawer's approval inbox.
- **Always on screen.** The top of the screen is the wordmark and `0.1.1 · harness by SecureVector`, nothing else. The row under the input holds the rest: the model and the mode (`watch only` or `approvals on`, or `auto-approve` while it is on), the context bar, the spend. It reads `N recorded` (or `N checked · M blocked`), the context in use, spend, cache share and turn. The governance drawer is open at start where the terminal is at least 100 columns wide, pinned beside the transcript until `g` hides it (`[ui] governance` remembers the choice for the next session) (the input keeps the keys; `Tab` on an empty input moves them into the drawer and back): a timeline of the turn, one row per step with model, tool and waiting time, each call's verdict and the reason for any block; then context and cost (with sub-agents, the spend of each by name and the total), egress and the approval inbox. Egress today is the `fetch` tool's destinations: each host and port it reached, every redirect hop included, as its own row in the audit, in the launcher's governance column and in `govrun summary`. A shell command that reaches the network is checked by the safety floor against the `[egress] allow` list and recorded with its verdict, but its destination is not listed as a row; the harness drawer's Egress section says `not tracked` until it reads those rows.
- **A simple transcript.** The transcript keeps the conversation and what needs you: your messages and the answers, asks and how you answered them, blocked calls, the `stuck` note, errors that end a turn, `/` command output and cards. The quiet transcript shows the model's words and one muted line per run of calls (`6 calls · click ×3, snapshot`); a decision model's answer stays as its own line; the calls, review holds and image notes are in the governance column, and the calls are counted on the row under the input. It is the default while the drawer is on screen; without the drawer (a narrow or tiled screen) the default is rows. The drawer's Tool calls section lists every call, a subagent's with its name in front, and Context & cost shows the last compaction note and how many came this turn. `/transcript rows` puts every call and every harness line inline, and `/transcript quiet` goes back; a choice is saved as `[ui] transcript` in your user config, never read from a repository's policy. The audit, the session log and `govrun summary` keep every call either way.
- **Yours to read.** The audit log is local, one JSON line per event; `/audit` prints its path and the last events, `govrun agents` and `govrun summary <agent>` read it back.
- **Standalone or with the app.** GovRun always works on its own: it records the local audit and performs no threat or leak detection, and the status line reads `not connected: detection off`. With the SecureVector app running, GovRun applies the app's tool-permission rules to each call and posts each finished call to the app's tool-call audit (runtime `govrun`: the tool, a short command or path summary with secrets masked, the verdict and its rule), so it shows on the app's dashboard; it also posts session start, turn end and session end markers so the app knows when a session is over; the post runs off the turn's thread with a short timeout and never holds a turn up. GovRun does not send call text to the app's threat scan yet. The connection is loopback only (`127.0.0.1`; `GOVRUN_APP_URL` names another loopback address). If the app is not running when GovRun starts, GovRun looks again every 30 seconds in the background (the same loopback health check, never on the screen's thread) and switches over in place when the app answers: one notice under the status line, `SecureVector app connected · detection on`, and from then on calls, verdicts and costs go to the app as if it had been there at the start. If the app stops answering (two failed checks in a row) the status drops back to detection off with one line and the 30-second look resumes. The off note says which case it is: `installed but not running` when the app's runtime file exists, `install the SecureVector app for threat and leak detection` when it does not. `/app` shows the state, the address, when the app last answered and how many events went to it; `r` on that card or `/app retry` looks again at once, and shows where to install the app when it is not installed.
- **Notices under the status line.** Lines the harness says on its own, outside the conversation, show on one muted row directly under the status line for 6 seconds or until the next one: the app connecting or going away, `copied N characters`, an empty queue and the queue's end, a key set for the session, `running key_command`, the decision model turned off by the offline profile, `model <id> · window N` after a pick, `resumed · N turns`, a limit wait starting, a compaction you did not ask for and `agents: stopped`. The transcript keeps what you typed, the answers, asks, denials, errors, receipts and the output of the commands you ran. On a screen 24 rows tall or less the row is drawn only while a notice shows. There the input box moves up one row while a notice shows and back when it clears. The drawer's Notices section keeps the last 50 with their time, so a missed one can still be read.

## How a turn runs

```
 you ──▶ task
          │
          ▼
┌───────────────────────────────────── one turn ─────────────────────────────────────┐
│                                                                                    │
│  context ledger ──▶  model  ──▶ tool call ──▶ strategist ──▶  gate  ──▶ tool       │
│  brief · memory      yours      read, edit    select, write   policy    workspace  │
│  precedent · notes              grep, bash    compress,       verdict   shell      │
│  summary · recent               agent         isolate         audit     child agent│
│        ▲                                                                  │        │
│        └───────────────── result, shaped and recorded ◀───────────────────┘        │
│                                                                                    │
└──────────── stops when the task is done, a limit is hit, or you say so ────────────┘
```

- **Context ledger.** What the model sees, in layers: the stable prefix (identity and working instructions: finish the task, check before claiming it works, ask only for your decisions, and name the exact command for you to type when the fix is yours; then rules, tool specs, your brief), the repository memory and any precedent, a rolling summary of older turns, the model's own notes, and the recent turns in full. The stable prefix also holds short session notes: the absolute workspace path (rebuilt after `/cd`), the folders it may read besides, and what the web allows. The ledger knows the size of every piece and what it cost.
- **Model.** Any model in the catalog, with your key in your environment. GovRun sends the ledger in an order the provider can cache, so the prefix is paid for once, not every turn.
- **Tool call.** The model asks for a read, an edit, a search, a shell command, or a child agent for a sub-task.
- **Strategist.** Before the call runs, the harness decides whether a cheaper form gives the same information (an outline instead of a 40k-token file, a capped search, a result already in context) and says so in one muted line. The model can insist on the full call.
- **Gate.** Every call, including a child agent's, is checked in a fixed order: the safety floor, hooks, a policy deny, the SecureVector app when connected, then the rest of `.govrun/policy.toml`; it is recorded in the audit log with its verdict, and then run. Results come back shaped: large output spilled to disk with a pointer, structured output in a compact notation, the rest as is.

### When a goal is set

`/goal <text> --check "<command>"` keeps the session going past one turn. After each turn the harness runs the check command as the agent's own `bash` call, through the same gate, floor, policy and audit, with the same per-call timeout; an ask it raises waits for you. When it exits 0 the goal is met. When it does not, the harness sends the next turn itself (`goal: <text> · not met · check exited 1 · continue`, with the last 20 lines of the output as program output), shown muted in the transcript and recorded as `goal` in the audit. With no check, the agent gets a `goal_done` tool, and who ends the goal depends on who is there:

- **A decision model picked, its checkpoint scores the turn `done` with confidence 0.90 or more** (the bar a delegated low-risk answer needs): the goal ends by itself, `met · judged by <model>`.
- **Anything else, and you are at the keys** (`mostly`, `partial`, no answer, or `done` under 0.90): you are asked `goal met?`, as without a decision model. It opens on no, quotes the agent's evidence and shows the decision model's reading (`jev: mostly 0.41 · low confidence`). Your yes ends it (`met · confirmed by you`); your no sends it on with `what is missing?`. Only you answer it: never auto-approve, your phone or the decision model.
- **Nobody at the keys** (`govrun run`, a queue run): a claim under the bar goes on, and the next turn is told what the checkpoint said (`checkpoint scored mostly 0.41 · low confidence`). Two such claims in a row stop the goal (`the decision model would not confirm it: 2 claims in a row below the bar · /goal <text> starts it again, with you to confirm`); a turn with no claim starts the count over. With no decision model such a run takes the agent's word ("met on the agent's word").
 Text that says the work is done never counts. The loop stops at the turn limit (20 by default), the spend limit or the session budget, when the same failure comes back three times with no file changed, on `/goal off`, or on Ctrl-C (the goal stays set). Nothing is approved on its own: every ask, the idle limit and the budget apply to these turns as to the ones you type.

Two tools help with work that waits on something outside. `wait` pauses the turn for 1 to 60 seconds (no model call while it waits, Ctrl-C ends it, refused after 20 in a row with no other call and after 500 in one goal). `schedule_done` is offered only in a turn a schedule started; it stops that schedule (`scheduled #1 stopped by the agent · <reason>`) and nothing else. A tool call whose arguments do not fit shows `arguments not accepted: <what was wrong>` (never the values), is told the shape it takes, and is recorded in the audit as a refused call.

### When a task is scheduled

`/schedule-task every 5s <prompt>` sends your prompt as an ordinary user turn on a timer, for example to watch something and act on it. The transcript marks each run (`⏱ scheduled #1 · run 3`, `sched` in an ASCII terminal), the status row shows the next one (`⏱ #1 in 4s`), and the audit has a `schedule` flag before each run naming the schedule and the run.

- **Idle only.** A run starts only when no turn, ask or check is going. A repeat that comes due while the session is busy is skipped, not queued, so runs never overlap.
- **Same governance.** Every call is gated like a typed one. With auto-approve on, ordinary work runs without asking; what the gate asks about still asks, and the schedule waits.
- **Stops on its own.** After 200 runs (or `--times K`), at the session budget, after 3 failed turns in a row, or on Ctrl-C. `/schedule-task resume <id>` starts it again.
- **This session only.** Nothing is installed in the system scheduler. Schedules end with the session, `/clear`, `/cd` and `/resume`; `/rewind` keeps them. They run only while the machine is awake.

### When a decision model reads an ask

With a decision model beside the LLM (`/decide model <id>`), a call that a policy rule or the app asks about goes to it first. It rates the call's risk and whether a careful engineer would want to approve it by hand, and the ask row shows its reading: `? bash · cargo build · shell asks · jev: risk low 0.94 · y once · n no`. You answer as before. Picking the model opens the delegation card; `/decide delegate` opens it again:

- `annotate (you answer every ask)`: the default.
- `answer low-risk asks`: an ask it rates none or low at your confidence or above is answered `allow` once. The transcript shows `allowed by jev · risk low 0.94 · g shows it`, and the row under the input `+ jev · answers low`.
- `answer low and medium`: the same, including medium. High and destructive always wait for you.

The card also sets the confidence (0.80 to 0.99) and your own exclusions; the fixed ones are listed under them. Enter saves to your config, Esc keeps what you had. Every reading is written to the audit, the drawer lists the calls under Decisions, the receipt adds `· 11 answered by jev`, and `govrun summary` counts those answers apart from yours. If the model times out, errors, refuses or is unsure, the ask simply waits for you. An unattended `govrun run` applies the same choice; in annotate its ask is denied as before, with the reading in the audit.


### Questions you and the agent ask

The same decision model answers questions outside the asks. `/decide <question> | <options>` (or `yes/no`, or levels with `..`) sends one question about a state you name with `@file`, `@diff`, `@last` or `@paste`, or about the recent conversation; the answer is a muted `decided:` line, and the model reads the same line at its next step, so it plans with it. While a decision model is picked the agent has a `decide` tool with the same forms: the gate checks the call like any other, the state is scrubbed, and the typed answer comes back as JSON. After each turn a `checkpoint:` line scores the turn against your task (`[decision] checkpoint = false` turns it off). None of the three acts on an answer.

The agent can also ask you one question. Its `ask_user` tool shows the question in the transcript and in the governance column's Approval Inbox as a question row, with the options numbered, and waits for you. `1` to `5` pick an option, typed text and Enter answer in your own words, Esc or Enter alone skips (with the default the agent gave, if any). The agent is told to ask only when your answer changes what it would build, and otherwise to state its assumption and continue. It is not a policy ask: the decision model is never given it and your phone never receives it. A headless run, a queue run, a sub-agent and an attached screen cannot answer, so the tool returns `no one to ask` at once and the agent goes on with its assumption. Auto-approve answers rule asks; a question the agent asks you is still shown and waits. One question is open at a time; a second is answered `busy`. Three in a row stop the turn (the `ask-storm` rule). The receipt counts them apart from approvals: `questions 2 · answered 2 · skipped 0`.

### Review: the agent checks with the decision model

`/decide review on` (off by default, also after a decision model is picked; saved as `[decision] review` in your config) makes the agent check with the decision model before a step that acts outside, and the harness holds it to that:

- **The instruction.** One short block tells the agent to call `decide` before a step that acts outside (clicking, sending, submitting, a move in a game, a deploy, a delete) and before `goal_done`, with what it is about to do, the alternatives and the state to judge; the answer is advice, and it says in one line when it goes against it.
- **The hold.** An acting call the gate let through without asking you, made with no `decide` since the agent's last acting call (or since the turn began), does not run. The agent gets `review is on · ask the decision model about this step with the decide tool (say what you are about to do and the state it should judge), then make the call again`, the transcript shows `review · held browser_click until the decision model was asked`, and the audit gets a `decide` flag. One consultation covers the next 3 acting calls.
- **What acts.** An MCP tool whose name's first verb is an acting one (click, type, fill, press, submit, send, post, select, upload, write, create, update, delete, run, navigate, push, deploy, move, set, call, invoke, apply, pay, share, reply, forward, trash, install, query, evaluate and more), or whose name has no known verb at all (it fails closed). Names that lead with a looking verb (get, list, read, find, search, wait, snapshot, screenshot, hover, close, describe, show, status, check, fetch) only look: `browser_snapshot`, `browser_wait_for`, `get_run`. A built-in call only when its shape is one auto-approve never answers (a recursive delete, a force push, a publish, a discard). Reads, edits and ordinary shell commands are never held.
- **Never in the way.** A call that asks still asks you first, and a call you answered is not held. A decision model that fails or times out lifts the hold (`review · the decision model could not be consulted · the next steps go ahead`); one that cannot be called holds nothing. At most 40 `decide` calls a turn are answered, the same as the turn's tool-call cap (`review limit reached this turn`); then nothing is held for the rest of the turn. A `decide` call under review whose state is under 20 characters is refused (`state too short: …`) and covers nothing.
- **What you see.** `/decide review` and the drawer header count the session's consultations and held steps: `Decisions (jev-latest · review on · 14 asked · 3 held)`. Each switch writes a `decide` flag. With review on, a `goal_done` claim on a goal with no check is also put to the decision model and its verdict is shown; who ends the goal does not change.

`/decide review off` takes the instruction and the hold out; requests are then as they were.

### Subagents

The agent hands work to a subagent with `agent` and collects it with `agent_wait`. A subagent gets read, glob and grep unless the call names other tools. Subagents may start their own, three layers deep by default (see [`[team]`](policy-reference.md#team)); their rows nest under the `agent` row that started them, two columns per level, and Enter opens one level. Its answer ends with lines checked from its calls:

- `changed:` the files it edited or wrote, up to 8, then `+N more`.
- `ran:` the last 5 commands with their exit codes and test counts.
- `blocked:` how many of its calls were denied, and the first one.
- `not done:` what it says it left out, or `not stated`.
- Files changed through a shell command (`sed -i` and the like) are not on `changed:`.
- A child started as a separate session returns no hand-back lines.

An agent that holds the `agent` tool also gets short delegation guidance:

- Research on a smaller model with read-only tools.
- Run a spec check and a code review as separate read-only subagents before reporting.
- Read the hand-back lines before trusting a summary, and report what was not done.

## Context

A coding agent can spend its tokens on the same three things: re-sending a system prompt and tool specs every turn, dumping whole files and whole command outputs into the window, and redoing reads for a task it already did last week. GovRun applies four strategies on its own, and shows each one as it happens.

| Strategy | What GovRun does | Where you see it |
|---|---|---|
| **Select** | Reads a file's outline first when it is large, serves a range already in context instead of re-reading it, and hands the model what it learned on a similar past task (which files matter, which commands passed, what was blocked). | muted `compaction: select · …` rows in the transcript, `/precedent` |
| **Write** | Spills large tool output to `.govrun/spill/` with a pointer the model can follow with a range, keeps the model's own working notes across compaction, and remembers repository facts in `.govrun/memory/`. The agent saves a fact you tell it with `remember` (a decision, a location, a gotcha, a command or a preference): it is shown as `remembered · gotcha · ...`, `/undo` takes it back, and the next session's digest fences it as data in a section of its own. | `/notes`, `/memory`, `notes kept N` on the compact card |
| **Compress** | Demotes consumed tool results to one-line stubs once context use reaches `demote_at_pct` (default 40, under the 60% `soft_cap_pct`; a result of `demote_large_tokens`, default 8,000, goes at any use; both under `[model]` in `.govrun/policy.toml`) with one note per turn, each stub naming its file in the session folder `.govrun/spill/<session>/`, folds older turns into a structured summary before the window fills, and emits structured results (search hits, file lists, outlines, todo lists) in a token-oriented notation that is smaller than JSON and decodes back to the same data. | `/compact` plan card, `/context` |
| **Isolate** | Moves an exploration burst (many read-only calls in one turn) into a child agent whose findings come back as a short result, and runs independent sub-tasks as children with their own window, budget and log. | `agents N` chip, AGENTS in the drawer |

Three rules hold across all four. Nothing is removed before the model has read it. Nothing served from context can be stale after an edit. Every step is lossless or reversible: spilled output is on disk, stubs point at it, the notation round-trips by test.

Caching is part of the layout, not an option. The stable prefix contains no timestamps or counters, tool specs and guides keep a fixed order, and the repository layer changes only at task boundaries, so a provider's prompt cache hits turn after turn. The status line shows the share of input that came from cache (`cache 82%`) and the drawer shows what that saved in dollars.

Prompt caching and compaction are two different savings, and `/cost` shows them apart. Caching saves money on input the provider already holds: cache reads are billed at the cached price instead of the input price (`saved by prompt caching`). Compaction saves by removing tokens from the context, so later calls carry less (`saved by compaction`); it costs a summarizer call, shown as `compaction cost` and in the spend breakdown. The compaction figure counts the tokens removed once, at the input price, less the summarizer's cost; the calls that did not resend them and the cache rebuild after a fold are not counted, and a muted line under it says so. `/compact auto` shows when compaction starts by itself and `/compact auto off|on|<N>%` changes it. Turning it off is risky: the context grows to the model's window, where a long session can stop or lose the fine detail that a fold would have kept in the summary; near the window the harness still compacts once, with a notice, rather than fail the call.

What the session did not spend is one figure. `/cost` prints `saved this session ≈ 41k tokens · $0.12`, then one line per source with its count and its basis: the context strategist's decisions (tokens not sent), compaction folds (tokens folded out, counted once), precedent recalls (past tasks' unchanged files not read again), prompt cache reads (the cached price against the input price, from the catalog) and runaway stops (one more call at the session's average input). The row under the input adds `saved $0.12` beside the spend, the governance column says `saved ≈ 41k · $0.12`, `govrun summary` reads the same figure back from the audit, and `govrun summary --month` sums every session on this machine this month by source.

A spend budget is optional: `[budget] session_usd = 2.00` and `month_usd = 40.00` in your config (a repository policy may set lower ones, never higher). With a session budget the row under the input reads `$0.42 of $2.00`; at 80 % the transcript says so once, and at the limit the turn stops after the running model call and no call is made until `/budget <usd>` raises it. Subagents' spend counts toward their parent's budget.

The savings are measured: the repository's tests run the same scripted task with the strategies on and off and assert the same edits, the same commands and fewer request tokens, and the notation benches print their sizes against pretty and minified JSON.

### Lessons

Each session in a repository starts with what the sessions before it left: a short list of what went wrong here, so the model does not repeat it. Five kinds of mistake are read from `.govrun/sessions/` and the audit: a command a verdict blocked, a command that failed in two or more sessions, a paused call you refused, a sensor rule that kept firing after edits, and a turn you stopped while the same tool ran. It is offline and deterministic (rules over the records, no model call, no cost), commands are kept as shapes so no argument value reaches a lesson, every lesson carries the sessions, dates and rules it came from, and the block the model sees is headed as recorded facts, cleaned and clipped to 12 lessons and 1,200 tokens. `/lessons` in the pane or `govrun lessons [--since 30d] [--json]` shows them; `[lessons] enabled = false` in the policy, `--no-lessons` for one run or `GOVRUN_NO_LESSONS=1` turns them off. `govrun bench --lessons both --runs 5 --model ollama:<name>` runs every task fresh and again with lessons, and `bench/results/<stamp>.md` shows the two sides per run. The bench's arms (`--approach`) and retries (`--retry`) are in [The benchmark](bench.md).

## The `.govrun/` folder

| File | What it holds |
|---|---|
| `brief.md` | The project brief: goal, rules, commands, what never to touch. Read at the start of every session. |
| `policy.toml` | The rules (`[tiers]`), egress allow list, limits, flags, `enforce`, and `[model]` (window override, compaction point, and the saved model choice). |
| `memory/` | Facts remembered about this repository across sessions. The harness writes most; the agent may add one with its `remember` tool (fenced as data in its own section of the digest the next session reads, shown and undoable). |
| `sessions/`, `spill/`, `checkpoints/` | Session logs and receipts, spilled tool output, and the file checkpoints `/undo` restores (git-ignored). Spilled output and checkpoints are owner-only and go with their session's log. |

### When the terminal closes

**Closing the terminal ends the session.**
- A hang-up or a TERM ends it within 3 seconds, exit 0.
- Jobs, subagents and MCP servers stop first: TERM, then KILL.
- The session log, the audit and the receipt are written.
- The session lock and the socket are removed.
- With another screen attached (`govrun attach`), the session lives on there.
- Ctrl-C still stops only the turn.
- The launcher ends every tile it started the same way: TERM, up to 3 seconds, then KILL.
- Windows: closing the console window ends the session and releases its lock.

**Resume after a crash.** The lock file names its holder's pid, start time and host.
- Holder gone (pid dead or reused): the lock is reclaimed, audited as `lock reclaimed · holder <pid> gone`.
- Holder still running, or on another host: `session <id> is already open in another govrun (pid <pid>)`.

### Checkpoints and undo

Before the edit or write tool changes a file, the file's earlier bytes are kept under `.govrun/checkpoints/<session>/`, synced to disk with their size and SHA-256 before the change goes ahead. A file that cannot be kept is not changed: a file over the per-file cap (`[checkpoints] max_file_mib`, 64 MiB unless your user config says otherwise) or one that cannot be read is refused with a message saying how to proceed. A session keeps up to 64 MiB of checkpoints; when that is full, the oldest checkpoints are dropped to make room, the pane and `/checkpoints` say so once, and `/undo` then reaches the most recent changes within the budget. Only checkpoints older than the oldest turn still running are ever dropped: a subagent's turn inside yours never moves that boundary, and a checkpoint with an open `/undo` question stays until you answer. A checkpoint that cannot be saved (a full disk) stops the change: nothing is changed. A pre-image whose size or SHA-256 no longer matches what was kept is never restored.

A `patch` keeps the earlier bytes of all its files as one checkpoint group: `/checkpoints` lists it as one entry with its file count (`patch · 3 files`), and one `/undo` puts every file back (`undo patch · 3 files`), or asks once when any of them changed since. If writing one of its files fails after others were written, those are put back from their checkpoints and the patch reports which file failed.

Repeated `/undo` walks back through the agent's changes, newest first. An undo keeps what the file held before it as a checkpoint of its own (`u1`, `u2` in `/checkpoints`, `undo of #n`), and `/undo u1` takes that undo back, a newer edit of yours included when you answered `y` to overwrite it. Shell commands are not checkpointed: the safety floor covers them, not undo. `/rewind <n>` puts back every checkpoint kept since turn n began, newest first, as one undo group, so `/undo u<j>` brings the whole rewind back.

### The audit log

Each task's audit is one JSON line per event, appended under a lock. A crash can leave the last line torn: the next append cuts a fragment that is not an event, and gives a complete last row its missing newline instead of cutting it. Readers stream the file a line at a time and skip a damaged line or a row of a kind a newer GovRun wrote, counting them (`3 unreadable rows`) instead of losing the task. A tool call's command is kept up to 64 KiB and a change set lists up to 1,000 files, each ending with what was cut. A destination row is either connected (a fetch, a remote MCP server) or named: for a call allowed to run, a host a shell command or an MCP argument names. A host in a variable or a nested shell, a git remote by name, a default package registry, and anything a program connects to by itself are not recorded. Rows from 0.1.0 read as connected. Each row carries the hash of the row before it (the first row, of the task id), so `govrun audit verify` finds the first row edited, removed or cut off without the rows after it being recomputed; the receipt prints the chain head, and `--head` checks a head noted earlier.

The default audit folder is resolved once at start and its real path used for the session, so a data folder moved elsewhere and linked back works; a folder named with `GOVRUN_AUDIT_DIR` may not go through a link (a system link owned by root, such as macOS `/var`, is allowed) and is refused with the variable and the path named. A folder deleted while a session runs is made again (owner-only) at the next row.

When a row cannot be written, it is tried once more after 200 ms, unless the first try already took 2 seconds (a lock wait); a row still not written counts as missing. The status line then says `audit write failed: N rows missing` until the session ends, and so does the receipt. In enforce mode nothing runs while the audit takes no rows: each call is refused with `audit is not writable: nothing is run until it is`, the folder, and what to do (`govrun doctor` checks the folder; `GOVRUN_AUDIT_DIR` names another), until a row lands again. Observe mode keeps running and shows the warning.
