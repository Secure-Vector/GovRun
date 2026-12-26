# Changelog

## 0.1.1

### Decision model

- With review on, GovRun holds a step that acts outside (a click, a send, a submit, a delete, an MCP tool that is not plainly a read) until the agent has asked the decision model about it; one question covers the next three such steps. Reads, edits and ordinary shell commands are never held. If the decision model cannot be reached the step goes ahead and a line says so. A held step is recorded as held, not as a failure.
- The decision model ends a goal by itself only when it scores it done with confidence 0.90 or more. Otherwise you are asked `goal met?` with its reading beside the question; an unattended run stops after two claims it would not confirm.
- `/decide review on` (off by default): the agent asks the decision model before a step it cannot undo, before it claims a goal is met, and when it is unsure between options. The answers are advice only and never change a gate verdict; at most 12 a turn; each one shows under Decisions and in the audit.
- After you answer no to `goal met?`, you can type one line saying what is missing; it goes to the agent in your words.
- `s` on the ask for a script this session wrote keeps your answer while the command and the file are unchanged and nothing but reading has happened since.
- Rate-limit waits count down on the state line for OpenAI, OpenAI-compatible, Ollama and Bedrock models too.

### Scheduled tasks and goals

- Waiting and looking again is never called stuck: a wait, or the same look after time spent waiting, does not count as a repeated call. A real loop (the same call three times with no wait between) still stops.
- When a local MCP server answers with a link to a file it has just written in the workspace, GovRun includes that file's text in the same answer (at most 24 KB, with every check a read gets), which saves a model round trip. `[mcp] inline_files = false` turns it off.
- In a narrow governance section an MCP call keeps the part that tells it apart (`mcp · click · ok`), local addresses are listed under Egress as `local`, and a stopped MCP call reads `stopped by you · the MCP call was cancelled`.
- `/schedule-task every 5s <prompt>` runs a prompt again and again in the open session; `at 14:30` and `in 10m` run it once. `list`, `stop <id>` and `resume <id>` manage them. Every tool call of a scheduled turn passes the gate as a typed one does. A repeating schedule stops by itself after 200 runs (`--times N` changes it), at the session budget, or after three failed turns; Ctrl-C pauses it. It runs only while the session is open and the machine is awake.
- A goal with no `--check` no longer ends on the agent's claim: GovRun asks you `goal met?` and only your yes ends it. Auto-approve never answers it. Unattended runs are unchanged.
- The agent can `wait` up to 60 seconds inside a turn and look again, so a goal that depends on something outside (the other side's move, a build elsewhere) keeps going. A scheduled task can end its own schedule when it is finished.
- A tool call with arguments that do not fit says what was wrong (`arguments not accepted: missing field "evidence"`) in place of `BadInput`, never showing the values, and the model is told how to correct it.
- A command that takes free text shows its form in the option list (`/goal <what to achieve> --check "<command>"`), not only `off`.
- The agent looks for a way with the programs installed here before it says something cannot be done.
- A repeated call is stuck only when its result is also the same and nothing changed in between: a screenshot after each click (a new picture each time) or a second look at a page after a move is not a repeat. An alternating loop with unchanging results still stops.
- `[images] per_turn` is now the most images held at once: in a long turn a new image replaces the oldest with `[image dropped to make room: <name>]` instead of being refused.
- MCP file inlining now works in a normal session (an app link with no app running no longer turned it off), and a `- <label>: <path>` line (Playwright's console log) is inlined too.
- The governance row for `goal_done` reads `goal_done · claimed`; a browser's calls on a local page count on its Egress row.
- The agent uses an exact check (a test, a script, a local tool) instead of working things out in its head, checks a step that cannot be undone first, and keeps the working state of long work in a note or file.

### The agent

- The agent keeps working until the request is done: it plans multi-step work, checks before it says something works, and stops to ask only for a decision that is yours. A refusal is never worked around.
- When the fix is a command only you can run, it names the exact one (`/mcp enable <name>`, `/add-dir <path>`, `/goal <text> --check "<command>"`).

### The screen

- The transcript is quiet while the governance drawer is on screen: a run of tool calls is one line (`6 calls · click ×3, snapshot, wait_for`), and asks, blocks, refusals and a decision model's answer keep their own line. `/transcript rows` shows every call inline again.
- While the model writes a tool call, the state line shows `preparing <tool>` with its time, so a long step never looks stuck.
- The state line says `compacting context` while it compacts, and counts down a rate-limit wait (`rate limited, retrying in 10s · retry 1 of 3`, Anthropic models).
- An ask that arrives closes the model picker and the keys overlay so it is never hidden; keys pressed for the overlay in that moment do not answer it.
- A click outside the governance section gives the keys back to the input, and the section says `Esc back to input` while it has them.
- With text in the input, the ask says how to answer it (`y or n on an empty line`).
- `cd` or `cd <folder>` typed at the input works as `/cd`.
- "Stop the turn first" names the key that stops it (Ctrl-C).

### MCP servers

- A server that stops is started again when one of its tools is called, up to three times a session, and the call goes through. Only a server that is approved, turned on, unchanged since it started and not running code from the workspace; otherwise GovRun says to type `/mcp enable <name>`.
- A remote server survives an ended session or a connection that did not open. A call whose connection dropped midway is not sent twice.
- Ctrl-C cancels a running MCP call at once.
- `/mcp enable`, `approve`, `add` and `test` say `starting…` right away, and a failure names the exit code, the server's last error line and the command to type.
- Stopping a server also ends the processes it left behind (macOS and Linux).

### Governance

- Egress is listed live in the governance section: `Egress (3 hosts)` with a row per destination. A host a shell command or an MCP call names is recorded in the audit when the call is allowed to run, marked `named`; only the host and port are kept. What a shell command or a local MCP server reaches by itself is not seen, and the section says so.
- Auto-approve asks less for ordinary work and still asks for a security concern:
  - A tool on an approved MCP server with no rule runs without an ask. It still asks when an argument reads as a destructive command, carries a secret, names a private or cloud metadata address, a startup file or a key folder, holds code that deletes or starts processes, or a destructive SQL statement, or when the tool's name says delete, drop, destroy, merge, push or deploy.
  - A `sed` script such as `sed '1d;$d' file` is read as a script, not as a file to write. A script that writes or runs a command asks.
  - A whole-file rewrite is noted in the audit and no longer asks.
- Running a script written this session asks every time, as before. A script run through another spelling of its path (a link, `/private/var` for `/var`, a short name on Windows) is now recognised and asks too.
- Tool calls to an MCP server read apart from GovRun's own tools: `mcp <server> · <tool>` in the governance section, the timeline, the receipt and the ask. The Tool Calls header counts them: `Tool Calls (12 · 5 external)`.
- An ask says why it asked on its live line (`ask · bash · rm -rf build · policy rule 2: deletes`).
- The session budget is checked before each call, so a call is capped or not sent when it could pass the limit. This covers summaries, retries after a usage-limit wait and the shares running subagents still hold.

## 0.1.0

The first public release.

### Voice

- `/voice on`: hold Space a moment and speak; the words show dimmed as you talk, then land in the input and wait for Enter. `/voice tap` taps instead; Esc cancels. macOS for now.
- Speech becomes text on this machine with OpenAI's Whisper base.en (MIT), built in through whisper.cpp. Audio stays in memory and is dropped after each take.
- The model (148 MB) downloads only after you say yes, is checked against a pinned SHA-256, and lives in the data folder. `govrun voice install|remove|status` manage it.

### Keys

- A wrong key is caught before the input opens: GovRun checks it with the provider's free model list and reopens the key card if it is refused (401). No answer in 5 seconds, or a 403, opens the session with a notice.
- `govrun run` exits non-zero with the reason when a model call fails (a refused key, a provider down), and a failed child's spend is still charged to its parent.

### OpenAI models

- GPT-5.4, GPT-5.5, GPT-5.6, GPT-6 and GPT-6.1 run over OpenAI's Responses API, so tool calls work with reasoning on. Requests are sent with `store: false`; reasoning between tool calls stays in memory.
- New: GPT-6.1 Terra and GPT-5.5 Pro. Cache-write prices for GPT-5.6 and later. All of these passed a tool-call smoke with a real key.
- o4-mini is no longer listed: OpenAI shut it down on 2026-10-23.

### Fixes

- `npm i -g @securevector/govrun` allows 5 minutes for the download and says plainly when a release is not found or the host cannot be reached; `govrun init` reports the brief it writes as a template, not `brief ✗`; `govrun doctor` prints the font line once.

### The harness

- A governed coding harness for the terminal: one binary, the model you pick.
- Full screen at any size. The Guardian's face on the status row shows the agent's state.
- `/` opens the command list under the input box and filters it as you type.
- `/help` shows what GovRun does, grouped; `/help all` lists every command; `govrun help` prints it from a shell.
- `g` opens the governance drawer beside the transcript: each call and its verdict, cost, context, egress and the approval inbox.
- `@` picks a file; `@image` or Ctrl+V attaches an image on models that take one.
- `/undo`, `/checkpoints` and `/rewind` take back the agent's file changes.
- `/clear` (alias `/reset`) starts a fresh context in the same window.
- `/cd <path>` moves the session to another folder, after you confirm it.

### Governance

- Every tool call is checked against `.govrun/policy.toml` and recorded. Observe by default; `--enforce` stops denied calls and pauses asked ones.
- A safety floor in every mode, with a block tier and an ask tier. It has no off switch.
- Auto-approve is on by default: asks are answered yes and recorded as `auto`.
- Auto-approve leaves these alone: denies and blocks, recursive deletes, deletes outside the workspace, `sudo`, force push, publishing, discarding work, and running a script the session wrote. They still ask or stay blocked.
- `--manual`, `/manual` or `govrun config auto off` turn auto-approve off.
- A shell call to a private, link-local or cloud metadata address asks every time, and so does reading a credential store (cloud CLI folders, browser profiles). Auto-approve never answers either.
- The workspace boundary: a write outside the workspace asks; a shell `cwd` outside it is a move there; a create is judged by the path it makes; the system temp folder is free for scratch.
- GovRun's own setup run from a session asks each time: `govrun mcp` and `govrun hook` add, remove and approve, `govrun config`, `govrun init`. Auto-approve never answers it.
- Behaviour rules catch common model mistakes, such as a tampered test (`/behaviour`).
- `/permissions` sets allow, ask or deny per tool for the session; `/add-dir` opens another folder.
- Asks can be answered from your phone over ntfy, off by default (`/remote`). Floor asks never leave the machine.
- An optional decision model beside the LLM: Jev (TypeSafe AI) or GPT-6 Luna (OpenAI), with your own key. `/decide` asks it one question; `/decide delegate` lets it answer low-risk asks. Off until you pick one.

### Audit and receipt

- One JSON line per event, hash-chained per task. `govrun audit verify` checks the chain.
- `fetch` destinations and redirect hops are audit rows.
- A receipt for every session: changes, decisions, cost, savings and lessons (`/receipt`, `govrun receipt`).
- Lessons from earlier sessions in the repository, built offline (`/lessons`, `govrun lessons`).
- A learning record per repository, kept on this machine (`/rate`, `govrun learn --record`).

### Models and cost

- 174 models across 15 providers, plus local models through Ollama. `govrun models` lists each price per 1M tokens with its source.
- The Anthropic, OpenAI, OpenAI-compatible and Ollama providers run. Amazon Bedrock runs in builds with `--features bedrock`.
- Keys stay in your environment, or come from a `[model] key_command`. A key pasted in the session stays in memory only.
- Catalog: Claude Fable 5.2 (Anthropic, Bedrock global and US), Gemini 4 Carbon and Gemini 4 Argon, and on Together Kimi K3.1 Pro, Qwen3.7 Plus, Qwen3.8 Flash, MiniMax M3.1 Flash, DeepSeek V4.1 Flash 1017 and Muse Spark Open; on Fireworks Kimi K3.1 Pro and MiniMax M3.1 Flash. Prices corrected for Kimi K3 on Together, Mistral Large 4, and the Qwen implicit cache hit; deprecation dates noted for OpenAI, Google, Mistral, Moonshot K2 and MiniMax M2 rows.
- `/cost` shows the spend and what the context savers kept off the bill, as an estimate; `/budget` caps the spend.
- `/prices` and `govrun prices check [provider ...]` bring model prices up to date between releases: one file from this repository, a table of each change, applied only on your yes; `govrun prices reset` puts the previous prices back.
- Catalog: GPT-6.2 Astra and Sol, GPT-6.3 Astra, Gemini 4 Neon and Hydrogen; rows not yet run against the vendor are marked.
- A call whose provider sends no usage shows as cost unknown, not $0.00.

### Sessions and unattended work

- `/queue` and `govrun run --queue <file>` run tasks one after the other; `/goal` keeps taking turns until a check passes.
- When a provider's usage limit stops a call, the session waits for the reset and goes on (`[limits] resume_on_reset`).
- Subagents: three layers deep, six at once, each spending at most 40 % of what its parent has left (`[team]`).
- Closing the terminal ends the session: jobs, subagents, MCP servers and launcher tiles stop with it, and the receipt is written.
- `govrun --resume` reclaims the lock of a session whose process is gone.
- `govrun attach` shows one session on more than one terminal.

### Launcher

- Off by default; `govrun config launcher on` turns it on.
- Sessions side by side, with a rail and a governance column (`govrun launch`, `n`, `/launcher`).
- Runs Claude Code, Codex, Gemini CLI and OpenCode under GovRun governance through their own hooks.

### MCP servers and hooks

- MCP servers over stdio or Streamable HTTP (`/mcp add`, `govrun mcp add`). Every tool call passes the gate.
- Hooks run around tool calls (`govrun hook add`). A hook can deny or ask.
- A server or hook the agent adds waits until you approve it: `/mcp approve`, `/hooks approve`, `govrun mcp approve`, `govrun hook approve`.

### Settings

- `govrun config` shows the settings. `govrun config auto|launcher|notify on|off` changes one.

### Platforms

- macOS (arm64, x64), Linux (x64, arm64) and Windows 10 1809 or newer (x64, arm64).
- Install with `npm i -g @securevector/govrun`, a release binary, or `cargo install --path crates/govrun`.
- Runs offline with a local model. Connects to the SecureVector app on loopback when it is running.
