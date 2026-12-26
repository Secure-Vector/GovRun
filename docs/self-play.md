# Self-play notes: one goal, a whole chess game

We use a browser chess game as an endurance test for GovRun 0.1.1. It is not a benchmark and says nothing about how well GovRun plays chess. It shows whether the harness can carry one long task alone, and it found bugs that short tasks never reach.

## The setup

- One message: a `/goal` to play Black in a local browser page until the page says the game is over.
- Nothing typed after that. GovRun reads the page, waits for the other side, and moves by clicking.
- The browser is driven through a Playwright MCP server. Auto-approve is on. The page is on loopback.
- The other side is a stronger model playing through a test hook.

## What it showed

- GovRun played a full game from one goal: it polled for its turn, recognised checkmate on the page, and closed the goal.
- No approval was asked for in auto-approve, and every call was in the governance drawer and the audit.
- About nine tenths of the wall time was the model generating, not the harness.

## The games

One game each. The model was `claude-sonnet-5` every time.

| Game | Setup | Result |
|---|---|---|
| 2 | No decision model | Lost on move 12 · 23 min · $2.88 |
| 3 | Decision model, review on, steps not held | Lost on move 4 |
| 4 | Decision model, review holding steps | Lost on move 7 · $2.59 |
| 5 | As game 4, with the 0.1.1 review wording | Stopped by the $4 budget at move 9, position level |

**The decision model did not make the play better in these games.** It answered yes to every question it was asked, including the losing move in game 4. The agent wrote each question as "I plan to do this, is that right?", which invites a yes. Review holds a step until the question is asked; it does not yet make the question a good one.

## What it found, now fixed in 0.1.1

- **Polling read as stuck.** Waiting for the other side looked like a loop. The loop detector now tells a changing page from a repeated call, and there is a `wait` tool.
- **Page snapshots cost a read each.** A file an MCP server writes during a call now comes back with the result (about 30 reads a game became 2).
- **Images piled up.** Old screenshots now give way to a per-request cap.
- **A goal could close on a weak "done".** The decision model ends a goal only at 0.90 confidence; below that you are asked.
- **Review was advice the agent could skip.** With `/decide review on`, a step that acts outside is held until the decision model was asked.
- **The budget could be passed by one call.** Game 5 ended at $4.18 of $4.00. The budget is now checked before each call.
- **The transcript was a wall of tool rows.** Beside the drawer it is now one line per run of calls.

## Not shown yet

- That review improves results. That needs the same tasks run with review off and on, many times.
- How an older or smaller model does on the same goal.
