# Configuration reference: `config.toml`

This file is your own GovRun configuration. It applies to every repository you work in, and only you can change it: a repository's policy cannot set anything in it. The repository's settings are in `.govrun/policy.toml` (see the policy reference).

## Where the file is

`config.toml` is in GovRun's configuration folder:

| System | Folder |
|---|---|
| Linux | `~/.config/govrun` |
| macOS | `~/Library/Application Support/govrun` |
| Windows | `%APPDATA%\govrun` |

If the environment variable `GOVRUN_HOME` is set to an absolute path outside the current repository, GovRun uses that folder for its configuration and its data instead. A relative path, or one inside the repository, is ignored, because the model's tools could write there. `govrun doctor` says when it ignores the value.

A missing file is not an error: GovRun uses the defaults. A file that does not parse, holds a key GovRun does not know, or has a value of the wrong type stops GovRun at startup. It prints the file and the TOML error and exits with code 2, rather than running without your `[budget]`, `[web]` and `[egress]` settings. `govrun config` shows the settings and can change one.

## How keys reach GovRun

Provider keys and search keys are read from environment variables only. They are never read from this file and GovRun never writes them to disk.

| Variable | Used for |
|---|---|
| `ANTHROPIC_API_KEY` | The Anthropic provider. `ANTHROPIC_BASE_URL` changes its address. |
| `OPENAI_API_KEY` | The OpenAI and OpenAI-compatible providers. `OPENAI_BASE_URL` changes the address. |
| `BRAVE_API_KEY`, `TAVILY_API_KEY` | The `search` tool, unless `[search] key_env` names another variable. |
| `GOVRUN_GLYPHS` | The glyphs the screen draws. `ascii` draws only ASCII on any terminal (faces, borders, rules and markers included); `half` or `quadrants` pick the mascot's block glyphs. Not a key. |

A provider key is sent only to the provider's own host, to this machine, or to a host on your `[egress] allow` list. The programs the agent runs get a cleared environment. A variable whose name is `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GOOGLE_API_KEY` or `DATABASE_URL`, or ends in `_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`, `_APIKEY`, `_PASS` or `_CREDENTIALS`, is never passed to them.

## Top-level keys

| Key | Type | Default | Meaning |
|---|---|---|---|
| `default_model` | string | unset | The model to use when you do not pick one. |
| `default_engine` | string | unset | One of `govrun`, `claude-code`, `codex`, `gemini`, `opencode` (`open-code` is read too). `govrun` is GovRun's own harness. |

```toml
default_model = "claude-sonnet-5"
default_engine = "govrun"
```

## `[model]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `key_env` | string | the provider's variable | The environment variable that holds the provider key for GovRun's own harness. Capital letters, digits and `_`, ending in `_KEY`, for example `MY_API_KEY`. Another name is ignored with a warning. |

Only this file sets the key variable. A `key_env` in a repository's policy is ignored with a warning, so a cloned repository cannot pick which key is sent.

```toml
[model]
key_env = "MY_API_KEY"
```

## `[decision]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `model` | string | none | The decision model beside the LLM: a `[[decision]]` catalog id (`jev-latest`, `jev-preview`, `gpt-6-luna`). A repository's policy may set it too, and the policy's wins. |
| `key_env` | string | the row's variable | The variable its key is read from, same rule as `[model] key_env`. Your own config only: in a repository's policy it is ignored with a warning. |
| `checkpoint` | bool | `true` | After each turn, one score question, `done against the task?`, shown as a `checkpoint:` line; nothing acts on it. `false` turns it off. Your own config only. |
| `tool` | bool | `true` | Offers the agent the `decide` tool while a decision model is picked. `false` withholds the tool; `/decide` stays yours. Your own config only. |

`/decide model <id>` and `/decide off` write `model` here. The LLM is still required; see [Models](models.md#the-decision-slot).

```toml
[decision]
model = "jev-latest"
```

## `[app]`

How GovRun reaches the SecureVector app when it is running.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `host` | string | `"127.0.0.1"` | The app's address. |
| `port` | integer | unset | The app's port. |

```toml
[app]
host = "127.0.0.1"
port = 8787
```

## `[sensors]`

Your override of the repository policy's `[sensors]` table. Each key you set here wins.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | true or false | on | `false` turns off the checks that run after edits. The guides and the repository map stay. |
| `budget_secs` | positive integer | 60 | The most seconds the sensors may use for one tool result. |

```toml
[sensors]
enabled = false
```

## `[ollama]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `num_ctx` | integer | unset | The context window sent to Ollama. Unset keeps the provider's small default, so a 16 GB machine does not swap. |

```toml
[ollama]
num_ctx = 16384
```

## `[models."<id>"]`

Your corrections to a catalog model, one table per model id. `/model cost update <id> <in> <out> [<cache read> <cache write>]` writes it (atomically, the rest of the file kept) and `/model cost reset <id>` removes the prices again; you can also edit it by hand. Prices are USD per 1M tokens and take effect from the next model call.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `input_per_mtok` | number | the catalog's | Input price. Above zero. |
| `output_per_mtok` | number | the catalog's | Output price. Above zero. |
| `cache_read_per_mtok` | number | the catalog's | Cache read price. Zero or more. |
| `cache_write_per_mtok` | number | the catalog's | Cache write price. Zero or more. |
| `source_url` | string | unset | `config` for a price you set. |
| `source_date` | string | unset | The day you set it, YYYY-MM-DD. `/model cost show` prints it as `source: your config, <date>`. |
| `base_url` | string | the catalog's | The endpoint of an OpenAI-compatible provider's model (DeepSeek, Mistral, Groq, ...), for example a local proxy. It must be https unless the host is loopback, and the key still goes only to the catalog's host, loopback, or a host in `[egress].allow`. |

An id the catalog does not list is ignored. Only this file sets these: a repository's policy can set neither a price nor an endpoint. The catalog's prices are what each provider charges for its model, not GovRun's, read from the provider's public page on the date `govrun models` shows, and subject to change.

```toml
[models."claude-sonnet-5"]
input_per_mtok = 3.0
output_per_mtok = 15.0
cache_read_per_mtok = 0.3
cache_write_per_mtok = 3.75
source_url = "config"
source_date = "2026-10-07"
```

## `[prices]`

Where `govrun prices check` reads the price file, and whether it may check on its own. Only this file sets it; a repository's policy with a `[prices]` table is refused.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `url` | string | the price file in the GovRun repository | Another address for the price file, for example a mirror. https only, no user name or password. |
| `refresh` | `"off"` or `"weekly"` | `"off"` | `off`: prices are read only when you run the command. `weekly` is accepted but not acted on in this version: nothing checks on its own. |

The prices you apply are written to `prices.toml` beside `config.toml` (owner-only; the file it replaces is kept as `prices.prev.toml`, and `govrun prices reset` puts it back). Each entry carries only the four prices of a model GovRun ships, its source address and date, and when it was read. Any other key (an endpoint, a key variable, a model setting), an unknown model, a price of zero where the built-in is not, or a source that is not https makes GovRun ignore the whole file and use the built-in prices; `govrun prices show` names the problem. Your own `[models."<id>"]` prices above still win over it.

```toml
[prices]
refresh = "off"
```

## `[egress]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `allow` | list of strings | empty | Hosts you let the `fetch` tool reach without asking, that a provider key may reach besides its own host, and that shell commands (`curl`, package installs, `git clone` and `git fetch`) reach without the safety floor asking. Exact names or `*.suffix`. |
| `confirmed` | list of strings | empty | Written by `/egress confirm`: the repositories whose proposed `[egress] allow` and `[floor] acknowledged` apply. |

Only this file can widen the list a provider key may reach. A repository's `[egress]` list cannot.

A wildcard over a public suffix, such as `*`, `*.com`, `*.io`, `*.co.uk` or `*.github.io`, is an error naming the entry. Name the hosts instead.

```toml
[egress]
allow = ["docs.rs", "*.rust-lang.org", "github.com", "registry.npmjs.org", "pypi.org"]
```

## `[floor]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `acknowledged` | list of category names | empty | Ask-tier safety floor categories you let through to the normal gate in every repository: `privilege`, `attack-tools`, `persistence`, `destructive-outside`, `network-new-host`. |

A repository's policy can propose hosts (`[egress] allow`) and floor acknowledgements (`[floor] acknowledged`). Nothing it proposes applies until you confirm it once for that repository with `/egress confirm`; until then the welcome and `/egress` show what it proposes, and `govrun doctor` lists it as proposed, not applied. If the repository changes what it proposes, you confirm again. Your own config always applies.

## `[workspace]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `read` | list of paths | empty | Folders the agent may read and list besides the repository. `~/` stands for your home folder. Writes stay inside the repository; a shell write to one of these folders is refused by the safety floor (`write-outside`), and only the system temp folder is exempt. |

Relative paths are dropped. The file system root and your home folder itself are refused, because they hold keys and other tools' state.

```toml
[workspace]
read = ["~/code/shared-docs", "/srv/data"]
```

## `[[hooks]]` and `[mcp.<name>]`

Your own hooks and MCP servers. They have the same keys as the ones a repository can define (see the policy reference), and yours are trusted: they need no approval. Manage them with `govrun hook` and `govrun mcp`.

```toml
[[hooks]]
name = "notify"
event = "task_end"
command = ["./notify.sh"]
```

An MCP server is either a program GovRun starts over stdio, or a remote server it reaches over HTTP:

| Key | Type | Meaning |
|---|---|---|
| `command` | list of strings | The program and its arguments, never a shell line. Set this or `url`. |
| `env` | list of strings | Names of variables passed from your environment to the program. |
| `url` | string | A remote server's endpoint, spoken to over Streamable HTTP (the older HTTP+SSE transport when the server offers only that). https only; plain http only to this machine (`localhost`, `127.0.0.1`, `::1`). No user name or password in it. |
| `headers_env` | list of strings | Names of variables sent as request headers to a remote server. A name ending in `_TOKEN` or `_KEY` becomes `Authorization: Bearer <value>` (at most one such name); any other becomes a header named as the variable, carrying its value. Only the names are written anywhere; a missing variable stops the server with its name. |
| `tools` | list of strings | Offer only tools matching these globs (`*` any run of characters). Empty offers all. |
| `enabled` | true or false | `false` keeps the definition and starts nothing (`/mcp disable`). Default on. |
| `proposed` | true or false | `true` for a server the agent added from a session. Written by GovRun, removed when you approve the server. |

```toml
[mcp.files]
command = ["npx", "-y", "some-files-server"]
env = ["FILES_ROOT"]

[mcp.docs]
url = "https://mcp.docs.example/mcp"
headers_env = ["DOCS_TOKEN"]
tools = ["search_*"]
```

A remote server's host is pinned for that server alone: its address is resolved once when it starts, redirects are never followed, and TLS is always checked. Its calls go through the gate as tool `mcp` with the host on the audit's destination row, and show on screen as `mcp <server> · <tool>`. `/mcp add`, `/mcp remove`, `/mcp enable` and `/mcp disable` (see the commands reference) write this section for you.

### MCP servers the agent proposes

**From a session.** The agent may run `govrun mcp add …` itself:

- It asks first (`harness-config`), naming the command and the package or URL.
- Auto-approve never answers it; `s` is not offered.
- `n` writes nothing. `y` writes `[mcp.<name>]` with `proposed = true`.
- A proposed server offers no tools and never starts.
- The welcome and `/mcp` show `proposed by the agent · /mcp approve <name>`.

**Hooks too.** `govrun hook add …` from a session is recorded the same way: it does not run until `/hooks approve <name>` (or `govrun hook approve <name>`); it runs from the next session.

**Only what you saw.** An approval is refused when the definition changed since the agent proposed it. From a session only `approve <name>` of one item the agent proposed goes ahead; `--yes`, a bulk approval and a repository's definitions are for your own terminal. Each approval is an audit row.

**Approve it.** `/mcp approve <name>` in the session starts it there, no restart. `govrun mcp approve <name>` in a terminal works too; a running session starts it on `/mcp approve <name>`, a new one at start. The agent's own `govrun mcp approve` is another `harness-config` ask.

The agent's `govrun` call goes ahead only when it is the command alone (no `;`, `&&`, pipe or redirect); anything else is refused by `govrun` itself.

## `[ui]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `mouse` | true or false | on | `false` never captures the mouse, so the terminal's own text selection works. Setting `GOVRUN_NO_MOUSE` to `1`, `true` or `on` does the same for one run. |
| `theme` | `"dark"`, `"light"` or `"auto"` | `"dark"` | `auto` reads the terminal's `COLORFGBG` variable, and uses dark when it is not set. |
| `creatures` | any | none | Retired: children on the agents strip show as Guardians. The key is accepted and ignored so an old config still loads; `govrun doctor` warns while it is set. |
| `governance` | `"open"` or `"closed"` | `"open"` | The governance drawer at session start. Open, it shows beside the transcript where the terminal is at least 100 columns wide; narrower, it stays closed until `g`. Pressing `g` writes this key: `closed` when it hides the drawer, `open` when it shows it. Only your user config sets it, never a repository's policy. `GOVRUN_DRAWER=closed` (or `open`) sets it for one run and leaves the saved choice alone. |

```toml
[ui]
mouse = false
theme = "auto"
governance = "closed"
```

## `[notify]`

A bell and a desktop notification when a turn ends or an approval waits.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `bell` | true or false | `true` | The terminal bell. |
| `desktop` | true or false | `true` | A desktop notification with the GovRun mascot, at most one every 2 seconds. |
| `after_seconds` | integer | `10` | A turn shorter than this ends silently; `0` rings every turn. |

Inside a SecureVector app tile nothing rings; the app notifies. `govrun config notify on|off` or `/notify on|off` sets `bell` and `desktop` together.

- **macOS:** a small notifier app GovRun builds once in its data folder; a click brings your terminal forward.
- **Linux:** `notify-send` with the mascot icon; a click dismisses it.
- **Windows:** a PowerShell toast with the mascot; a click dismisses it.

```toml
[notify]
desktop = false
after_seconds = 30
```

## `[voice]`

Speech to text in the harness (`/voice`), run on this machine. Only your user config sets it.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | true or false | `false` | Voice on. `/voice` writes it. |
| `mode` | `"hold"` or `"tap"` | `"hold"` | `"hold"` (`/voice on`): hold Space a moment and it starts listening. `"tap"`: tap Space to start, tap again to send. |
| `auto_submit` | true or false | `false` | Hold mode: send what was said on its own when it has three words or more. |

The model, OpenAI's Whisper base.en, is downloaded once after you say yes and kept in `<data dir>/models`; `govrun voice remove` deletes it.

## `[gate]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `auto_approve` | true or false | unset (on) | `false` turns auto-approve off in every repository, whatever its policy says. `true` turns it on where the repository's `[gate] auto_approve` does not set it. `govrun config auto on\|off` writes it. |

`--manual` and `--auto` beat it for one run; what still asks is in [the security model](security-model.md#auto-approve).

## `[extensions]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `approved` | list of strings | empty | Hashes of the repository hooks and MCP servers you approved. |
| `disabled` | list of strings | empty | Repository MCP servers you turned off here with `/mcp disable` (a hash of the server's name and the workspace). The repository's policy is never written. |

GovRun maintains this list when you run `govrun hook approve` or `govrun mcp approve`. A definition that changes after approval has a new hash and is not approved until you approve it again.

## `[search]`

Which web search the `search` tool uses.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `provider` | string | `"auto"` | `auto`, `brave`, `tavily`, `searxng`, `keyless` or `off`. |
| `url` | string | unset | `searxng` only: the instance's base URL. It must be https, or http to this machine, and carry no user name. |
| `key_env` | string | the provider's variable | The name of the environment variable that holds the key (`brave`, `tavily`). Letters, digits and `_`, not starting with a digit. |

`auto` uses Brave when `BRAVE_API_KEY` is set, otherwise Tavily when `TAVILY_API_KEY` is set, otherwise `keyless`, which asks DuckDuckGo's instant answers and Wikipedia's search and needs no key. `off` removes the tool. A bad entry is shown, and the session then has no search. A search query that holds a secret, or is longer than 2000 characters, is refused.

```toml
[search]
provider = "searxng"
url = "https://search.example.org"
```

While search is keyless and no search MCP server is on (one whose name holds `search`), the result begins with `keyless search: instant answers and Wikipedia only · export BRAVE_API_KEY or TAVILY_API_KEY for web results, or /mcp add a search server`, the welcome carries a muted `search: keyless (instant answers and Wikipedia only)` row, and `govrun doctor` prints the same line. A model provider's own hosted search tool (Anthropic's or OpenAI's) is not used.

## `[web]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `fetch` | `"ask"`, `"allow"` or `"deny"` | `"ask"` | `ask` asks once per session for each new host that is not on your `[egress] allow` list; a yes lets later fetches to that host run for the session. `allow` lets `fetch` reach a public site without asking. `deny` refuses a site that is not on your `[egress] allow` list. Any other word is treated as `ask`. Hosts on your `[egress] allow` list never ask. `search` is not affected. |

Private and local addresses are refused whatever this says, unless your own `[egress] allow` list names the address literally. A repository's `[egress]` list never opens one. See the security model.

```toml
[web]
fetch = "allow"   # the default is "ask"
```

## `[checkpoints]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `max_file_mib` | integer, 1 to 4096 | `64` | The largest file, in MiB, the edit and write tools keep a checkpoint of. A larger file is not changed at all (the tool says so and how to proceed), since its change could not be undone. A repository policy's `[checkpoints] max_file_mib` can only lower it. |

Above 64, the session's checkpoint budget grows to hold one such file.

```toml
[checkpoints]
max_file_mib = 128
```

## `[budget]`

Spend limits, in dollars.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `session_usd` | positive number | unset | The most one session may spend. |
| `month_usd` | positive number | unset | The most one month may spend. |

A repository policy can tighten these limits and never loosen them.

```toml
[budget]
session_usd = 5.0
month_usd = 50.0
```

## `[images]`

Images you attach and images the agent reads.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | boolean | `true` | `false` turns off `@image`, Ctrl+V attachments and image reads (`read` then returns one line saying so). |
| `per_turn` | integer | `5` | The most images held in the conversation at once; a new image replaces the oldest with `[image dropped to make room: <name>]`. A message's own attachments past it are not sent and a notice says so. |
| `per_session` | integer | `20` | The most images sent in one session. |

```toml
[images]
per_turn = 3
```

## `[learning]`

The learning record's rating line (see [Commands](commands.md#the-learning-record)). Only your config sets it; a repository's `policy.toml` with a `[learning]` table is refused.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rating` | string | `"on"` | `"off"` hides the proactive line `rate the last task? 1 bad · 2 ok · 3 good · Enter skips`; `/rate` still works. |
| `every` | integer | `10` | Finished tasks between two lines, 1 to 100. The line also waits a day after the last one. |

```toml
[learning]
every = 20
```

## `[limits]`

How GovRun waits out a provider's usage limit, how long one model call may take, and when an idle run is stopped. Only this user config sets `idle_minutes`: a `[limits] idle_minutes` in `.govrun/policy.toml` is refused.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `resume_on_reset` | true or false | `true` | `false` fails the turn when a usage limit is reached. |
| `resume_wait_max` | string | `"6h"` | The longest one wait may last, written as `6h`, `90m` or `45s`. |
| `call_deadline_s` | integer | unset | The longest one model call may take, in seconds. Unset, it follows the request: the time its largest answer takes at 2 tokens a second, at least 20 minutes and at most 6 hours. A call that sends nothing for 90 seconds ends sooner either way. The repository policy's `[limits] call_deadline_s` can only lower it. |
| `jobs` | integer | `8` | How many jobs (`job start`, see `/jobs`) one session may run at once, 1 to 64. Another start is refused with the list of jobs. The repository policy's `[limits] jobs` can only lower it. Output from a running job that the current turn started or read counts as activity for `idle_minutes`; other jobs' output does not. |
| `idle_minutes` | integer or `"off"` | `15` | Minutes with no activity after which an unattended task (`/queue`, `govrun run --queue`) or a sub-agent is stopped, marked `stopped: no activity for 15 min` in the receipt and the audit; the queue moves on and the parent goes on. There is no limit on how long work may run while it is active: a model call, a command still running, a check, a sub-agent or a wait for a provider limit is activity even when silent, and in a headless run an ask nobody answers counts as idle. `0` or `"off"` turns it off; otherwise 1 to 1440. An interactive session has none unless `/limit idle <N>m` sets one for that session. |

```toml
[limits]
resume_on_reset = true
resume_wait_max = "2h"
idle_minutes = 15
```

## `[remote]`

Answering an ask from your phone, off by default. When on, an ask whose origin is listed in `include` is sent to your own topic on a push server that works with ntfy, as a notification with Approve and Deny buttons; the first answer wins, from the phone or from the keyboard. Only this user config sets it: a `[remote]` table in `.govrun/policy.toml` is refused. See [Answering from your phone](security-model.md#answering-from-your-phone) for what leaves the machine.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | true or false | `false` | `true` sends asks. `/remote on` and `/remote off` change it for one session. |
| `channel` | string | `"ntfy"` | The one channel there is. |
| `url` | string | unset | The ask topic's URL. Without it nothing is sent and no connection is opened. |
| `answers_url` | string | `<url>-answers` | The topic the phone posts answers to. `/remote setup` prints a second random topic for it, so the answers have a secret of their own. |
| `token_env` | string | unset | The name of the variable that holds an access token for the server. GovRun sends it on its own requests only, never in a notification. The token itself is never written in the file. |
| `answer_token_env` | string | unset | The name of the variable that holds a second token, one you create with write access to the answers topic only. It is the only token the Approve and Deny buttons carry; unset, they carry none. Must differ from `token_env`. |
| `wait_secs` | integer, 1 to 3600 | `600` | How long a headless `govrun run --queue` waits for an answer from the phone before it denies the ask. |
| `include` | list of strings | `["policy"]` | Which asks are sent: `policy`, `app`, `hook`, `session`. `floor` is refused: safety-floor asks never leave the machine. |

`url` and `answers_url` must start with `https://`; `http://` is accepted only for a server on this machine. `/remote setup` prints these lines with fresh topic names and writes nothing.

```toml
[remote]
enabled = true
url = "https://ntfy.sh/govrun-<32 random characters>"
answers_url = "https://ntfy.sh/govrun-<32 other random characters>"
token_env = "NTFY_TOKEN"
answer_token_env = "NTFY_ANSWER_TOKEN"
```

Anyone who can read the ask topic can answer your policy asks: treat the topic like a password, and prefer a token-protected or self-hosted server.

## `[launcher]`

The launcher (`govrun launch`, or `n` and `/launcher` from the harness). Off by default: plain `govrun` opens the harness alone, and `govrun launch`, `n` and `/launcher` print `launcher is off · govrun config launcher on turns it on`. `govrun doctor` shows `launcher: off (default)`. `govrun config launcher on|off` writes `enabled`; the launcher writes the two widths itself when you drag the rail's or the governance column's edge, or press `[` and `]`.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | true or false | `false` | `true` turns the launcher on, with the other engines (Claude Code, Codex, Gemini CLI, OpenCode) in its form. `GOVRUN_LAUNCHER=1` turns it on for one run; `GOVRUN_LAUNCHER=native` opens it with the native harness alone. |
| `governance` | `"open"` or `"collapsed"` | `"collapsed"` | How the governance column starts. `GOVRUN_GOVERNANCE` overrides it for one run. |
| `rail_width` | integer, 16 to 60 | by terminal width | The rail's width in columns. Absent: 20 under 100 columns, 32 to 139, 40 from 140. |
| `governance_width` | integer, 24 to 60 | by terminal width | The governance column's width. Absent: 32 from 120 columns, 36 from 140. |

A width the terminal has no room for gives way, the column first and then the rail, so the panes keep at least 54 columns (84 beside a harness tile); under 100 columns the rail and under 120 the column take their defaults as before. A double-click on an edge puts that side back to its default and removes its key.

```toml
[launcher]
rail_width = 24
governance_width = 48
```
