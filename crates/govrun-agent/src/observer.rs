//! What the loop tells the pane while a turn runs.

use serde::{Deserialize, Serialize};

/// A tool call as the pane shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolCallView {
    pub call_id: String,
    pub tool: String,
    /// The gate's intent summary, or the input on one line.
    pub summary: String,
    /// Bytes the tool returned, the number the audit's `ToolCall` row
    /// records as `bytes_returned`. Set on `tool_finished`; 0 on
    /// `tool_started` and for calls that did not run.
    #[serde(default)]
    pub bytes_returned: u64,
    /// What the call names, the same way an ask's subject does: the
    /// redacted command for bash, the redacted path or pattern for other
    /// tools (`bash · ls -la`). The pane shows it on a row the gate
    /// blocked without an ask, where the summary gives only the shape.
    /// Empty for a reader from before this field existed.
    #[serde(default)]
    pub subject: String,
    /// Edit and write: the file change the row shows (its diff, secrets
    /// redacted, and its checkpoint). Set on `tool_finished` of a call
    /// that changed a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Box<govrun_tools::FileChange>>,
    /// The call returned an image that went into the context (a `read`
    /// of a png, jpeg, gif or webp): the row carries the `img` tag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub image: bool,
    /// A bash call that only prints text it carries (a heredoc to stdout):
    /// that text, secrets redacted. The quiet transcript shows it, since
    /// it is the model's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<String>,
    /// The one muted line under a finished row (test counts, exit and last
    /// output line, a count), secrets redacted. Set on `tool_finished`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

/// A paused call waiting for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskView {
    pub ask_id: String,
    pub tool: String,
    pub summary: String,
    /// The tool row's subject: the redacted command for bash, the
    /// redacted path or pattern for other tools. Empty for a reader from
    /// before this field existed.
    #[serde(default)]
    pub subject: String,
    pub reason: Option<String>,
    /// The decision model's reading of this ask (`jev: risk low 0.94`),
    /// when the session has one and it was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<govrun_core::DecisionNote>,
}

/// The running totals: at turn start (the running turn counts) and after
/// each model call.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusLine {
    /// The running turn, 1-based; filled from the turn's start.
    pub turn: u32,
    pub model: String,
    pub tool_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_micro_usd: u64,
    /// Input tokens read from the prompt cache this turn.
    pub cache_read_tokens: u64,
    /// Input tokens written to the prompt cache this turn.
    pub cache_write_tokens: u64,
    /// Tokens in the context window: `Agent::context_used_tokens().0`,
    /// the same number the audit's `ContextUsage.used` records.
    #[serde(default)]
    pub context_tokens: u64,
    /// True when `context_tokens` is the ledger's estimate (before the
    /// first call of a task, after a compaction); false when the provider
    /// measured it.
    #[serde(default)]
    pub context_estimated: bool,
    /// Tool calls repaired over the session (`n repaired` on the status
    /// row when above zero).
    #[serde(default)]
    pub repaired: u32,
    /// A subagent's line forwarded to its parent's observer (prefixed
    /// with its name): the parent's own totals, context and model stay
    /// as they are; the team carries the child's numbers.
    #[serde(default)]
    pub from_child: bool,
    /// The decision model beside the LLM (its catalog id), when one is
    /// picked: the harness fills it from its slot on every status update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
}

/// A sensor command run after an edit, as the pane shows it: `✓ cargo
/// clippy -p govrun-view · 4.2 s`, `✗ cargo clippy -p govrun-view · <first
/// failure line>`, or `skipped · sensor budget 60 s`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SensorView {
    /// The command as run, without JSON and tool flags; for a skipped
    /// row, the commands not run, joined with `; `.
    pub command: String,
    /// Exited 0 with no findings.
    pub ok: bool,
    pub elapsed_ms: u64,
    /// The first finding (or the timeout), empty when `ok`; for a skipped
    /// row, `skipped · sensor budget 60 s`.
    pub first_line: String,
    /// The budget ran out before this command.
    #[serde(default)]
    pub skipped: bool,
}

impl SensorView {
    /// The transcript row for this sensor.
    pub fn row(&self) -> String {
        if self.skipped {
            self.first_line.clone()
        } else if self.ok {
            format!(
                "✓ {} · {:.1} s",
                self.command,
                self.elapsed_ms as f64 / 1000.0
            )
        } else {
            format!("✗ {} · {}", self.command, self.first_line)
        }
    }
}

/// Kinds of notes the loop raises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoteKind {
    /// Compaction and demotion.
    Compaction,
    Stuck,
    Budget,
    Guide,
    Sensor,
    /// A flag the gate raised after a call.
    Flag,
    /// A safety floor hit, as its own row: `floor · <category> · blocked`
    /// or `floor · <category> · asked` (see [`govrun_govern::floor_row`]).
    Floor,
    /// A provider error, an interruption, a memory or log write failure.
    Error,
    /// A one-time dim line about the session (where search queries go,
    /// that fetch reaches new sites without asking).
    Hint,
    /// The session's decision model answered an ask: `allowed by jev ·
    /// risk low 0.94 · g shows it`.
    Decision,
    /// A behaviour rule's note: `dep-add · Cargo.toml: adds regex`
    /// (muted). Its asks and stops show as every other ask and stop.
    Behaviour,
}

/// Implemented by the pane; tests use a recorder.
pub trait TurnObserver: Send + Sync {
    fn text_delta(&self, s: &str);
    fn tool_started(&self, call: &ToolCallView);
    fn tool_finished(&self, call: &ToolCallView, outcome_summary: &str, verdict: &str);
    fn status(&self, line: StatusLine);
    fn context_line(&self, line: &str);
    fn ask(&self, ask: AskView);
    fn note(&self, kind: NoteKind, text: &str);
    /// Whether this observer shows an `ask_user` question to someone who
    /// can answer it (the pane). The default says no, so the tool returns
    /// "no one to ask" at once under a headless run, a child or a test
    /// recorder.
    fn can_ask(&self) -> bool {
        false
    }
    /// A model call is about to go out (after its in-flight status line):
    /// the pane shows the waiting dots until its first token.
    fn call_started(&self) {}
    /// The model began writing a call to `tool` (its name only; the input
    /// is not known yet): the pane shows `preparing <tool>` until the call
    /// starts or the turn ends.
    fn tool_preparing(&self, _tool: &str) {}
    /// The loop's automatic compaction started (`true`) or ended.
    fn compacting(&self, _on: bool) {}
    /// The provider was rate limited and waits `wait` before retry
    /// `retry` of `of`.
    fn rate_limited(&self, _retry: u32, _of: u32, _wait: std::time::Duration) {}
    /// A decision model call the loop made (approval routing): `purpose`
    /// (`ask:<id>`), the answers as the audit writes them, the cost and
    /// the latency. The pane shows its row and adds the cost.
    fn decision_call(
        &self,
        _purpose: &str,
        _answers: &[govrun_core::AuditAnswer],
        _cost_usd: f64,
        _latency_ms: u64,
    ) {
    }
    /// The latest output line of the running call `call_id` (redacted, one
    /// line, no control characters): the pane shows it under the row.
    fn tool_live(&self, _call_id: &str, _line: &str) {}
    /// A sensor command started after an edit (`cargo clippy -p x`): the
    /// pane shows `checking · <command>` with the waiting dots.
    fn sensor_started(&self, _command: &str) {}
    /// A sensor command ended, or the budget skipped the rest.
    fn sensor_finished(&self, _view: &SensorView) {}
    /// A line the user queued while the turn ran went into it, as a user
    /// message after the pending tool results.
    fn steered(&self, _text: &str) {}
    /// The turn stopped before a model call saw these steered lines: the
    /// pane puts them back in the input.
    fn steer_returned(&self, _lines: &[String]) {}
    /// The turn waits out a usage limit: the waiting line (`waiting for
    /// the limit to reset · resumes at 14:05 · Esc stops waiting`), or
    /// `None` when the wait ended.
    fn limit_wait(&self, _line: Option<&str>) {}
    /// A subagent started (`true`) or stopped waiting out a usage limit.
    fn child_limit_wait(&self, _child: &str, _waiting: bool) {}
    /// A model's tool call ended: what the call did (`record`), the result
    /// text the model gets (secrets redacted) and the row's verdict
    /// (`blocked` for a denied call). A subagent's hand-back is built from
    /// these.
    fn call_done(&self, _record: &crate::facts::CallRecord, _text: &str, _verdict: &str) {}
}

/// An observer that ignores everything.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullObserver;

impl TurnObserver for NullObserver {
    fn text_delta(&self, _s: &str) {}
    fn tool_started(&self, _call: &ToolCallView) {}
    fn tool_finished(&self, _call: &ToolCallView, _outcome_summary: &str, _verdict: &str) {}
    fn status(&self, _line: StatusLine) {}
    fn context_line(&self, _line: &str) {}
    fn ask(&self, _ask: AskView) {}
    fn note(&self, _kind: NoteKind, _text: &str) {}
}
