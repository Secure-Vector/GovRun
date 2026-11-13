# Getting started

GovRun governs every tool call live, keeps every decision in a local audit and
runs offline with a local model. This page takes you from install to the three commands
that show it.

## Install

```
npm i -g @securevector/govrun
```

Or build from source in a clone of the repository:

```
cargo install --path crates/govrun
```

Requirements for the release binaries:

- macOS 13 or newer.
- Linux x64: glibc 2.35 or newer (Ubuntu 22.04, Debian 12, RHEL 9).
- Windows 10 1809 or newer.

## First run

```
cd your-repo
govrun init                          # optional: writes .govrun/
govrun                               # the harness, full screen at any size
govrun launch                        # the launcher directly: sessions side by side, governance right
govrun -- "fix the failing test"     # start with a task
govrun --model <model>               # pick the model (govrun models lists them)
govrun --enforce                     # stop denied calls, ask before risky ones
govrun --resume a1b2c3d4             # continue an earlier session
```

A resume starts on the session's own model and provider, and asks for a key only if that provider's credentials are gone.

The first force-push or amend in a session asks once; `s` keeps the answer for the session, and a waiting ask rings the bell (see [`[notify]`](configuration.md#notify)).

Install a language server (rust-analyzer, pyright, typescript-language-server or gopls) and the `lsp` tool answers definition and reference questions exactly; `govrun doctor` lists the ones it found.

Without a usable key the first run shows a setup card: the provider, the
environment variable that holds the key, and the model. The card offers every
provider this build runs (Anthropic, OpenAI, DeepSeek, Mistral, xAI, Groq
and the other OpenAI-compatible vendors, a compatible endpoint of your own,
and a local Ollama; Google models are listed with prices but do not run in
this build); a vendor's endpoint and key variable come pinned from
the catalog, as `/model` uses them. GovRun saves the
provider and model to `.govrun/policy.toml`; for the compatible endpoint and
Ollama it also saves the variable's name to your own config, while a vendor's
variable stays pinned in the catalog. The key stays in your shell and is never written anywhere. Set it,
then run `govrun` again and type a task.

`/model` lists every model by provider with its price per 1M tokens: the provider's price, not GovRun's, from its public page and subject to change (`/model cost update <id> <in> <out>` corrects one; `govrun models` prints them all).

`/help` shows what GovRun does for you, grouped (`govrun help` prints it from a shell, `/help all` lists every command). `Enter` sends (`↑` brings back earlier input, kept per repository), `/` lists commands under the input box and filters them as you type (type `/mo` and Tab completes it), the governance drawer is open at start where the terminal is wide enough and `g` hides it (the next session remembers), `?` shows every key. The top block is the wordmark and `harness by SecureVector`; the mode, the context bar and the spend are on the row under the input. In a narrow window these facts wrap onto a second row instead of being hidden. The wheel scrolls the transcript and a click on a tool row expands it. In the input, `@` opens a list of the workspace's files: type to narrow it, Tab or Enter puts the path into your message as plain text.

## Three commands that show the promise

- `/cost` prints tokens, spend and the prompt cache for the session, then
  `saved this session` with one line per source and its basis.
- `/receipt` prints what the session did, decided, cost and saved. Press `y`
  to copy it.
- `/undo` takes back the agent's last file change. `/checkpoints` lists the
  changes it can take back.

`/clear` (or `/reset`) starts a fresh context in the same terminal: the session ends with its receipt saved and a new one begins; memory, lessons and the brief stay.

Two more for long work: `/budget` shows your spend limits against the spend so
far, and `/queue <task>` lines up tasks that run one after the other.

## Where things live

- The rules: `.govrun/policy.toml` in the repository. Every key is in the
  [policy reference](policy-reference.md).
- Your own settings and the budget: your `config.toml`, described in the
  [configuration reference](configuration.md).
- The audit: a local file with one JSON line per event. `/audit` prints its
  path and the last events; `govrun receipt last` reads a past session back.
- File checkpoints: `.govrun/checkpoints/`.

## Read next

- [Security model](security-model.md): the safety floor, the gate, approvals,
  checkpoints and the audit log.
- [How GovRun works](how-it-works.md): the loop, the context strategies, lessons and `.govrun/`.
- [Commands](commands.md): every shell and pane command, the receipt, unattended runs.
- [The launcher](launcher.md): sessions side by side, other harnesses, many terminals.
- [Models](models.md): the catalog, keys and prices.
- [Offline and air-gapped](offline.md): what leaves the machine and how to run with a local model and no web tools.
- [Policy reference](policy-reference.md)
- [Configuration reference](configuration.md)
