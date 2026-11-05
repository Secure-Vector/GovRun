//! The three tools the model uses to work with subagents.

use std::time::Duration;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Member, Mode, Team, clip};

/// How long a stop or a cancelled wait gives children to settle.
const SETTLE: Duration = Duration::from_secs(3);

/// The `agent` tool's input.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnInput {
    pub task: String,
    /// Its first word names the child (`explore` gives `explore-1`).
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// A subset of the caller's tools; the read-only set when absent.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub budget_usd: Option<f64>,
    #[serde(default)]
    pub mode: Option<Mode>,
    /// Block until the child is done (default true).
    #[serde(default)]
    pub wait: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamesInput {
    #[serde(default)]
    names: Vec<String>,
}

/// `agent_wait`'s input: the names, and how long to wait at most.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitInput {
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    timeout_s: Option<f64>,
}

/// How long `agent_wait` waits when the call names no limit (10 minutes).
pub const WAIT_DEFAULT: Duration = Duration::from_secs(10 * 60);
/// The longest `agent_wait` waits, whatever the call asks (30 minutes).
pub const WAIT_MAX: Duration = Duration::from_secs(30 * 60);

/// The shortest `agent_wait` waits, so the model cannot spin on it in a
/// tight loop (5 seconds).
pub const WAIT_MIN: Duration = Duration::from_secs(5);

/// The wait a call asked for, within [[`WAIT_MIN`], [`WAIT_MAX`]].
fn wait_limit(asked: Option<f64>) -> Duration {
    match asked {
        Some(s) if s.is_finite() => {
            Duration::from_secs_f64(s.clamp(WAIT_MIN.as_secs_f64(), WAIT_MAX.as_secs_f64()))
        }
        _ => WAIT_DEFAULT,
    }
}

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.input.clone()).map_err(|e| ToolError::BadInput(e.to_string()))
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
        cache: true,
    }
}

/// The subagent tools touch no path and no host: the closest intent is a
/// read with no targets. The child's own calls pass through its gate.
fn intent(summary: String) -> Intent {
    Intent {
        kind: ToolKind::Read,
        paths: Vec::new(),
        writes: false,
        network: None,
        shape: None,
        summary,
    }
}

fn outcome(text: String, summary: String) -> ToolOutcome {
    ToolOutcome {
        bytes: text.len(),
        text,
        summary,
        files_touched: Vec::new(),
        duration: Duration::ZERO,
        redactions: 0,
        shape: None,
        redirects: Vec::new(),
        change: None,
        image: None,
    }
}

/// The read-shaped intent every team tool uses.
pub(crate) fn quiet_intent(summary: String) -> Intent {
    intent(summary)
}

/// A plain tool outcome.
pub(crate) fn quiet_outcome(text: String, summary: String) -> ToolOutcome {
    outcome(text, summary)
}

/// A member's text (when it has one), its line and its hand-back lines.
fn block(m: &Member) -> String {
    let mut out = match m.result.as_ref().map(|r| r.text.trim()) {
        Some(text) if !text.is_empty() => format!("{text}\n{}", m.line()),
        _ => m.line(),
    };
    if let Some(h) = m.result.as_ref().and_then(|r| r.handback.as_ref()) {
        for line in h.lines() {
            out.push('\n');
            out.push_str(&line);
        }
    }
    out
}

fn render(rows: &[Member]) -> ToolOutcome {
    let text = rows.iter().map(block).collect::<Vec<_>>().join("\n\n");
    let summary = match rows {
        [one] => one.line(),
        _ => format!(
            "agents · {}",
            rows.iter()
                .map(|m| format!("{} {}", m.name, m.status.word()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    outcome(text, summary)
}

/// Waits for `ids`; when `cancel` fires first, gives them a moment to
/// settle (their tokens descend from the same turn, so they are stopping).
async fn wait_settled(team: &Team, ids: &[Uuid], cancel: &CancellationToken) -> Vec<Member> {
    let rows = team.wait_ids(ids, cancel).await;
    if !cancel.is_cancelled() || rows.iter().all(|m| !m.status.is_live()) {
        return rows;
    }
    let never = CancellationToken::new();
    match tokio::time::timeout(SETTLE, team.wait_ids(ids, &never)).await {
        Ok(rows) => rows,
        Err(_) => rows,
    }
}

/// `agent`: starts a subagent.
pub struct AgentTool {
    team: Team,
}

impl AgentTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for AgentTool {
    fn spec(&self) -> ToolSpec {
        let p = self.team.policy();
        let description = format!(
            "Hand a self-contained piece of work to a subagent. It starts with an empty context, \
             works through its own tool calls, and returns only its final answer, so your context \
             stays small. Good uses: a broad search across the repository, reading many files to \
             answer one question, or independent sub-tasks that can run side by side (start them \
             with wait=false, then collect with agent_wait). Write the task as a complete brief: \
             the goal, where to look, and what to report back. The subagent gets read, glob and \
             grep unless you name other tools you have; up to {} run at once, at most {} levels \
             deep, and each may spend at most {}% of your remaining budget. Omit tools for \
             research and review (read-only); name model to pick a cheaper or stronger one.",
            p.max_concurrent, p.max_depth, p.child_budget_pct
        );
        spec(
            "agent",
            &description,
            json!({
                "task": {"type": "string", "description": "The complete brief for the subagent."},
                "name": {"type": "string", "description": "A short role word, such as explore or review."},
                "model": {"type": "string", "description": "Model id; defaults to yours."},
                "tools": {"type": "array", "items": {"type": "string"}, "description": "A subset of your tools."},
                "budget_usd": {"type": "number", "exclusiveMinimum": 0},
                "mode": {"type": "string", "enum": ["inline", "session"], "description": "inline (default) runs here; session runs as a separate process."},
                "wait": {"type": "boolean", "description": "Default true: return the answer. false: return at once and collect with agent_wait."},
            }),
            &["task"],
        )
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: SpawnInput = parse(call)?;
        let task = input.task.split_whitespace().collect::<Vec<_>>().join(" ");
        Ok(intent(format!("agent: {}", clip(&task, 80))))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: SpawnInput = parse(call)?;
        let wait = input.wait.unwrap_or(true);
        let parent = self.team.parent_view(govrun_agent::scope::current());
        let member = self
            .team
            .spawn(input, &parent)
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        if !wait {
            let line = format!(
                "agent {} · started · use agent_wait to collect",
                member.name
            );
            return Ok(outcome(line.clone(), line));
        }
        let rows = wait_settled(&self.team, &[member.id], &parent.cancel).await;
        self.team.collect(&[member.id]);
        Ok(render(&rows))
    }
}

/// `agent_wait`: collects subagents started with wait=false.
pub struct AgentWaitTool {
    team: Team,
}

impl AgentWaitTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for AgentWaitTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "agent_wait",
            "Wait for subagents you started and return each one's answer. With no names, waits \
             for all of yours that are still running or not yet collected. Gives up after \
             timeout_s seconds (default 600, at least 5, at most 1800) and says which are still running; \
             call it again to keep waiting.",
            json!({
                "names": {"type": "array", "items": {"type": "string"}, "description": "Subagent names, such as explore-1."},
                "timeout_s": {"type": "number", "description": "Seconds to wait at most (default 600, at least 5, at most 1800)."},
            }),
            &[],
        )
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: WaitInput = parse(call)?;
        Ok(intent(names_summary("agent_wait", &input.names)))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: WaitInput = parse(call)?;
        let parent = self.team.parent_view(govrun_agent::scope::current());
        let ids = targets(&self.team, parent.id, &input.names)?;
        if ids.is_empty() {
            let line = "agent_wait · no subagents to wait for".to_string();
            return Ok(outcome(line.clone(), line));
        }
        let limit = wait_limit(input.timeout_s);
        match tokio::time::timeout(limit, wait_settled(&self.team, &ids, &parent.cancel)).await {
            Ok(rows) => {
                self.team.collect(&ids);
                Ok(render(&rows))
            }
            Err(_) => {
                // Past the limit: what is done is collected, what runs is
                // said to run, and the model may wait again. Never an error.
                let (rows, _) = self.team.rows(&ids);
                let settled: Vec<Uuid> = rows
                    .iter()
                    .filter(|m| !m.status.is_live())
                    .map(|m| m.id)
                    .collect();
                self.team.collect(&settled);
                let running: Vec<&str> = rows
                    .iter()
                    .filter(|m| m.status.is_live())
                    .map(|m| m.name.as_str())
                    .collect();
                let waited = if limit.as_secs() >= 1 {
                    format!("{} s", limit.as_secs())
                } else {
                    format!("{} ms", limit.as_millis())
                };
                let note = format!(
                    "agent_wait · {} still running after {waited} · call agent_wait again to keep waiting",
                    running.join(", ")
                );
                let mut out = render(&rows);
                out.text = format!("{}\n\n{note}", out.text);
                out.summary = note;
                Ok(out)
            }
        }
    }
}

/// `agent_stop`: stops subagents and returns what they had so far.
pub struct AgentStopTool {
    team: Team,
}

impl AgentStopTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for AgentStopTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "agent_stop",
            "Stop subagents you started (all of yours still running when no names are given) \
             and return the partial answer each had written.",
            json!({
                "names": {"type": "array", "items": {"type": "string"}, "description": "Subagent names, such as explore-1."},
            }),
            &[],
        )
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: NamesInput = parse(call)?;
        Ok(intent(names_summary("agent_stop", &input.names)))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: NamesInput = parse(call)?;
        let parent = self.team.parent_view(govrun_agent::scope::current());
        let ids = targets(&self.team, parent.id, &input.names)?;
        if ids.is_empty() {
            let line = "agent_stop · no subagents running".to_string();
            return Ok(outcome(line.clone(), line));
        }
        self.team.stop_ids(&ids);
        let never = CancellationToken::new();
        let rows = match tokio::time::timeout(SETTLE, self.team.wait_ids(&ids, &never)).await {
            Ok(rows) => rows,
            Err(_) => self.team.wait_ids(&ids, &cancelled()).await,
        };
        self.team.collect(&ids);
        Ok(render(&rows))
    }
}

fn cancelled() -> CancellationToken {
    let t = CancellationToken::new();
    t.cancel();
    t
}

fn targets(team: &Team, parent: Uuid, names: &[String]) -> Result<Vec<Uuid>, ToolError> {
    if names.is_empty() {
        Ok(team.pending_of(parent))
    } else {
        team.children_named(parent, names)
            .map_err(|e| ToolError::BadInput(e.to_string()))
    }
}

fn names_summary(tool: &str, names: &[String]) -> String {
    if names.is_empty() {
        format!("{tool}: all")
    } else {
        format!("{tool}: {}", clip(&names.join(", "), 80))
    }
}
