<p align="center"><img src="docs/govrun-logo.png" width="600" alt="GovRun, the governed coding harness by SecureVector"></p>

<p align="center">
<a href="https://www.apache.org/licenses/LICENSE-2.0"><img src="https://img.shields.io/badge/License-Apache%202.0-blue.svg?style=for-the-badge" alt="License: Apache 2.0"></a>
<a href="https://www.npmjs.com/package/@securevector/govrun"><img src="https://img.shields.io/npm/v/@securevector/govrun.svg?style=for-the-badge&logo=npm&label=%40securevector%2Fgovrun&color=CB3837" alt="npm version"></a>
<a href="https://www.npmjs.com/package/@securevector/govrun"><img src="https://img.shields.io/npm/dm/@securevector/govrun?style=for-the-badge&label=downloads%2Fmonth&color=orange" alt="npm downloads per month"></a>
<a href="https://www.npmjs.com/package/@securevector/govrun"><img src="https://img.shields.io/npm/dt/@securevector/govrun?style=for-the-badge&label=downloads%20total&color=orange" alt="npm downloads, total"></a>
<a href="https://www.npmjs.com/package/@securevector/govrun"><img src="https://img.shields.io/node/v/@securevector/govrun?style=for-the-badge&logo=nodedotjs&logoColor=white" alt="Node version"></a>
<img src="https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Linux%20%C2%B7%20Windows-555?style=for-the-badge" alt="Platforms: macOS, Linux, Windows">
</p>

# GovRun

A coding agent with live governance, by SecureVector.

Every tool call governed, live. Every decision in a local audit. Runs offline with a local model.

<p align="center"><img src="docs/govrun-hero.gif" width="900" alt="GovRun at start: the guardian, the wordmark and the auto-approve line. Typing / opens the command list under the input and mo filters it. A task runs: a read, a failing pytest, an edit, a passing pytest, each row with its dot, while the governance column counts the checks and the cost ticks up. An upload of an ssh key is blocked by the safety floor, rm -rf build asks and is allowed with y, and the guardian smiles when the turn is done."></p>

```
npm i -g @securevector/govrun
cd your-repo && govrun     # the harness, full screen at any size
/                          # the command list, filters as you type; /help shows what GovRun does for you
```

## Why GovRun

- **Governed, live.** Every tool call is checked against your policy.
  - **Observed by default, enforced on request.**
  - **A safety floor in every mode.** Refused outright: a secret leaving the machine, a change to the audit log or the policy, a write onto a protected place such as `~/.ssh` or `/etc`.
  - **Auto-approve is on by default.** These still ask you:
    - `rm -rf`, and deletes or overwrites outside the workspace
    - `sudo`, publish and force push
    - discarding work
    - running a script written this session
    - reading a secret file, a private network address, and [the rest of the list](docs/security-model.md#auto-approve)
  - **Ordinary work is not interrupted.** A tool on an MCP server you approved runs without an ask, unless its name or an argument looks destructive, carries a secret or reaches a private address.
  - **`/manual`** answers every ask yourself.
  - **Fixed [behaviour rules](docs/behaviour-rules.md)** catch common model mistakes.
- **A local audit.** One JSON line per event, hash-chained, every egress destination named; a receipt per session.
- **Every edit undoable.** `/undo` brings a file back.
- **Context kept small and cached.** `/cost` shows what each strategy saved, as an estimate; `/budget` caps the spend.
- **174 models across 15 providers**, including Claude, GPT and Nova on Amazon Bedrock, or a local one. Keys stay in your environment, never on disk.
- **Images and files, on the record.** `@` picks a file; `@image` or Ctrl+V adds a screenshot on models that take them.
- **Works while you are away.** `/queue` runs tasks unattended, `/goal` keeps going until your check passes, `/schedule-task` runs a prompt on a timer in the open session, `/remote` sends the asks that remain to your phone.
- **A learning record.** Which approach ran, whether your check passed, your rating and the cost, per repository, never leaving the machine.
- **Optional: a decision model beside your LLM.** Jev (TypeSafe AI) or OpenAI Decisions scores every approval ask, with your own key; off until you pick one.
- **Other harnesses under the same governance**, off by default, and the SecureVector app on top when you want detection.

## Decision model

```
export TYPESAFE_API_KEY=...        # or OPENAI_API_KEY for gpt-6-luna
/decide model                       # pick Jev or GPT-6 Luna
/decide which module owns retries? | auth, billing, api
/decide is this migration safe to run now? | yes/no
/decide delegate low                # let it answer low-risk approval asks
/decide review on                   # the agent asks it before a step that acts outside
```

Review, step by step:

1. `/decide model`, pick one. If its key is not set, the key card opens.
2. `/decide review on`. It is off by default.
3. Work as usual. Before a click, a send, a submit or a delete, GovRun holds the step until the agent has asked the decision model; reads, edits and ordinary shell commands are never held.
4. The governance section counts it: `Decisions (jev-latest · review on · 14 asked · 5 held)`.

Its answers are advice, never permission: an ask still comes to you, and a refusal stays refused. It ends a goal by itself only when it is confident; otherwise you are asked `goal met?`.

It answers with a choice, yes/no or a score, never text. A call it scored carries a small orange `d` in the governance column. Calls are priced at the vendor's rate; GovRun is not affiliated with TypeSafe AI or OpenAI. Details in the [security model](docs/security-model.md#decision-approvals).

## Run it

<p align="center"><img src="docs/govrun-commands.gif" width="900" alt="Typing / opens the command list under the input; it filters as you type, and /help lists every command by group."></p>

```
govrun                               # the harness
govrun -- "fix the failing test"     # start with a task
govrun --enforce                     # stop denied calls, ask before risky ones
```

`Enter` sends, `/` lists commands under the input box and filters as you type, `g` hides or shows the governance column, `?` shows every key. The first run without a key shows a setup card; the key stays in your shell. The top of the screen is the GovRun wordmark and `harness by SecureVector`; the mode, the context bar, the spend and the model are on the row under the input. `.govrun/` holds the brief, the policy, the memory and the logs. `/cd <path>` moves the session to another folder; the agent cannot.

MCP servers: `/mcp add <name> <command…>` or `/mcp add <name> --url https://…`, each pinned to its host. Web search works without a key for instant answers and Wikipedia; `BRAVE_API_KEY` or `TAVILY_API_KEY` gives full results.

## Voice

Talk instead of typing. Speech becomes text on this machine; audio is never saved or sent.

- `/voice on` turns it on: hold Space a moment and it starts listening; the words show dimmed as you talk, then land in the input and wait for Enter. Esc cancels.
- `/voice tap`: tap Space to start, tap again to send. `/voice off` turns it off.
- The first `/voice` asks before it downloads anything.
- Model: OpenAI Whisper base.en, English only, 74 M parameters. MIT, Copyright (c) 2022 OpenAI.
- One-time download: 148 MB (147,964,194 bytes) from `ghcr.io/secure-vector/whisper-base-en`, stored in `<data dir>/models`.
- Running it: about 142 MiB on disk and about 388 MB of RAM while transcribing. CPU only, no GPU needed. Speed depends on the machine.
- No Python, PyTorch or ffmpeg needed (those are for OpenAI's Python package): the engine is built into GovRun.
- `govrun voice status` shows the model and its check; `govrun voice remove` deletes it.
- OpenAI's specification: [github.com/openai/whisper](https://github.com/openai/whisper) (model table and requirements) and the [model card](https://github.com/openai/whisper/blob/main/model-card.md).
- If holding Space never starts recording, use `/voice tap`, or raise Key Repeat in System Settings > Keyboard.
- macOS for now.

## Keeping prices current

Brings model prices up to date between releases, on your yes.

```
/prices                              # pick providers, see the table, apply
govrun prices check [provider ...]   # the same from a shell
govrun prices reset                  # put the previous prices back
```

<p align="center"><img src="docs/govrun-prices.png" width="900" alt="The /prices table: each changed model with its old and new input and output price and source date, a held change listed on its own with the rule that held it, the counts, and the list to apply all, apply for chosen providers, or skip."></p>

<p align="center"><sub>The prices in this picture are example data.</sub></p>

- Downloads one file from the GovRun repository, nothing else.
- Changes only prices, and only the ones you accept.
- Prices are estimates; the provider's own page is the authority.

## Install

`npm i -g @securevector/govrun`, or `cargo install --path crates/govrun` in a clone. macOS, Linux and Windows 10 1809+; Bedrock needs `--features bedrock` at build time.

Requirements: macOS 13 or newer; Linux x64: glibc 2.35 or newer (Ubuntu 22.04, Debian 12, RHEL 9); Windows 10 1809+.

## Terminal setup

Font: Cascadia Mono or JetBrains Mono (both SIL OFL); the mascot's block glyphs need a font that covers Symbols for Legacy Computing. `govrun doctor` says so where the terminal's font lacks them.

## Documents

- [Getting started](docs/getting-started.md), [How GovRun works](docs/how-it-works.md), [Commands](docs/commands.md)
- [Models](docs/models.md), [Policy reference](docs/policy-reference.md), [Configuration reference](docs/configuration.md)
- [Security model](docs/security-model.md), [Behaviour rules](docs/behaviour-rules.md), [Offline and air-gapped](docs/offline.md), [The benchmark](docs/bench.md)
- [Bench notes, 2 November 2026](docs/bench-2026-11-02.md): what we measured for GovRun on our own test set, and how
- [Self-play notes](docs/self-play.md): one `/goal`, a whole browser chess game with nothing typed after it, and the bugs it found
- [Windows, Linux and macOS](docs/cross-platform.md), [Security policy](SECURITY.md), [Contributing](CONTRIBUTING.md), [Code of conduct](CODE_OF_CONDUCT.md)
- [Acceptable use](docs/security-model.md#acceptable-use): no malware, no attacks on systems you may not test, no stealing credentials or data

## License

Apache-2.0

All product names, logos and brands are property of their respective owners. Their use here identifies the products GovRun works with and does not imply endorsement. SecureVector is not affiliated with any of them.
