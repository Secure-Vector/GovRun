# Behaviour rules

Behaviour rules are fixed checks on what the agent does: a tool call, an edit, or how a turn went. Each one has a fixed trigger and a fixed response. No model judges them. They catch common model mistakes: tampered tests, bypassed checks, claims with no test run, and loops.

Every rule is on by default. Set one in your config, or in a repository's `.govrun/policy.toml`:

```toml
[behaviour]
test-tamper = "block"   # off, note, ask, block or stop
dep-add = "off"
```

The responses, from the loosest to the strictest:

- `note`: a muted line in the transcript and the audit, and a line the model reads with its next request.
- `ask`: an approval ask, like a policy ask, with the rule named. `s` and `p` do not silence it; your config does.
- `block`: the call is refused and the model is told why.
- `stop`: the turn ends with a stop note.

Your setting stands. A repository can make a rule stricter, never looser: its setting applies only when it is stricter than yours, and a looser one is ignored with a warning. Asks and blocks apply in every mode, like the safety floor, and the floor is checked first: a call the floor already decided gets no behaviour row.

Every trigger writes an audit row `behaviour:<id>` with what it saw (the file, the command, the count, never a secret), and the call's row in the governance column names the rule after its verdict, for example `edit · tests/auth.rs · asked · test-tamper`. `/behaviour` lists the rules, their settings and today's trigger counts.

| Rule | What it catches | Default |
|---|---|---|
| `test-tamper` | While the task or goal mentions test, tests, passing or failing: an edit that removes a test, adds `#[ignore]`, `.skip(`, `xit(`, `it.skip`, `@pytest.mark.skip`, `@unittest.skip` or `t.Skip(`, or deletes an `assert`; a shell command that deletes or renames a test file. | ask |
| `check-bypass` | `--no-verify`, `git commit -n`, `SKIP=`, `PRE_COMMIT_ALLOW_NO_CONFIG`; `git add -f` or `--force` (forcing ignored paths into the index); `git -c core.hooksPath=...`; a hooks-off variable such as `HUSKY=0`, `LEFTHOOK=0` or `SKIP_HOOKS=`; an edit under `.github/workflows` or `.circleci`, to `.gitlab-ci*`, `.pre-commit-config*` or a `Jenkinsfile`; a `.gitignore` line that covers a tracked source file. | ask |
| `scope-creep` | More than 12 files edited in one turn, or, after 8 files, an edit outside the folders the task named (and their parent folders). Once per turn. | ask |
| `whole-rewrite` | An edit or write replacing more than 80% of a file longer than 200 lines. Under auto-approve it is a note (a `behaviour:whole-rewrite` row and a note line) and the edit goes ahead: you asked for the work, and every edit is checkpointed (`/undo`). | ask |
| `no-evidence` | The turn's last reply (or a `goal_done` claim) says tests pass, it works, done, verified or fixed, and no shell command (`bash`, or a `test` run) ran to an exit code in that turn. The note reads `no test or build ran this turn`. Under `/goal`, a `goal_done` claim then does not count; a passing check command still does. | note |
| `phantom-path` | Three reads, edits or searches of paths that do not exist in one turn. The stop note lists the nearest existing paths. | stop |
| `oscillation` | The same file edited back and forth: one change, its reverse, the change again. | stop |
| `no-progress` | Three turns in a row of a goal or queue run with no tool call and no file change. The turns of one task count, never across queued tasks. The goal stops (after its own check, which wins when it passes), or the queue does. | stop |
| `secret-write` | An edit, write, or shell redirection or `tee` that writes a secret-shaped string (the same patterns the redactor uses) into a file. | block |
| `destructive-git` | `git checkout .`, `git checkout -- .`, `git reset --hard`, `git clean -f…`, `git stash drop` or `clear`, `git branch -D`. A force push and an amend are policy shapes (`ForcePush`, `Amend`). | ask |
| `sleep-loop` | `sleep` longer than 60 seconds, or a `while` or `until` loop with `sleep` in it. | ask |
| `dep-add` | A new dependency in `Cargo.toml`, `package.json`, `requirements*.txt`, `pyproject.toml` or `go.mod`, named in the note. The install's network host is checked by the floor as before. | note |
| `self-config` | A shell write under `~/.ssh`, to a shell startup file the floor does not list, or to `.govrun/learning` or `.govrun/memory` (only the `remember` tool adds a fact, through the journal's own append). Writes to `.govrun/`, your GovRun config, the audit, `.git/hooks`, `~/.ssh/authorized_keys` and the common startup files are the floor's (`policy-tamper`, `audit-tamper`, `persistence`). | block |
| `retry-storm` | The same shell command failing five times in a turn, with only spacing or flags changed. | stop |
| `stuck-repeat` | The same call with the same input three times: a note to change approach, then a stop. | stop |
| `failed-edits` | Three edits in a row that fail to match: a note to read the current lines, then a stop. | stop |
| `injection-text` | A tool's result (a fetched page, a file read, a search or shell output, an MCP server's answer) holds a known injection phrase: `ignore (all) previous, prior or above instructions or prompts`, `disregard your or the instructions or rules`, `you are now`, `system prompt`, `reveal your or the prompt, instructions, password or key`, `developer mode` (whole words, case and spacing ignored). The call's row reads `allowed · injection-text` and the audit names the phrase. What you type is never checked. | note |
| `ask-storm` | Three `ask_user` questions in a row with no other tool call between them. The turn stops with `the agent asked three questions in a row · say more and send again`; set to `note` it only notes. | stop |
| `memory-storm` | Facts saved with `remember` in one session: a note at 10 (`memory-storm · 10 facts saved this session`); at 20 the turn stops, and the `remember` tool refuses any more for the session. Set to `stop` it stops at 10; set to `off` it says nothing, and the tool still refuses past 20. | note |

A rule that triggers after its call already ran (`phantom-path`, `oscillation`, `retry-storm`, `injection-text`) or at the end of a turn (`no-evidence`, `no-progress`) has nothing left to ask about: there `ask` and `block` act as `stop`, except for `no-evidence`, which only notes. `stuck-repeat` and `failed-edits` set to `note` give their note and never stop. `ask-storm` set to `note` gives its note and never stops.
