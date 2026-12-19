//! `wait`: the agent pauses its turn for a few seconds, for example to let
//! the user or a running program act before it looks again. Nothing runs
//! while it waits and no model call is made; Ctrl-C ends it at once (the
//! turn loop cancels it as it cancels a command). After
//! [`WAITS_IN_A_ROW`] waits with no other call between them it is
//! refused. `schedule_done`: the agent stops the schedule that started
//! its turn; offered only in such a turn, it only stops.

use std::sync::Arc;
use std::time::Duration;

use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde::Deserialize;
use serde_json::json;

use crate::goal_tool::GoalSlot;

/// The tool's name.
pub const WAIT_TOOL: &str = "wait";
/// The longest one wait.
pub const WAIT_MAX_SECS: u64 = 60;
/// Waits in a row, with no other call, before one is refused.
pub const WAITS_IN_A_ROW: u32 = 20;

/// What the model reads about `wait`.
pub const WAIT_SPEC: &str = "Pause this turn for 1 to 60 seconds, then go on: to give the user or a running program time to act before you look again. Nothing runs and no tokens are spent while it waits. After 20 waits in a row with no other call it is refused: end the turn instead.";

/// The refusal of a wait out of range.
pub const SECONDS_RANGE: &str = "seconds takes 1 to 60";
/// The refusal of an empty `schedule_done` reason.
pub const REASON_EMPTY: &str = "reason is empty";

/// Waits one goal may take in all.
pub const WAITS_PER_GOAL: u32 = 500;
/// The refusal once a goal took [`WAITS_PER_GOAL`] waits.
pub const GOAL_WAITS_SPENT: &str =
    "refused: this goal has waited 500 times · end the turn; the goal stops at its turn limit";

/// The refusal of a waiting-named tool (an MCP `browser_wait_for`) once
/// the goal took [`WAITS_PER_GOAL`] waits.
pub const MCP_WAITS_SPENT: &str = "refused: this goal has waited 500 times · end the turn; the user can repeat a prompt on a timer with /schedule-task";

/// The words that name a waiting tool, as whole tokens of its name.
const WAIT_WORDS: &[&str] = &["wait", "sleep", "delay", "pause"];

/// Whether the tool `name` waits: the built-in `wait`, or a tool whose
/// own name (an MCP tool's part after its server) ends in a waiting word
/// as a whole token, a preposition or unit allowed after it
/// (`browser_wait_for`, `sleep_ms`, `waitFor`; not `awaiting`, not
/// `wait_and_delete`).
pub fn is_waiting(name: &str) -> bool {
    let own = name
        .strip_prefix(govrun_core::ext::MCP_TOOL_PREFIX)
        .map(|rest| rest.split_once("__").map_or(rest, |(_, tool)| tool))
        .unwrap_or(name);
    // Tokens: split at anything not a letter or digit, and before an
    // upper-case letter that follows a lower-case one (`waitFor`).
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in own.chars() {
        if !c.is_alphanumeric() {
            tokens.push(std::mem::take(&mut cur));
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower {
            tokens.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase();
        cur.extend(c.to_lowercase());
    }
    tokens.push(cur);
    tokens.retain(|t| !t.is_empty());
    // The waiting word ends the name, but for a preposition or a unit
    // after it (`browser_wait_for`, `wait_until`, `sleep_ms`); a word
    // after it is something else done (`wait_and_delete`).
    while tokens.len() > 1
        && tokens
            .last()
            .is_some_and(|t| TRAILING.contains(&t.as_str()))
    {
        tokens.pop();
    }
    tokens
        .last()
        .is_some_and(|t| WAIT_WORDS.contains(&t.as_str()))
}

/// Words that may follow a waiting word in its tool's name.
const TRAILING: &[&str] = &[
    "for", "until", "ms", "s", "sec", "secs", "seconds", "millis",
];

/// The refusal after [`WAITS_IN_A_ROW`] waits in a row.
pub const TOO_MANY: &str = "refused: 20 waits in a row with no other call · end the turn; the user can repeat a prompt on a timer with /schedule-task";

/// Offers `wait` in every turn of the top agent.
pub struct WaitSource {
    pub board: GoalSlot,
    /// One second (shorter in tests).
    pub unit: Duration,
}

impl WaitSource {
    pub fn new(board: GoalSlot) -> WaitSource {
        WaitSource {
            board,
            unit: Duration::from_secs(1),
        }
    }
}

pub fn wait_spec() -> ToolSpec {
    ToolSpec {
        name: WAIT_TOOL.into(),
        description: WAIT_SPEC.into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "seconds": { "type": "integer", "minimum": 1, "maximum": WAIT_MAX_SECS, "description": "how long to wait" }
            },
            "required": ["seconds"],
            "additionalProperties": false
        }),
        cache: true,
    }
}

impl govrun_tools::ToolSource for WaitSource {
    fn specs(&self) -> Vec<ToolSpec> {
        vec![wait_spec()]
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == WAIT_TOOL).then(|| {
            Arc::new(WaitTool {
                board: self.board.clone(),
                unit: self.unit,
            }) as Arc<dyn Tool>
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitInput {
    seconds: u64,
}

fn wait_secs(call: &ToolCall) -> Result<u64, ToolError> {
    let i: WaitInput = serde_json::from_value(call.input.clone())
        .map_err(|e| ToolError::BadInput(e.to_string()))?;
    if !(1..=WAIT_MAX_SECS).contains(&i.seconds) {
        return Err(ToolError::BadInput(SECONDS_RANGE.into()));
    }
    Ok(i.seconds)
}

fn outcome(text: String) -> ToolOutcome {
    ToolOutcome {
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
    }
}

/// One `wait` call.
pub struct WaitTool {
    board: GoalSlot,
    unit: Duration,
}

#[async_trait::async_trait]
impl Tool for WaitTool {
    fn spec(&self) -> ToolSpec {
        wait_spec()
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let s = wait_secs(call)?;
        Ok(Intent {
            kind: ToolKind::Todo,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: format!("waiting {s}s"),
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let s = wait_secs(call)?;
        {
            let mut b = self
                .board
                .lock()
                .map_err(|_| ToolError::BadInput("the wait count is unavailable".into()))?;
            if b.waits >= WAITS_IN_A_ROW {
                return Err(ToolError::BadInput(TOO_MANY.into()));
            }
            if b.run && b.goal_waits >= WAITS_PER_GOAL {
                return Err(ToolError::BadInput(GOAL_WAITS_SPENT.into()));
            }
            b.waits += 1;
            b.goal_waits = b.goal_waits.saturating_add(1);
        }
        let d = self.unit.saturating_mul(s as u32);
        tokio::time::sleep(d).await;
        Ok(outcome(format!("waited {s}s")))
    }
}

/// The tool's name.
pub const SCHEDULE_DONE_TOOL: &str = "schedule_done";

/// What the model reads about `schedule_done`.
pub const SCHEDULE_DONE_SPEC: &str = "Stop the schedule that started this turn, once what it repeats for is over (the game ended, the thing it watches finished). Give the reason. It only stops this schedule.";

/// The most reason characters kept.
pub const REASON_MAX: usize = 200;

/// Offers `schedule_done` while the board says a scheduled turn runs.
pub struct ScheduleDoneSource(pub GoalSlot);

pub fn schedule_done_spec() -> ToolSpec {
    ToolSpec {
        name: SCHEDULE_DONE_TOOL.into(),
        description: SCHEDULE_DONE_SPEC.into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "reason": { "type": "string", "description": "why the schedule can stop" }
            },
            "required": ["reason"],
            "additionalProperties": false
        }),
        cache: true,
    }
}

fn scheduled(slot: &GoalSlot) -> bool {
    slot.lock().map(|b| b.scheduled).unwrap_or(false)
}

impl govrun_tools::ToolSource for ScheduleDoneSource {
    fn specs(&self) -> Vec<ToolSpec> {
        if scheduled(&self.0) {
            vec![schedule_done_spec()]
        } else {
            Vec::new()
        }
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == SCHEDULE_DONE_TOOL && scheduled(&self.0))
            .then(|| Arc::new(ScheduleDoneTool(self.0.clone())) as Arc<dyn Tool>)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneInput {
    reason: String,
}

fn reason(call: &ToolCall) -> Result<String, ToolError> {
    let i: DoneInput = serde_json::from_value(call.input.clone())
        .map_err(|e| ToolError::BadInput(e.to_string()))?;
    let r: String = govrun_core::secrets::redact(i.reason.trim())
        .0
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(REASON_MAX)
        .collect();
    if r.is_empty() {
        return Err(ToolError::BadInput(REASON_EMPTY.into()));
    }
    Ok(r)
}

/// What the tool tells the model.
pub const STOPPING: &str = "recorded · the schedule stops when this turn ends";

/// One `schedule_done` call.
pub struct ScheduleDoneTool(GoalSlot);

#[async_trait::async_trait]
impl Tool for ScheduleDoneTool {
    fn spec(&self) -> ToolSpec {
        schedule_done_spec()
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let r = reason(call)?;
        Ok(Intent {
            kind: ToolKind::Todo,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: format!("schedule done · {}", r.chars().take(60).collect::<String>()),
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let r = reason(call)?;
        if let Ok(mut b) = self.0.lock() {
            b.schedule_done = Some(r);
        }
        Ok(outcome(STOPPING.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_tools::ToolSource;

    async fn run(tool: &Arc<dyn Tool>, c: &ToolCall) -> Result<ToolOutcome, ToolError> {
        let dir = tempfile::tempdir().unwrap();
        let fence = Fence::new(dir.path()).unwrap();
        let limits = govrun_tools::Limits::default();
        let spill = govrun_context::DirSpill::new(dir.path().join("spill")).unwrap();
        let cx = ToolCx {
            fence: &fence,
            limits: &limits,
            spill: &spill,
            cwd: dir.path().to_path_buf(),
            env_allow: Vec::new(),
            env_set: Vec::new(),
            intent: None,
            live: None,
        };
        tool.run(c, &cx).await
    }

    fn call(name: &str, input: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "w1".into(),
            name: name.into(),
            input,
        }
    }

    #[tokio::test]
    async fn wait_sleeps_reads_nothing_and_is_refused_after_twenty_in_a_row() {
        let board = GoalSlot::default();
        let src = WaitSource {
            board: board.clone(),
            unit: Duration::from_millis(1),
        };
        assert_eq!(src.specs()[0].name, WAIT_TOOL);
        assert!(WAIT_SPEC.len() < 300);
        let tool = src.tool(WAIT_TOOL).unwrap();
        let fence = Fence::new(std::env::temp_dir()).unwrap();
        let c = call(WAIT_TOOL, json!({"seconds": 5}));
        let i = tool.intent(&c, &fence).unwrap();
        assert!(!i.writes && i.network.is_none() && i.paths.is_empty());
        assert_eq!(i.summary, "waiting 5s");
        for bad in [json!({"seconds": 0}), json!({"seconds": 61}), json!({})] {
            assert!(tool.intent(&call(WAIT_TOOL, bad), &fence).is_err());
        }
        let t = std::time::Instant::now();
        assert_eq!(run(&tool, &c).await.unwrap().text, "waited 5s");
        assert!(t.elapsed() >= Duration::from_millis(5));
        for _ in 1..WAITS_IN_A_ROW {
            run(&tool, &c).await.unwrap();
        }
        let e = run(&tool, &c).await.unwrap_err();
        assert!(e.to_string().contains(TOO_MANY), "{e}");
        // Another call between them (the turn loop resets the count).
        board.lock().unwrap().waits = 0;
        assert!(run(&tool, &c).await.is_ok());
    }

    #[test]
    fn a_waiting_tool_is_named_by_a_whole_waiting_word() {
        for name in [
            "wait",
            "mcp__playwright__browser_wait_for",
            "mcp__x__sleep",
            "mcp__x__waitFor",
            "mcp__x__add-delay",
            "mcp__media__pause",
            "Sleep",
            "mcp__x__sleep_ms",
            "mcp__x__wait_until",
        ] {
            assert!(super::is_waiting(name), "{name}");
        }
        for name in [
            "read",
            "bash",
            "mcp__playwright__browser_snapshot",
            "mcp__x__awaiting_review",
            "mcp__x__waiter",
            "mcp__wait__click",
            "mcp__sleepy__get",
            "mcp__x__wait_and_delete",
            "mcp__x__delay_then_run",
            "mcp__x__pause_then_run",
        ] {
            assert!(!super::is_waiting(name), "{name}");
        }
    }

    #[tokio::test]
    async fn a_goal_takes_at_most_five_hundred_waits_in_all() {
        let board = GoalSlot::default();
        let tool = WaitSource {
            board: board.clone(),
            unit: Duration::from_millis(0),
        }
        .tool(WAIT_TOOL)
        .unwrap();
        let c = call(WAIT_TOOL, json!({"seconds": 1}));
        {
            let mut b = board.lock().unwrap();
            b.run = true;
            b.goal_waits = WAITS_PER_GOAL - 1;
        }
        assert!(run(&tool, &c).await.is_ok());
        board.lock().unwrap().waits = 0;
        let e = run(&tool, &c).await.unwrap_err();
        assert!(e.to_string().contains(GOAL_WAITS_SPENT), "{e}");
        // Outside a goal or queue run only the row limit applies.
        board.lock().unwrap().run = false;
        assert!(run(&tool, &c).await.is_ok());
    }

    #[tokio::test]
    async fn schedule_done_is_offered_only_in_a_scheduled_turn_and_records_the_reason() {
        let board = GoalSlot::default();
        let src = ScheduleDoneSource(board.clone());
        assert!(src.specs().is_empty());
        assert!(src.tool(SCHEDULE_DONE_TOOL).is_none());
        board.lock().unwrap().scheduled = true;
        assert_eq!(src.specs()[0].name, SCHEDULE_DONE_TOOL);
        let tool = src.tool(SCHEDULE_DONE_TOOL).unwrap();
        let fence = Fence::new(std::env::temp_dir()).unwrap();
        assert!(
            tool.intent(&call(SCHEDULE_DONE_TOOL, json!({"reason": " "})), &fence)
                .is_err()
        );
        let c = call(
            SCHEDULE_DONE_TOOL,
            json!({"reason": "checkmate,  white wins"}),
        );
        assert!(!tool.intent(&c, &fence).unwrap().writes);
        assert_eq!(run(&tool, &c).await.unwrap().text, STOPPING);
        assert_eq!(
            board.lock().unwrap().schedule_done.as_deref(),
            Some("checkmate, white wins")
        );
    }
}
