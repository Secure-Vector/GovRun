//! `/goal` on the agent's side: the `goal_done` tool, offered while the
//! session's goal has no check command, and what a goal's check command
//! came to ([`GoalCheck`], run by [`crate::Agent::run_goal_check`]).
//!
//! The tool only records the agent's claim on the shared board. It writes
//! nothing and runs nothing; the harness reads the board when the turn
//! ends and decides with it (and the checkpoint, when a decision model is
//! picked) whether the goal is met. Text that says "done" never counts.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde::Deserialize;
use serde_json::json;

use crate::user_run::RunEnd;

/// The tool's name.
pub const GOAL_DONE_TOOL: &str = "goal_done";

/// The most evidence characters kept.
pub const EVIDENCE_MAX: usize = 2_000;
/// The most file paths kept.
pub const FILES_MAX: usize = 50;

/// What the model reads about the tool.
pub const GOAL_DONE_SPEC: &str = "Say the session's goal is met. Call it only when the condition the goal \
states is true now, not when one step toward it is done: a goal that is still going (play until the \
game ends, watch until something happens) is not met yet. Give the evidence: what you observed that \
shows the condition holds, and the files that show it. Without a check the user confirms it; \
writing that the work is done without this call does not count.";

/// The refusal of a claim with no evidence.
pub const EMPTY_EVIDENCE: &str =
    "evidence is empty · keep working, then say what you observed that shows the goal holds now";

/// The agent's claim, as `goal_done` recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalDone {
    pub evidence: String,
    pub files: Vec<String>,
}

/// The board the harness and the tool share.
#[derive(Debug, Clone, Default)]
pub struct GoalBoard {
    /// `goal_done` is offered (a goal with no check command is set).
    pub offered: bool,
    /// The claim made since the harness last read the board.
    pub done: Option<GoalDone>,
    /// A goal or queue run is going (set by the harness as a turn starts):
    /// the `no-progress` rule counts its turns.
    pub run: bool,
    /// The last turn claimed the work done with no test or build run
    /// (`no-evidence`): a `goal_done` claim is not met.
    pub no_evidence: bool,
    /// `no-progress` stopped the last turn: the goal or queue run stops.
    pub no_progress: bool,
    /// A queued task started with this turn: `no-progress` counts the
    /// turns of one task, never across tasks.
    pub fresh_task: bool,
    /// A turn a schedule started is running: `schedule_done` is offered.
    pub scheduled: bool,
    /// `schedule_done`'s reason, until the harness reads it.
    pub schedule_done: Option<String>,
    /// `wait` calls in a row with no other call between them.
    pub waits: u32,
    /// `wait` calls since the goal was set (a goal cannot idle forever).
    /// Waiting-named MCP tools (`browser_wait_for`) count here too.
    pub goal_waits: u32,
    /// A waiting call (`wait`, or a waiting-named tool) ran this turn: a
    /// goal turn that ended while waiting is not a failed one.
    pub waited: bool,
}

/// The shared board.
pub type GoalSlot = Arc<Mutex<GoalBoard>>;

/// Offers `goal_done` while the board says so.
pub struct GoalSource(pub GoalSlot);

fn offered(slot: &GoalSlot) -> bool {
    slot.lock().map(|b| b.offered).unwrap_or(false)
}

/// The tool's spec.
pub fn spec() -> ToolSpec {
    ToolSpec {
        name: GOAL_DONE_TOOL.into(),
        description: GOAL_DONE_SPEC.into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "evidence": { "type": "string", "description": "what shows the goal is met" },
                "files": { "type": "array", "items": { "type": "string" }, "description": "the files that show it" }
            },
            "required": ["evidence"],
            "additionalProperties": false
        }),
        cache: true,
    }
}

impl govrun_tools::ToolSource for GoalSource {
    fn specs(&self) -> Vec<ToolSpec> {
        if offered(&self.0) {
            vec![spec()]
        } else {
            Vec::new()
        }
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == GOAL_DONE_TOOL && offered(&self.0))
            .then(|| Arc::new(GoalDoneTool(self.0.clone())) as Arc<dyn Tool>)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    evidence: String,
    #[serde(default)]
    files: Vec<String>,
}

fn parse(call: &ToolCall) -> Result<Input, ToolError> {
    let input: Input = serde_json::from_value(call.input.clone())
        .map_err(|e| ToolError::BadInput(e.to_string()))?;
    if input.evidence.trim().is_empty() {
        return Err(ToolError::BadInput(EMPTY_EVIDENCE.into()));
    }
    Ok(input)
}

fn clean(text: &str, max: usize) -> String {
    govrun_core::secrets::redact(text.trim())
        .0
        .chars()
        .take(max)
        .collect()
}

/// One `goal_done` call.
pub struct GoalDoneTool(GoalSlot);

/// What the tool tells the model.
pub const RECORDED: &str = "recorded · the harness checks the goal when this turn ends";

#[async_trait::async_trait]
impl Tool for GoalDoneTool {
    fn spec(&self) -> ToolSpec {
        spec()
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input = parse(call)?;
        Ok(Intent {
            kind: ToolKind::Todo,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: format!("goal done · {}", clean(&input.evidence, 60)),
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input = parse(call)?;
        let done = GoalDone {
            evidence: clean(&input.evidence, EVIDENCE_MAX),
            files: input
                .files
                .iter()
                .take(FILES_MAX)
                .map(|f| clean(f, 300))
                .filter(|f| !f.is_empty())
                .collect(),
        };
        if let Ok(mut b) = self.0.lock() {
            b.done = Some(done);
        }
        let text = RECORDED.to_string();
        Ok(ToolOutcome {
            summary: text.clone(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

/// What a goal's check command came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalCheck {
    /// It ran to the end, never started (refused, bad input), or Ctrl-C
    /// stopped it.
    pub end: RunEnd,
    /// Its exit code, when it ran and the tool reported one.
    pub exit: Option<i32>,
    /// The output (or the refusal), redacted.
    pub output: String,
    /// The spill key of the whole output when it is longer than what the
    /// next turn quotes.
    pub spill: Option<String>,
}

impl GoalCheck {
    /// The check passed: it ran and exited 0.
    pub fn passed(&self) -> bool {
        self.end == RunEnd::Ran && self.exit == Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_tools::ToolSource;

    #[test]
    fn offered_only_while_the_board_says_so_and_a_call_records_the_claim() {
        let slot = GoalSlot::default();
        let src = GoalSource(slot.clone());
        assert!(src.specs().is_empty());
        assert!(src.tool(GOAL_DONE_TOOL).is_none());
        slot.lock().unwrap().offered = true;
        assert_eq!(src.specs().len(), 1);
        let tool = src.tool(GOAL_DONE_TOOL).unwrap();
        let call = ToolCall {
            id: "g1".into(),
            name: GOAL_DONE_TOOL.into(),
            input: json!({"evidence": "tests pass", "files": ["src/a.rs"]}),
        };
        let fence = Fence::new(std::env::temp_dir()).unwrap();
        let i = tool.intent(&call, &fence).unwrap();
        assert!(!i.writes && i.network.is_none());
        let empty = ToolCall {
            input: json!({"evidence": "  "}),
            ..call.clone()
        };
        assert!(tool.intent(&empty, &fence).is_err());
    }

    #[test]
    fn the_spec_says_true_now_not_one_step_and_an_empty_claim_keeps_it_working() {
        for w in ["true now", "not when one step", "still going"] {
            assert!(GOAL_DONE_SPEC.contains(w), "{w}: {GOAL_DONE_SPEC}");
        }
        assert!(GOAL_DONE_SPEC.len() < 500);
        let call = ToolCall {
            id: "g1".into(),
            name: GOAL_DONE_TOOL.into(),
            input: json!({"evidence": " "}),
        };
        let e = parse(&call).unwrap_err().to_string();
        assert!(e.contains(EMPTY_EVIDENCE), "{e}");
    }
}
