# Policy reference: `.govrun/policy.toml`

The policy is a TOML file in the repository, at `.govrun/policy.toml`. It holds the rules for what the agent may do in that repository. `govrun init` writes a starting file. If the file is missing, the built-in defaults apply.

A key GovRun does not know is an error, and the error names the key (for example `tiers.rules[0].match.tol`). A value of the wrong type is an error too. Fix the file and start again.

## Order of precedence

Every tool call is decided in this order. The first step that stops the call wins.

1. **The safety floor.** It runs first, in every mode. The policy cannot loosen it. The only thing a policy can do is acknowledge some ask-tier categories, with `[floor] acknowledged`, which sends those calls on to the next step instead of asking. The block-tier categories can never be acknowledged.
2. **Hooks.** A hook can deny or ask. It can never allow what a later step denies or asks about.
3. **A policy deny.** When the first matching policy rule is `deny`, it stands, whatever the app says. Nothing remote loosens a repository's own deny.
4. **The SecureVector app**, when it is connected and gives a verdict for the call. An app `allow` beats a policy `ask`; an app `ask` or `deny` beats a policy `allow`. When the app gives no verdict or cannot be reached, the policy rules decide.
5. **The policy rules** in `[tiers]`. The first rule that matches the call decides. A call that no rule matches is allowed, except an MCP tool call, which asks (auto-approve answers it).
6. **Session permissions** from `/permissions`. A setting of `ask` or `deny` tightens freely. A setting of `allow` loosens only a call that nothing but the default decided.

When a hook and the app or a rule disagree, the stricter answer wins (deny, then ask, then allow). When the app and the policy disagree, the audit row names what the losing side would have said, for example `policy rule 1: destructive shell · app would allow` or `app: <reason> · policy rule 2 would ask`.

Without `enforce`, GovRun observes: each call is checked and recorded as `would allow`, `would ask` or `would block`, and still runs. With `enforce = true`, or `govrun --enforce`, a `deny` refuses the call and an `ask` pauses it until you answer. The floor applies in both modes.

## A complete example

```toml
enforce = true

[tiers]
rules = [
  { match = { tool = "bash", shape = ["Privilege", "NetworkExec", "PipedExec", "HistoryRewrite"] }, verdict = "deny", reason = "destructive shell" },
  { match = { tool = "bash", shape = ["Delete", "ForceDelete", "WriteOutsideWorkspace", "ForcePush", "Amend", "Discard", "GitConfig", "Publish"] }, verdict = "ask" },
  { match = { tool = ["edit", "write", "patch"], path = ["Cargo.lock", ".github/**", "**/*.pem"] }, verdict = "ask" },
  { match = { tool = "fetch", host = "*.github.com" }, verdict = "allow" },
  { match = { tool = "mcp", server = "github", mcp_tool = "list_*" }, verdict = "allow" },
]

[egress]
allow = ["docs.rs", "*.github.com"]

[limits]
bash_timeout_s = 120
grep_max_matches = 200

[model]
window = 200000
soft_cap_pct = 60
effort = "high"

[flags]
secret_in_output = "high"
large_change = { lines = 400, files = 20, severity = "medium" }
destructive_shape_observed = true
egress_new_host = "low"
write_outside_git = false

[floor]
acknowledged = ["network-new-host", "privilege"]

[gate]
auto_approve = false

[brief]
also = ["AGENTS.md"]

[budget]
session_usd = 5.0
month_usd = 50.0
```

## Top-level keys

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enforce` | true or false | `false` | Deny stops a call and ask pauses it. The command line option `--enforce` also turns it on. |

The sections are `[tiers]`, `[egress]`, `[limits]`, `[model]`, `[flags]`, `[floor]`, `[gate]`, `[brief]`, `[budget]`, `[[hooks]]` and `[mcp.<name>]`. The sections `[team]`, `[context]`, `[precedent]`, `[sensors]` and `[lessons]` (`enabled`, `since_days`) are accepted and are read by other parts of GovRun. `[sensors]` takes `enabled` and `budget_secs`.

If `enforce = true` and the rule list is empty, every call is allowed, and GovRun warns about it.

## `[tiers]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rules` | list of rules | the built-in rules | Checked top to bottom. The first match decides. |

Leaving out `[tiers]`, or leaving out `rules`, keeps the built-in rules. Only an explicit `rules = []` removes them. The only key allowed under `[tiers]` is `rules`.

The built-in rules deny a shell call of the shapes `Privilege`, `NetworkExec`, `PipedExec` or `HistoryRewrite`; ask for a shell call of the shapes `Delete`, `ForceDelete`, `WriteOutsideWorkspace`, `ForcePush`, `Amend`, `Discard`, `GitConfig` or `Publish`; ask for an edit or write to `Cargo.lock`, `.github/**` or `**/*.pem`; and allow `fetch`. In observe mode, the default, these denies and asks are only recorded (`would block`, `would ask`) and the call runs; they refuse or pause only under `enforce`. `govrun init` writes them commented out, so a new repository has no rules of its own.

**Built-in rules and `s`**

- The audit names them `built-in rule N`, also when a repository file carries the same rule.
- `s` on a built-in ask for `ForcePush`, `Amend`, `Delete`, `ForceDelete` or `WriteOutsideWorkspace` keeps the allow for that kind of command for the session.
- When the command names its target, the grant is scoped to it: `bash:ForcePush@origin/main`, `bash:Delete@src/gen/`. A later call is allowed only when every target it has is covered: a branch matches exactly, a path ending in `/` covers what is under it. A target the words do not settle (a variable, a glob, a `cd`, a link) is never covered.
- `ForcePush@origin/release` also covers deleting that branch (`git push origin :release`, `git push -d origin release`).
- A remote rewritten in an earlier call is not seen: the grant names the remote as the repository knows it. A rewrite on the same line leaves the push unsettled.
- A delete path with `..`, or on a line where another command can write files, is never covered. A link made by a background job between the check and the run is not seen.
- A target no scope can hold (`rm -rf ..`) is allowed once by `s`; nothing is kept.
- `Discard`, `GitConfig` and `Publish` ask every time.
- A repository's own rule is never loosened by `s`; it needs `p`.
- A file from an earlier `govrun init` keeps its deny for `ForcePush` and `HistoryRewrite`: it still denies. `govrun doctor` names it; remove `[tiers]` to use the built-in asks.
- Plain `git push` and `git commit` carry no shape and never asked; the safety floor asks once per new host.

### A rule

| Key | Type | Required | Meaning |
|---|---|---|---|
| `match` | table | yes | What the rule applies to. An empty table matches every call. |
| `verdict` | `"allow"`, `"ask"` or `"deny"` | yes | The answer. The word is not case sensitive. |
| `reason` | string | no | Shown with the verdict. |

### `match`

Every key you give must match. Each key takes one string or a list of strings; a list matches if any entry matches. An empty list is an error: leave the key out instead.

| Key | Matches | Notes |
|---|---|---|
| `tool` | The tool name | `read`, `edit`, `write`, `patch`, `glob`, `grep`, `lsp`, `bash`, `test`, `job`, `fetch`, `todo`, `search`, `decide`, `ask_user`, `remember` or `mcp`. Not case sensitive. A `remember` call names one path, the memory journal (`.govrun/memory/journal.jsonl`). An unknown name is an error. A `bash` rule also judges a job's start (`job start` runs a bash command) and a `test` run (it runs the test command as bash). A `patch` is edits and writes: a rule naming `edit` or `write` also judges a patch, and a rule naming only `patch` judges patches alone. Your `/permissions` setting and decision-model exclusions for `edit` and `write` reach a patch too, the strictest holding. A patch is decided once: each of its files is matched on its own and the strictest answer (deny, then ask) stands for the whole patch. |
| `path` | The files the call targets | Globs relative to the workspace, written with `/`. A glob does not cross a `/` with `*`; use `**`. A path outside the workspace is matched as an absolute path with one leading slash, for example `/etc/**`. Matching ignores case on macOS and Windows. |
| `shape` | The class of a shell command | One of the shapes below. A rule matches if any listed shape is present. Only `bash` calls have shapes. |
| `host` | The host a call reaches | An exact host, or `*.suffix` for any subdomain. Not case sensitive. |
| `server` | An MCP server name | MCP calls only. |
| `mcp_tool` | An MCP tool name | MCP calls only. `*` matches any run of characters. |

A shell call carries no file paths, so `path` rules do not see the files a shell command writes. Use `shape` rules for shell commands.

### Shapes

`Delete`, `ForceDelete`, `ForcePush`, `HistoryRewrite`, `Amend`, `Discard`, `GitConfig`, `Publish`, `WriteOutsideWorkspace`, `Privilege`, `PackageInstall`, `NetworkExec`, `PipedExec`, `Formatter`, `Test`, `Build`, `Read` and `Unknown`. The spelling is exact, with capital letters. `PipedExec` is text piped into a shell, or a shell reading a script file or standard input. `ForcePush` is a forced, mirrored or deleting push (`--force`, `+ref`, `--mirror`, `--delete`, `:ref`), a push through `xargs`, or a `git -c` setting that can change a push. `HistoryRewrite` is `git filter-branch`, `filter-repo`, `reflog expire` and `gc --prune=now`. `Amend` is `git commit --amend` and `git rebase`. `Discard` is `git reset --hard`, `git checkout .` and `git clean -f`. `GitConfig` is a `git config` write to `alias.*`, `push.*`, `remote.*.push` or `remote.*.mirror`, or a git alias or unknown subcommand. `Publish` is `npm`, `pnpm`, `yarn` or `cargo publish`, `gem push`, `twine upload` and `pip upload`.

## `[egress]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `allow` | list of strings | empty | Hosts the repository proposes. Exact names or `*.suffix`. |

This list is a proposal: it applies only after you confirm it once for this repository with `/egress confirm` (see [the security model](security-model.md#the-safety-floor)). Once confirmed, the safety floor reads it beside your own `[egress] allow`: a shell command that sends data to a host not on it asks (the `network-new-host` category). This list never opens a private, loopback, link-local or metadata address to `fetch`, nor a private, link-local or metadata address to a shell command (the `network-private-host` category, asked every time): such an address is reachable only when your own `[egress] allow` list in the user configuration names it. A repository's list never does. For other hosts, `fetch` follows your own configuration, the `[web]` setting and your own `[egress]` list (see the configuration reference). A repository's list does not stand in for them, so a repository cannot open the web beyond what you set.

An entry that is a wildcard over a public suffix, such as `*`, `*.com`, `*.io`, `*.co.uk` or `*.github.io`, is an error naming the entry.

## `[limits]`

Each key is optional. A key you leave out keeps the built-in value. An unknown key is an error.

| Key | Type | Built-in value | Meaning |
|---|---|---|---|
| `read_max_bytes` | integer | 262144 | The most bytes `read` returns. |
| `outline_threshold_lines` | integer | 400 | Files longer than this are shown as an outline first. |
| `read_window_lines` | integer | 200 | Lines per read window. |
| `grep_max_matches` | integer | 200 | The most matches `grep` returns. |
| `glob_max_entries` | integer | 500 | The most entries `glob` returns. |
| `grep_timeout_s` | integer | 10 | Seconds before `grep` stops. |
| `bash_timeout_s` | integer | 120 | Seconds before a shell call stops. |
| `bash_output_cap` | integer | 65536 | The most bytes of shell output kept. |
| `fetch_max_bytes` | integer | 1048576 | The most bytes `fetch` reads. |
| `fetch_timeout_s` | integer | 30 | Seconds before `fetch` stops. |
| `call_deadline_s` | integer | unset | The longest one model call may take, in seconds. It only lowers the user's `[limits] call_deadline_s` (see [configuration](configuration.md#limits)). |
| `jobs` | integer | unset | Jobs one session may run at once. It only lowers the user's `[limits] jobs` (default 8, see [configuration](configuration.md#limits)). |

A value past the largest allowed is clamped to it, with one warning: a day (86400) for the three timeouts, 64 MiB for `bash_output_cap`, 1 GiB for `read_max_bytes` and `fetch_max_bytes`, and 1,000,000 for the line and count keys.

## `[model]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `window` | integer | the model's window from the catalog | The context window. Set it for a model the catalog does not list. |
| `soft_cap_pct` | integer, 0 to 255 | 60 | The compaction point, as a percent of the window: older turns are folded into a summary past it. |
| `effort` | `"low"`, `"medium"`, `"high"` or `"max"` | unset | Reasoning effort. Unset leaves the provider's default. A model that cannot map the level is sent nothing. The words are lower case. |
| `provider` | string | unset | The provider the repository proposes. |
| `model` | string | unset | The model the repository proposes. |

A `provider` or `model` here is a proposal. The welcome card shows `repository proposes <model> · /model confirm`, and your own model runs until you confirm it once for this repository with `/model confirm`. The confirm is saved in your config, with a digest of the proposal, so a changed choice needs a new confirm, and the audit gets a row. A model you pick yourself with `/model` is already yours and needs no confirm. `/egress confirm` is a separate command for the repository's hosts and floor acknowledgements.

A repository cannot choose the environment variable that holds the key. A `key_env` entry in this file is ignored, with a warning.

## `[flags]`

Flags are recorded in the audit and shown. They never block a call. Each flag takes `true` or `false`, a severity word (`"low"`, `"medium"`, `"high"` or `"critical"`), or a table with `enabled` and `severity`. A severity word turns the flag on at that severity.

| Key | Default | Meaning |
|---|---|---|
| `secret_in_output` | on, `high` | GovRun redacted one or more secrets in a tool's output. |
| `large_change` | on, `medium`, `lines = 400`, `files = 20` | One call changing more than `lines` lines, or a task that changed more than `files` files. The table also takes `lines` and `files` as non-negative integers. |
| `destructive_shape_observed` | on, `high` | In observe mode, a destructive shell shape ran. A write outside the workspace alone (`WriteOutsideWorkspace`) is not one: the floor judges it. A write in the system temp folder is no write outside, and a plain delete of a temp file the session wrote is no delete. The severity is used when a rule would have denied it; other destructive runs are `medium`. |
| `egress_new_host` | on, `low` | The first `fetch` to a host in a task. |
| `write_outside_git` | on, `low` | An edit or write outside any git repository. |

## `[floor]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `acknowledged` | list of category names | empty | Ask-tier floor categories this repository proposes to let through to the normal gate. |

Allowed names: `privilege`, `attack-tools`, `persistence`, `destructive-outside`, `network-new-host`. Naming a block-tier category, `opaque-command`, `harness-config`, `secret-read`, `network-private-host`, `nested-agent` or an unknown name is an error. Like `[egress] allow`, this list applies only after you confirm it once for this repository with `/egress confirm`; `govrun doctor` shows it as proposed, not applied, until then. Your own `[floor] acknowledged` in the user config applies in every repository. The acknowledgements in force are recorded at the start of each task.

## `[gate]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `auto_approve` | true or false | unset (on) | The gate answers `ask` verdicts from policy rules and the app with `allow`. Unset, your own `[gate] auto_approve` decides, else it is on; your own `false` wins over this file's `true`. A hook's ask, and an `rm -rf`, force push, publish or discard the gate can see (a shell call, or an MCP argument, a `command` string read with its `args`), ask you ([the list and its limits](security-model.md#auto-approve)). What an interpreter builds at run time is not seen. An MCP tool that no rule decides is answered `allow` too. It never touches a `deny` or the floor's other asks. `govrun --manual` turns it off and `govrun --auto` on for one run. Auto-approve answers rule asks; a question the agent asks you is still shown and waits. It never widens a `deny`: a rule that denies still denies with `auto_approve` on. |

## `[team]`

Subagents: an agent calling agents. The top agent is level 0, its child level 1; the default allows three layers below it. Only children in the same process (the default) start their own.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | true or false | `true` | Off: no agent tools, every spawn refused. |
| `max_depth` | integer | `3` | The deepest level a child may sit at. A child one level deeper is refused: `too deep: … ([team] max_depth raises it)`. A child at the limit gets no tool that starts agents. |
| `max_concurrent` | integer | `6` | Children running at once, across the whole tree. |
| `child_budget_pct` | 0 to 100 | `40` | A child may spend at most this share of what its parent has left. |
| `allow_session` | true or false | `true` | A child may run as a separate `govrun run` process. Such a child cannot start agents of its own; its level travels in `GOVRUN_CHILD_DEPTH` for the audit. |
| `default_tools` | list of tool names | `["read", "glob", "grep"]` | The tools a child gets when the call names none. |
| `max_nodes` | integer | `16` | Nodes one plan may have. |
| `mail_max_chars` | integer | `4000` | Characters one message between agents keeps. |
| `board_max_entries` | integer | `64` | Keys the shared board holds. |
| `max_handoffs` | integer | `3` | Handoffs in a row. |
| `max_restarts` | integer | `8` | Steering turns a finished child may be given by mail. |

The budget math: each level takes 40 % of what the level above has left, so with a $1.00 session a level-1 child gets at most $0.40, level 2 $0.16, level 3 $0.064. Every key here overrides the default.

## `[decision]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `model` | decision model id | unset | The decision model beside the LLM (see [Models](models.md#the-decision-slot)). One named here is not asked anything until you run `/decide confirm` once for this repository. |
| `delegate` | `false` only | unset | `false` keeps every decision model in annotate in this repository: it may show its reading on an ask, never answer one. |

A repository cannot turn delegation on or widen it. `delegate = true`, `delegate = "low"`, `min_confidence`, `exclude` or a `[decision."<id>"]` table in a repository's policy is an error. Those are set in your user config only, from the delegation card or `/decide delegate`. `key_env` here is ignored with a warning.

## `[brief]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `also` | list of file names | `["AGENTS.md", "CLAUDE.md", "GEMINI.md"]` | Project instruction files read beside `.govrun/brief.md`. `[]` turns them off. |

Names must be plain file names, with no folder part. Only `.md` and `.txt` files are read, and a file the floor treats as a secret is skipped with a warning.

## `[budget]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `session_usd` | positive number | unset | Spend limit for one session, in dollars. |
| `month_usd` | positive number | unset | Spend limit for a month, in dollars. |

The repository's limits tighten the user's own limits. The lower of the two applies, and the user cannot raise a repository limit during a session.

## `[[hooks]]` and `[mcp.<name>]`

A repository can define hooks and MCP servers. They do nothing until you approve them (`govrun hook approve`, `govrun mcp approve`), and a definition that changes after approval is not approved again until you approve it again.

A hook has these keys:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | required | 1 to 32 characters from `a-z`, `0-9`, `_` and `-`. |
| `event` | string | required | `before_tool`, `after_tool`, `task_start`, `task_end` or `ask`. |
| `match` | table | every call | The same keys as a rule's `match`. |
| `command` | list of strings | required | The program and its arguments. Never a shell line. |
| `timeout_ms` | integer | 5000 | Time limit. Never more than 30000. |
| `env` | list of strings | empty | Names of variables passed from your environment. |

An MCP server has `command` (the program and its arguments), `env` (names of variables to pass) and `tools` (name globs; empty offers all). A remote server has `url` in place of `command` (https, or plain http only to this machine) and `headers_env` (names of variables sent as headers; see the configuration reference) in place of `env`. The server name is 1 to 32 characters from `a-z`, `0-9`, `_` and `-`. A remote server's approval covers its URL and its header names: another URL, or another variable, needs a new approval. You can turn a repository's server off for yourself with `/mcp disable <name>`; that is kept in your user config, never in this file.

```toml
[[hooks]]
name = "lint"
event = "after_tool"
match = { tool = ["edit", "write"] }
command = ["./scripts/lint-changed.sh"]
timeout_ms = 10000

[mcp.github]
command = ["github-mcp-server", "stdio"]
env = ["GITHUB_TOKEN"]
tools = ["list_*", "get_*"]

[mcp.tickets]
url = "https://mcp.tickets.example/mcp"
headers_env = ["TICKETS_TOKEN"]
```

## Who can change the policy

The model cannot. A write to `.govrun/` by the agent's tools, or a shell command that changes the policy, is stopped by the `policy-tamper` floor category in every mode. The one change GovRun makes itself is when you answer an ask with `p`: it shows the rule, and writes it only after you confirm from your keyboard.
