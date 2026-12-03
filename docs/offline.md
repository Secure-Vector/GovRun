# Offline and air-gapped

GovRun can run with a local model through Ollama, no web tools and no phone approvals. This page says what can leave the machine, which setting stops each thing, and how the claim is checked. It says nothing the code does not do.

## What leaves the machine, and when

| What | Where it goes | When | The switch |
|---|---|---|---|
| Model calls | The one host your model's provider is pinned to: the catalog's host, this machine, or a host on your `[egress] allow` list | Every turn | Pick a local Ollama model. Ollama's address is `OLLAMA_HOST`, `127.0.0.1:11434` by default |
| `fetch` | The public site the model names. Private and local addresses are refused unless the address is written on your `[egress] allow` list | Only when the policy lets the call run | `[web] fetch` asks per site by default (`"deny"` refuses new sites); a deny rule on tool `fetch` in `.govrun/policy.toml` refuses it in enforce mode |
| `search` | The search provider you configured. Under `auto`: Brave or Tavily when its key is set, otherwise DuckDuckGo and Wikipedia | Only when the tool exists | `[search] provider = "off"` removes the tool |
| Phone approvals (ntfy) | The push server in `[remote] url` | Only when enabled and a `url` is set | `[remote] enabled = false`, the default |
| The SecureVector app | Loopback only: port 8741, or `GOVRUN_APP_URL` | When the app is running | No switch; loopback only |
| Probes and a route pick | A TCP connect to `127.0.0.1:11434` when setup, `/model` or `govrun doctor` looks for Ollama; a `GET /health` on the app's loopback address; a UDP `connect` to a documentation address (192.0.2.1, 2001:db8::1) that sends nothing | The Ollama check on those commands; the health check at every start, which no setting turns off; the UDP connect when the floor checks an IP address in a shell command | None needed: none of them leaves the machine |
| The npm installer | GitHub, to fetch the binary | At install time only | `GOVRUN_SKIP_DOWNLOAD=1` with the binary already on `PATH` |
| The price file | The GovRun repository on GitHub, or your `[prices] url` | Only when you run `govrun prices check` | Do not run it. Under the offline profile it refuses with one line and sends nothing |

The `lsp` tool works offline when a language server is installed; it starts a local process and sends nothing over the network.

Prices are built into the binary; `govrun prices check` reads newer ones only when you run it, and never under the offline profile. There is no `govrun update` command and no telemetry.

## The offline profile

In your own `config.toml` (the folder is in the [configuration reference](configuration.md#where-the-file-is)):

```toml
[search]
provider = "off"             # the search tool is removed

[web]
fetch = "ask"                # fetch asks once per site, see the policy below

[remote]
enabled = false              # no ntfy

[launcher]
enabled = false              # no other engines offered
```

There is no `[egress]` list, so no extra host is trusted. The catalog has no Ollama entries: Ollama reports the model's context length when GovRun connects, and the model name is whatever `ollama list` shows. Use your own.

In `.govrun/policy.toml`, pick the local model and put a deny rule for `fetch` ahead of the default allow rule:

```toml
enforce = true

[model]
model = "qwen3:8b"          # any model you have pulled into Ollama

[tiers]
rules = [
  { match = { tool = "fetch" }, verdict = "deny", reason = "offline: no web fetch" },
  # the other rules from `govrun init` follow
]
```

What each line does: `[model] model` names an Ollama model, so the model calls go to the local Ollama (first row of the table; `govrun --model <name>` does the same for one run); `provider = "off"` removes `search` (third row); `fetch = "ask"` and the deny rule stop `fetch` (second row); `enabled = false` under `[remote]` sends nothing to a phone (fourth row); `enabled = false` under `[launcher]` keeps the other engines out of the launch form. `enforce = true` makes the deny stop the call instead of only recording it.

A decision model (`[decision] model`, see [Models](models.md#the-decision-slot)) is not used under this profile, a local Ollama model with `[search] provider = "off"`: the session starts without it and says `decision model off: offline profile`, and `/decide model <id>` says the same.

## Installing without the network

Unpack `govrun-v<version>-<target>.tar.gz` from a GitHub Release (check it against `SHA256SUMS`) and put `govrun` on `PATH`.

With npm, install from a package tarball you copied over and set `GOVRUN_BINARY_PATH` to the unpacked binary; the installer copies it in and downloads nothing. Have Ollama installed and the model pulled before you go offline.

## What this does not cover

- Other engines (Claude Code, Codex, Gemini CLI, OpenCode) run through the launcher with their own network behaviour. Leave the launcher off.
- A shell command the agent runs is checked by the safety floor: a new host asks, and the egress list is read. There is no operating system sandbox under it in 0.1.0, so a command the floor does not recognise can still open a connection.
- With the SecureVector app running, each tool call goes to it; what the app sends on is set in the app.
- A person at the keyboard can run anything.

## How it is checked

Eval `e22` ("offline profile") writes the profile above into a temporary home and repository and starts GovRun against the harness's fake model, speaking Ollama's wire shape. Every proxy variable and every other base URL points at a counting sink. The fake model asks for a `fetch` of a public site, a `search` and a shell `curl`. The eval asserts that the fetch is denied, the search tool is absent, the curl is asked about and answered no, the sink counts nothing, the app counts at most the one loopback health probe, and `lsof` samples (when `lsof` is installed) show no remote address outside loopback. `fetch`, `search` and ntfy do not use the proxy variables, so the sink cannot see them; the `lsof` samples, taken every half second during the turn, are the real check, and a sample can miss a short connection. A second case lifts the switches: the fetch to the fake's loopback port must appear in the `lsof` samples and the model must be offered `search`, so an empty result in the first case means something. The eval runs on every gate round: `python3 evals/run.py --suite e22`.
