//! The views the agent fills, the policy, and the decisions it gets back.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The four context strategies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Select,
    Write,
    Compress,
    Isolate,
}

impl Strategy {
    pub const ALL: [Strategy; 4] = [
        Strategy::Select,
        Strategy::Write,
        Strategy::Compress,
        Strategy::Isolate,
    ];

    /// Index into [`StrategyPolicy::enabled`].
    pub fn index(self) -> usize {
        match self {
            Strategy::Select => 0,
            Strategy::Write => 1,
            Strategy::Compress => 2,
            Strategy::Isolate => 3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Strategy::Select => "select",
            Strategy::Write => "write",
            Strategy::Compress => "compress",
            Strategy::Isolate => "isolate",
        }
    }
}

/// One tool call as the strategist sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallView {
    pub id: String,
    pub tool: String,
    pub input: Value,
    /// For `read`: the file's size in tokens, estimated by the agent from its
    /// length. `None` when unknown (missing file, not a read).
    #[serde(default)]
    pub size_tokens: Option<u64>,
    /// For `bash`: the name of the brief Command entry this command matched,
    /// when it matched one. The strategist then routes it to the sensor.
    #[serde(default)]
    pub command_match: Option<String>,
    /// For `read`: the file's current stamp (length and mtime folded
    /// together, or a content hash). Compared with [`ReadRecord::stamp`].
    #[serde(default)]
    pub stamp: Option<u64>,
}

/// A 1-based line range as `read` takes it. `end: None` means to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRange {
    pub start: u32,
    pub end: Option<u32>,
}

impl LineRange {
    /// A range, or `None` when `end` is before `start`. `start` 0 reads as 1.
    pub fn new(start: u32, end: Option<u32>) -> Option<LineRange> {
        let start = start.max(1);
        match end {
            Some(e) if e < start => None,
            _ => Some(LineRange { start, end }),
        }
    }

    /// True when every line of `other` is inside `self`.
    pub fn covers(&self, other: &LineRange) -> bool {
        if other.start < self.start {
            return false;
        }
        match (self.end, other.end) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(a), Some(b)) => b <= a,
        }
    }
}

/// Where the result of an earlier read lives now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Residence {
    /// Still in the live context, verbatim.
    Live,
    /// Demoted or spilled: the shaped result sits in a spill file.
    Spilled {
        path: PathBuf,
        range: Option<LineRange>,
        tokens: u64,
    },
    /// Gone from context with no spill copy.
    Dropped,
}

/// A read this session. `range: None` means the whole file. Records
/// verbatim file content only, never an outline: an outline is not a read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadRecord {
    pub path: PathBuf,
    pub range: Option<LineRange>,
    pub turn: u32,
    pub tokens: u64,
    /// The file was edited (by any tool) after this read.
    pub edited_since: bool,
    pub residence: Residence,
    /// The file's stamp when it was read. When this and the call's stamp are
    /// both known and differ, the read is stale whatever `edited_since` says.
    #[serde(default)]
    pub stamp: Option<u64>,
    /// Total lines in the file, when known; prices a sub-range of a wider read.
    #[serde(default)]
    pub lines: Option<u32>,
}

/// A bash command run this session and the size of its output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BashRecord {
    pub cmd: String,
    /// The `cwd` the command ran in, as the model passed it; `None` for the
    /// workspace root. Runs are matched on (cmd, cwd).
    #[serde(default)]
    pub cwd: Option<String>,
    pub tokens: u64,
    pub spilled: bool,
}

/// What the session knows so far. `read_only_streak*` count the consecutive
/// read-only calls in the current turn before this one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionStats {
    pub turn: u32,
    pub calls_this_turn: u32,
    pub read_only_streak: u32,
    pub read_only_streak_tokens: u64,
    pub reads: Vec<ReadRecord>,
    pub bash_runs: Vec<BashRecord>,
    /// Notes written this session.
    pub notes: u32,
    /// `notes` as it stood when the current turn began.
    pub notes_at_turn_start: u32,
    /// An isolate decision was already applied this turn.
    pub isolated_this_turn: bool,
    /// The `agent` tool is installed for this session.
    pub agent_tool: bool,
    /// The team depth allows one more child.
    pub depth_allows: bool,
    /// The model's last text before the current read-only burst.
    pub last_model_text: String,
    /// One-line summaries of the calls in the current burst (`read src/a.rs`).
    pub streak_calls: Vec<String>,
    /// `LedgerStats::compactions` when the last pressure note was given.
    pub pressure_noted_at: Option<u32>,
}

/// The context ledger's numbers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerStats {
    pub used: u64,
    pub window: u64,
    pub soft_cap_pct: u8,
    pub reserve: u64,
    pub l4_tokens: u64,
    pub last_compaction_turn: Option<u32>,
    /// Compactions so far this session.
    pub compactions: u32,
}

/// What precedent knows about the repo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrecedentView {
    /// Paths unchanged since precedent recorded them.
    pub unchanged: Vec<PathBuf>,
    /// Recorded outlines per path.
    pub outlines: Vec<(PathBuf, String)>,
    pub blocked: Vec<String>,
}

/// How far the strategist goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Decide and apply.
    #[default]
    Auto,
    /// Decide, but only tell the model; the call runs as asked.
    Advise,
    /// Every call passes.
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrategyPolicy {
    pub mode: Mode,
    pub outline_over_tokens: u64,
    pub reread_stub: bool,
    pub spill_over_tokens: u64,
    pub grep_cap: usize,
    /// Isolate once this many read-only calls came before the current one in
    /// the turn: with 6, the 7th read-only call moves to a child.
    pub isolate_after_calls: u32,
    pub isolate_after_tokens: u64,
    pub note_on_pressure_pct: u8,
    /// Per strategy, indexed by [`Strategy::index`].
    pub enabled: [bool; 4],
}

impl Default for StrategyPolicy {
    fn default() -> Self {
        Self {
            mode: Mode::Auto,
            outline_over_tokens: 8_000,
            reread_stub: true,
            spill_over_tokens: 4_000,
            grep_cap: 200,
            isolate_after_calls: 6,
            isolate_after_tokens: 20_000,
            note_on_pressure_pct: 50,
            enabled: [true; 4],
        }
    }
}

impl StrategyPolicy {
    /// Rejects settings that would make a rule fire on every call or cap
    /// results to nothing. Called once when the policy is loaded.
    pub fn validate(&self) -> Result<(), String> {
        if self.grep_cap == 0 {
            return Err("context strategy: grep_cap must be at least 1".into());
        }
        if self.isolate_after_calls == 0 {
            return Err("context strategy: isolate_after_calls must be at least 1".into());
        }
        Ok(())
    }

    pub fn allows(&self, s: Strategy) -> bool {
        self.enabled[s.index()]
    }
}

/// Everything one decision may look at.
#[derive(Debug, Clone, Copy)]
pub struct Situation<'a> {
    pub call: &'a ToolCallView,
    pub session: &'a SessionStats,
    pub ledger: &'a LedgerStats,
    pub precedent: Option<&'a PrecedentView>,
    pub policy: &'a StrategyPolicy,
    /// The workspace root; paths are matched relative to it.
    pub workspace: &'a Path,
    /// The model passed `whole: true` / `raw: true` / `keep: true` on this
    /// call ([`crate::take_override`] detects and strips them).
    pub override_flag: bool,
}

/// Why a decision was taken, in one transcript line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reason {
    pub strategy: Strategy,
    /// `strategy · what (before → after)`.
    pub line: String,
    pub saved_estimate: u64,
    /// A follow-up for the model, appended after the result when present.
    #[serde(default)]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    Toon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SummaryKind {
    Build,
    Test,
    Log,
}

/// A step applied to a result after the call ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// Write the result to a spill file; keep a preview in context.
    Spill,
    /// Keep the first `n` rows; say how many more and how to narrow.
    Cap(usize),
    Encode(Encoding),
    Summarise(SummaryKind),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "decision")]
pub enum Decision {
    /// Run the call as is.
    Pass,
    /// Run this call instead; the original id keeps the result.
    Rewrite { call: ToolCallView, why: Reason },
    /// Do not run; return this text as the result.
    ServeStub { text: String, why: Reason },
    /// Run, then apply the shapes in order.
    RunThenShape { shapes: Vec<Shape>, why: Reason },
    /// Run as is, add a note for the model and the transcript.
    Advise { note: String, why: Reason },
    /// Run the next exploration as a child agent.
    Isolate {
        task: String,
        tools: Vec<String>,
        why: Reason,
    },
    /// Before a model call: compact the context down to `target` tokens.
    Compact { target: u64, why: Reason },
}

impl Decision {
    pub fn reason(&self) -> Option<&Reason> {
        match self {
            Decision::Pass => None,
            Decision::Rewrite { why, .. }
            | Decision::ServeStub { why, .. }
            | Decision::RunThenShape { why, .. }
            | Decision::Advise { why, .. }
            | Decision::Isolate { why, .. }
            | Decision::Compact { why, .. } => Some(why),
        }
    }
}
