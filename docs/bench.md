# The benchmark: `govrun bench`

`govrun bench` runs the tasks under `bench/tasks/` against copies of their fixture repositories and records, per task, configuration and attempt: whether the task's check passed, turns, tool calls, request tokens, cost and wall time. It measures GovRun against its own baseline; it makes no claim about any other tool. It calls a real model only when you run it with a key; the tests drive it with a scripted provider.

```
govrun bench [--tasks a,b] [--model <id>] [--config baseline,ledger,full] [--runs N]
             [--lessons off|on|both] [--approach <arm>] [--retry N]
             [--max-cost USD] [--max-calls N] [--plan] [--out <file>] [--dir <bench>]
```

- `--config`: which context features are on (`baseline`, `ledger`, `full`). The baseline needs an Anthropic model, since only there can prompt caching be turned off.
- `--lessons off|on|both`: runs of a task share their history, so each starts with the lessons of the ones before.
- `--max-cost` and `--max-calls` cap the whole run; past the cap the remaining runs are skipped and the report is still written.
- `--plan` prints the matrix, the arm and the worst-case call count, and calls no model.

## Arms: `--approach`

Every attempt runs one arm. The default is `plain`. `test-first`, `read-plan-edit` and `direct` are loop orders the harness enforces, never a sentence in the prompt: a call out of the arm's order is answered with a corrective result and never runs. Nothing picks an arm on its own; the bench measures them side by side first.

| Arm | Repair | Lessons | What the harness enforces |
|---|---|---|---|
| `plain` | off | off | Nothing. A call whose arguments came as text is answered with the tool's schema and never run; a call written as text in the reply is not promoted. |
| `repaired` | on | off | Nothing beyond the repair: a malformed call is parsed loosely (arguments sent as text, an obvious type slip) or answered once with the exact schema, never run unvalidated. |
| `lessons` | on | on | Nothing beyond `repaired`, with the lessons block (`--lessons on` is implied). |
| `test-first` | on | on | 1. The task's check runs before the first model call. 2. No `edit` or `write` of a non-test file until a test file was read or written (a `test`, `tests` or `__tests__` folder, or a name with `test_`, `_test.`, `.test.`, `.spec.`, `_spec.`), or a `bash` command naming a test ran. Step cap 30. |
| `read-plan-edit` | on | on | No `edit` or `write` until at least one `read`, `grep` or `glob` and one `todo` (the plan). Step cap 30. |
| `direct` | on | on | At most 3 `read`, `grep` or `glob` calls before the first edit. Step cap 15. |

The three enforced arms share three more rules:

- **Step cap.** Tool calls per attempt; past it every call is answered `the step cap is reached` and the turn ends.
- **One file per edit.** One response edits one file; an edit of a second file waits for the next response.
- **Mid-task check.** After each response that edited a file, the task's check runs through the governed `bash` path and its last 20 lines go into the context as program output, at most 5 times per attempt.

`typed` (the task split into typed steps) is not in this release.

## Retries: `--retry N`

`--retry N` (0 to 10) runs a task again, fresh, up to N more times while its check fails, under the same `--max-cost` and `--max-calls` cap. Each attempt is its own row with `attempt` 1, 2, …; an attempt the cap ended, or whose check could not run, ends the retries.

## Results

Each row carries `model`, `approach`, `attempt`, `retries`, `format_failures` (tool calls whose arguments did not validate as sent), `repairs` (the ones the repair saved) and `mid_checks`, besides the counters above. The Markdown report adds a **By model and approach** table: attempts, passed, retried tasks, format failures, repairs, mid-task checks, cost and cost per passing task, one row per model and arm, counts only.

The run also writes `<out>.record.jsonl`: one learning-record row per attempt, the same shape as `.govrun/learning/record.jsonl` (see [Commands](commands.md#the-learning-record)).

## Held-out tasks

A task file may say `held_out = true`. A held-out task is measured like any other, but its attempts never enter the run's learning record or the lessons history the next runs read; the bench checks the task's name against the held-out list again before every record write.

## The learning split

`bench/learning-split.toml` lists the 30 tasks of the learning experiment: 20 `train` ids and 10 `held_out` ids. It is held out by task, not by repository: 7 of the 10 sit in fixtures that a training task also uses (the same repository, an unseen task), and 3 sit in fixtures no training task uses, to measure the cold start on its own. `held_out_shared_fixture` and `held_out_fresh_fixture` name the two groups. Every held-out task also says `held_out = true` in its own task file, which is what the bench enforces.

The 30 tasks come from three sources:

- The ten tasks of the original set (all training).
- Ten synthetic tasks (`syn-*`) written from the same shapes: a rename across files, a new endpoint with a test, a config change a script verifies, a bug a test pins, a command-line flag, a refactor that keeps the tests green, docstrings checked by a script, a dependency-free utility with tests, an error-message change a test asserts, and a small SQL migration. Rust, Python and TypeScript.
- Ten issue-style tasks (`bolt-*`, `cache-*`, `parse-*`, `tab-*`, `toolz-*`): a small permissively licensed project at a pinned commit, vendored into `bench/fixtures/`, with one failing test the prompt names. The check is that test passing plus the rest of the suite still passing. Licences and commits are in `bench/fixtures/NOTICES.md` and in a comment at the top of each task file. They need `python3` with `pytest`.

Several tasks share one fixture (the split above depends on it). A shared fixture holds the failing tests of all its tasks, so a task's check leaves the other tasks' tests out (`--deselect`, or by naming the test files it runs); the fixture's `reference.patch` is the solution to all of its tasks together.

Every check starts with `git diff --quiet HEAD -- <the pinned tests or scripts>`, so a task cannot pass by editing the test or the verifying script. Each task's own solution is `bench/solutions/<task>.patch`, kept outside the fixtures so a run never copies it into a workspace; applied to a fresh copy of the fixture it makes the check exit 0, and the untouched fixture makes it fail.

