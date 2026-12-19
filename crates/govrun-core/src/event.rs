use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::engine::EngineId;

/// Serializes an `f64` that must always be a finite, JSON-representable
/// number: non-finite values (NaN, +inf, -inf) collapse to `0.0` on the way
/// out, and `null` (or any non-finite value) is read back as `0.0` on the
/// way in. This keeps cost figures well-formed even if a model call reports
/// a bad number, and stays backward compatible with files where a
/// non-finite value was previously written out as JSON `null`.
mod finite_f64 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let v = if value.is_finite() { *value } else { 0.0 };
        serializer.serialize_f64(v)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<f64, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<f64>::deserialize(deserializer)?;
        match opt {
            Some(v) if v.is_finite() => Ok(v),
            _ => Ok(0.0),
        }
    }
}

/// A single recorded event in a task's timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: Uuid,
    pub task_id: Uuid,
    pub at: DateTime<Utc>,
    pub kind: EventKind,
    /// The audit chain: the lowercase hex SHA-256 of the row before this
    /// one in its task file (the whole JSON line as written, without its
    /// newline), or of the task id for the first row. Set by the audit
    /// writer; every other reader ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
}

/// One changed file within a `ChangeSet` event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub protected: bool,
}

/// How a [`EventKind::NetworkDestination`] is known: a connection the
/// harness made or saw, or a destination the call named before it ran
/// (what the call then connected to is not seen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestSource {
    #[default]
    Connected,
    Named,
}

impl DestSource {
    pub fn is_connected(&self) -> bool {
        *self == DestSource::Connected
    }

    pub fn is_named(&self) -> bool {
        *self == DestSource::Named
    }
}

/// The outcome of a tool-permission check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Allow,
    Deny,
    Ask,
}

impl VerdictKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerdictKind::Allow => "allow",
            VerdictKind::Deny => "deny",
            VerdictKind::Ask => "ask",
        }
    }
}

/// The `rule` of the `Verdict` row the gate writes for an observed call
/// that no rule decided: it ran by default, and the audit says so on its
/// own rather than by the absence of a verdict. Its verdict is `allow`.
pub const RECORDED_RULE: &str = "recorded · default";

/// True for the explicit `recorded` verdict of an observed call (see
/// [`RECORDED_RULE`]): an `allow` no rule decided and nothing enforced.
pub fn is_recorded_verdict(verdict: VerdictKind, rule: Option<&str>) -> bool {
    verdict == VerdictKind::Allow && rule == Some(RECORDED_RULE)
}

/// The `rule` of the `Verdict` row the gate writes for a command the user
/// ran from the harness input (`!<command>`): the user is the caller, so
/// no rule decided it and nobody was asked. Its verdict is `allow`; read
/// together the row is the verdict word [`USER_VERDICT`].
pub const USER_RULE: &str = "run by you";

/// The verdict word of a user-run call (see [`USER_RULE`]).
pub const USER_VERDICT: &str = "user";

/// True for the `user` verdict of a command the user ran from the
/// harness (see [`USER_RULE`]): an `allow` the user's own run decided.
pub fn is_user_verdict(verdict: VerdictKind, rule: Option<&str>) -> bool {
    verdict == VerdictKind::Allow && rule == Some(USER_RULE)
}

/// The `reason` of the `Verdict` row that closes an ask because the turn
/// was stopped before an answer: the call was not run, and readers show
/// it as `not run · interrupted` rather than counting it as blocked.
pub const INTERRUPTED_REASON: &str = "interrupted";

/// The reason on a deny no person gave: an unattended run (`govrun run
/// --queue`) met an ask with nobody to answer it. Readers show it as
/// `denied: nobody to answer`, not as the user's deny.
pub const UNATTENDED_REASON: &str = "unattended: nobody to answer";

/// What asking for a verdict came to: a decision, no matching rule, or
/// no answer because the rules could not be fetched (an app error, which
/// is not the same as no rule).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerdictOutcome {
    Decided(VerdictKind, Option<String>),
    NoRule,
    Unavailable(String),
}

/// The severity of a detection flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

/// The kind of event, and its payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    TaskStarted {
        engine: EngineId,
        model: String,
        cwd: String,
        /// The govrun process that launched the task, so another govrun
        /// can tell a task running elsewhere from an orphaned record.
        /// Absent in records written before it was added.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        /// App verdicts decide this task's tool calls (`Some(true)`), or
        /// govrun only observes it (`Some(false)`: standalone, or the
        /// user's Guard plugin enforces). Absent in older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enforced: Option<bool>,
        /// How many app tool-permission rules applied at launch, when the
        /// app was asked. Absent when unknown and in older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rules: Option<u32>,
        /// The agent's name: given with `--name` or in the form, else
        /// derived from the prompt or the workspace (see
        /// [`default_agent_name`]). Absent in older records, which show
        /// the workspace-derived default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The native harness's session this task ran in (its log
        /// `.govrun/sessions/<session>.jsonl`): a resumed run has a new
        /// task id and the same session. Absent in older records and for
        /// other engines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// The task this one continues: `/clear` ended that one
        /// (`cleared`) and began this one in the same harness, so receipts
        /// and `govrun summary` can chain them. Absent otherwise and in
        /// older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continues: Option<Uuid>,
    },
    ModelCall {
        provider: String,
        model: String,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(with = "finite_f64")]
        cost_usd: f64,
        latency_ms: u64,
        context_files: Vec<String>,
        /// Where the call went when the provider name alone does not say
        /// (Bedrock: `region us-east-1, credentials sso`). Never a key or
        /// a key id. Absent for other providers and in older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        /// Of `input_tokens`, the tokens read from the provider's prompt
        /// cache. Zero (and absent) in older records and when none.
        #[serde(default, skip_serializing_if = "is_zero")]
        cache_read_tokens: u64,
        /// Of `input_tokens`, the tokens written to the prompt cache.
        /// Zero (and absent) in older records and when none.
        #[serde(default, skip_serializing_if = "is_zero")]
        cache_write_tokens: u64,
    },
    /// One call to a decision model (TypeSafe Jev, OpenAI Decisions): typed
    /// answers to named questions, never text. The state the model judged
    /// is never written here (it can hold file content); only the question
    /// ids, the answers and the numbers.
    Decision {
        model: String,
        /// Where the call went (`typesafe systemone`, `openai decisions`).
        route: String,
        question_ids: Vec<String>,
        answers: Vec<AuditAnswer>,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(with = "finite_f64")]
        cost_usd: f64,
        /// The response carried no usage: the zero tokens and zero cost
        /// mean unknown, not free (like `UsageMissing`).
        #[serde(default, skip_serializing_if = "is_false")]
        cost_unknown: bool,
        latency_ms: u64,
        /// What the caller asked the decision for (`approval routing`).
        purpose: String,
    },
    /// The session's decision model changed (picked, cleared, or turned
    /// off by the offline profile): the launcher shows `<llm> +
    /// <decision>` from it before any decision call. `None` is no
    /// decision model.
    DecisionSlot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The session's key was checked with the vendor before the input
    /// opened (a free model list, never a generation): the provider and
    /// the outcome (`ok`, `rejected`, `unknown`, `skipped`). Never the key.
    KeyCheck {
        provider: String,
        outcome: String,
    },
    /// A model call whose stream carried no usage report: the `ModelCall`
    /// row before it has zero tokens and zero cost, which means unknown, not
    /// free. Receipts count these apart and say so.
    UsageMissing {
        provider: String,
        model: String,
    },
    /// The native harness is about to send a model call: the request's
    /// token estimate (`~N`), which is the context reading while the call
    /// is in flight. The next `ModelCall` measures it; an `Interrupted`
    /// before one means the call was cut. Written by the native harness
    /// only; other engines never do.
    ModelCallStarted {
        #[serde(default)]
        tokens_estimate: u64,
    },
    /// A tool call the engine is about to run, recorded from its pre-tool
    /// hook before the tool runs. The next `ToolCall` for the same tool
    /// completes it; one never completed was still running (or was cut
    /// off) when the record ends.
    ToolCallStarted {
        tool: String,
        /// The command or first path, when the input has one.
        summary: String,
        /// What the call names, the way the pane's tool row does: the
        /// redacted command for bash, the redacted path or pattern for
        /// other tools (`bash · ls -la`). Empty in records written before
        /// it was added (and when the input names nothing).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        subject: String,
    },
    /// A sensor (a post-edit check such as a build or a linter) began.
    SensorStarted {
        /// The command the sensor runs, redacted.
        command: String,
    },
    /// A sensor ended: whether its check passed and how long it took.
    SensorFinished {
        command: String,
        ok: bool,
        elapsed_ms: u64,
    },
    ToolCall {
        tool: String,
        command: Option<String>,
        paths: Vec<String>,
        exit_code: Option<i32>,
        bytes_returned: u64,
        /// The tool's error when it returned one (its first line, secrets
        /// redacted), so a failure that carries no exit code (a read of a
        /// missing file) still reads as an error and not as recorded.
        /// Absent when the tool succeeded and in older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ChangeSet {
        files: Vec<ChangedFile>,
    },
    NetworkDestination {
        host: String,
        port: u16,
        initiator: String,
        /// Whether the harness saw the connection (fetch, a remote MCP
        /// server) or only read the destination in the call's words (a
        /// shell command, an MCP argument). Absent on connected rows and
        /// in older records.
        #[serde(default, skip_serializing_if = "DestSource::is_connected")]
        source: DestSource,
    },
    SubagentSpawned {
        child_task_id: Uuid,
        engine: EngineId,
        model: String,
    },
    Verdict {
        tool: String,
        verdict: VerdictKind,
        rule: Option<String>,
        /// Why the verdict was reached when no rule or answer decided it:
        /// [`INTERRUPTED_REASON`] on the `deny` that closes an ask because
        /// the turn was stopped before an answer (the call never ran and
        /// is not a block). Absent otherwise and in older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The app could not be asked for a verdict on a tool call (its rules
    /// did not load); the call ran unchecked, which is not the same as
    /// "no rule".
    VerdictUnavailable {
        tool: String,
        reason: String,
    },
    /// The SecureVector app link switched mid-session: `connected` when an
    /// app began answering, `lost` when it stopped.
    AppLink {
        state: String,
        address: String,
    },
    Flag {
        severity: Severity,
        rule: String,
        what: String,
        where_to: Option<String>,
    },
    TaskFinished {
        #[serde(with = "finite_f64")]
        cost_usd: f64,
        files_changed: u32,
        flags: u32,
        /// The launched harness's exit code. Absent in records written
        /// before it was added.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Why the task ended. Absent in older records, where the exit
        /// code decides (see [`FinishReason::from_exit_code`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<FinishReason>,
        /// Why a failed task failed: the failure's first line, redacted
        /// and cut to 80 columns. Absent in older records and on any
        /// other finish.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Guidance (a project instructions file, a skill) was loaded into the
    /// native harness's context.
    GuideApplied {
        source: String,
        tokens: u32,
    },
    /// A model's tool call that did not parse went through the one strict
    /// repair (`how`: `arguments` for broken JSON text, `text` for a call
    /// written as text, `types` for an argument of an obvious wrong type).
    /// `repaired` is false when no repair validated and the model got a
    /// corrective result instead of a run. The input is never recorded.
    ToolCallRepair {
        tool: String,
        how: String,
        repaired: bool,
    },
    /// Lessons distilled from this repo's past sessions (the mistakes
    /// list) went into the native harness's context at task start:
    /// `count` lessons, `tokens` in the block, drawn from `sessions`
    /// recorded sessions. Written once per session, never when the
    /// history is empty or lessons are off.
    LessonsApplied {
        #[serde(default)]
        count: u32,
        #[serde(default)]
        tokens: u32,
        #[serde(default)]
        sessions: u32,
    },
    /// A sensor (formatter, linter, test run) ran after a change.
    SensorRan {
        tool: String,
        findings: u32,
        corrected: bool,
        summary: String,
    },
    /// A hook ran (see [`crate::ext`]): its name, the event it ran on,
    /// what it answered (`continue`, `deny · …`, `ask · …`, `hook error ·
    /// …`) and how long it took.
    HookRan {
        name: String,
        event: String,
        outcome: String,
        ms: u64,
    },
    /// A tool call paused for the user's answer.
    Ask {
        tool: String,
        ask_id: String,
        justification: String,
    },
    /// The user answered a paused call (`allow` or `deny`).
    AskResolved {
        ask_id: String,
        answer: String,
        /// Where the answer came from when not this machine's keyboard
        /// (`remote:ntfy`). Older logs have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
    },
    /// The native harness's context use after a model call: tokens in the
    /// window, the window, the compaction threshold, results spilled to
    /// disk, and compactions so far.
    ContextUsage {
        used: u32,
        window: u32,
        soft_cap_pct: u8,
        spills: u32,
        compactions: u32,
    },
    /// The user stopped a turn (Ctrl-C) before the model ended it. Written
    /// when the turn closes, before the `TaskFinished` that ends the
    /// session (`stopped_by_you`).
    Interrupted {
        /// The turn that was stopped, 1-based.
        turn: u32,
        /// Input tokens the turn sent to the provider so far, as an
        /// estimate: the measured input of its finished calls plus the
        /// request estimate of a call cut mid-stream (the provider never
        /// reported or priced that one).
        tokens_sent_estimate: u64,
    },
    /// The user reverted one of the agent's file changes (`/undo`): the
    /// file, the checkpoint it came back from, and who did it (always
    /// `user`; the agent has no way to undo).
    Undo {
        path: String,
        checkpoint: u32,
        by: String,
    },
    /// The user went back to before turn `to_turn` (`/rewind`): the
    /// files restored (each also has its own `Undo` row), and who did it
    /// (always `user`).
    Rewind {
        to_turn: u32,
        files: u32,
        by: String,
    },
    /// Savings the native harness counted (see [`crate::savings`]): a
    /// source key (`strategist`, `compaction`, `precedent`, `cache`,
    /// `runaway`), the tokens and dollars since its last `Saved` row for
    /// that source, and how many savings that was. Written at the end of
    /// a turn and after a manual compaction, so `govrun summary` and the
    /// monthly figure read the ledger back without recomputing it.
    Saved {
        source: String,
        tokens: u64,
        #[serde(with = "finite_f64")]
        usd: f64,
        #[serde(default)]
        count: u32,
    },
    /// A model call was refused for a usage limit and the native harness
    /// waits instead of failing the turn: the provider, when the call is
    /// tried again if the provider said (`None`: tried at intervals) and
    /// why. A `limit` flag records how the wait ended.
    LimitWait {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<chrono::DateTime<chrono::Utc>>,
        reason: String,
    },
    /// The session's terminal changed hands in place: `to` is `launcher`
    /// when the harness grew into the launcher (`/launcher`, `n n`) and
    /// `harness` when the launcher let it go again (`/launcher off`);
    /// `pid` is that launcher's process, the one the session vouched for.
    Handover {
        to: String,
        pid: u32,
    },
    /// An image entered the model's context: `source` is `user` (an
    /// attachment) or `agent` (the `read` tool), with the file's path,
    /// size in bytes, SHA-256 and media type. Never the bytes.
    Image {
        source: String,
        path: String,
        bytes: u64,
        sha256: String,
        media_type: String,
    },
    /// A finished task's row in the learning record
    /// (`.govrun/learning/record.jsonl`): the task fingerprint
    /// (a hash, never the text), the model, the attempt, the approach that
    /// ran, the check (`passed`, `failed` or `none`, with its exit code),
    /// the cost, the turns and how it stopped. The audit is the source;
    /// the file is the fast index.
    Learning {
        fingerprint: String,
        model: String,
        #[serde(default)]
        attempt: u32,
        approach: String,
        check: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit: Option<i32>,
        #[serde(with = "finite_f64")]
        cost_usd: f64,
        #[serde(default)]
        turns: u32,
        stop: String,
        /// `session`, `queue`, `goal`, `subagent` or `bench`.
        #[serde(default)]
        source: String,
    },
    /// The user rated the last finished task (`/rate`, or the proactive
    /// line): 1 bad, 2 ok, 3 good, with the approach that ran and the
    /// task fingerprint, never the task text.
    Rating {
        value: u8,
        approach: String,
        task: String,
    },
    /// A row of a kind this binary does not know (written by a newer
    /// GovRun). Readers keep it and count it; nothing writes it.
    #[serde(other)]
    Unknown,
}

/// Percent of `window` that `used` fills (0 for an empty window).
pub fn context_pct(used: u32, window: u32) -> u32 {
    if window == 0 {
        return 0;
    }
    (u64::from(used) * 100 / u64::from(window)) as u32
}

/// `41% · 82k of 200k`: the short form of a context reading.
pub fn context_detail(used: u32, window: u32) -> String {
    format!(
        "{}% · {}k of {}k",
        context_pct(used, window),
        (used + 500) / 1000,
        (window + 500) / 1000
    )
}

/// `CONTEXT ▓▓▓▓▓░░░░░ 41% · 82k of 200k · compacts at 60% · 3 spilled`,
/// with `full`/`empty` as the bar's cells (`#`/`-` without colour).
pub fn context_usage_line(
    used: u32,
    window: u32,
    soft_cap_pct: u8,
    spills: u32,
    full: char,
    empty: char,
) -> String {
    let filled = context_pct(used, window).div_ceil(10).min(10) as usize;
    let bar: String = std::iter::repeat_n(full, filled)
        .chain(std::iter::repeat_n(empty, 10 - filled))
        .collect();
    format!(
        "CONTEXT {bar} {} · compacts at {soft_cap_pct}% · {spills} spilled",
        context_detail(used, window)
    )
}

/// The `purpose` prefix of a [`EventKind::Decision`] row asked for an ask:
/// `ask:<ask id>`.
pub const ASK_PURPOSE_PREFIX: &str = "ask:";

/// One answer of a [`EventKind::Decision`] row: the question id, the kind
/// (`choice`, `score`, `yes_no`, `refusal`), the value as text (the chosen
/// option, the level and score, or the yes probability; empty for a
/// refusal) and the model's confidence when it gave one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditAnswer {
    pub id: String,
    pub kind: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Why a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// The engine exited 0.
    Completed,
    /// The engine exited with an error code.
    Failed,
    /// The user stopped it (`x` in the view, or quitting it).
    StoppedByYou,
    /// A signal or a lost terminal ended it, or no exit code was recorded.
    Interrupted,
    /// `/clear`: the session ended cleanly and a fresh one took its place
    /// in the same terminal.
    Cleared,
}

impl FinishReason {
    /// The state word shown for a task that ended this way.
    pub fn as_str(self) -> &'static str {
        match self {
            FinishReason::Completed => "completed",
            FinishReason::Failed => "failed",
            FinishReason::StoppedByYou => "stopped by you",
            FinishReason::Interrupted => "interrupted",
            FinishReason::Cleared => "cleared",
        }
    }

    /// The reason an exit code implies: 0 completed, a signal (above 128)
    /// or no code interrupted, anything else failed.
    pub fn from_exit_code(code: Option<i32>) -> FinishReason {
        match code {
            Some(0) => FinishReason::Completed,
            Some(c) if c > 128 => FinishReason::Interrupted,
            Some(_) => FinishReason::Failed,
            None => FinishReason::Interrupted,
        }
    }

    /// The reason recorded in `events`' last `TaskFinished`, from its
    /// `reason` or else its exit code. `None` while no finish is recorded.
    pub fn of(events: &[Event]) -> Option<FinishReason> {
        events.iter().rev().find_map(|e| match &e.kind {
            EventKind::TaskFinished {
                exit_code, reason, ..
            } => Some(reason.unwrap_or_else(|| FinishReason::from_exit_code(*exit_code))),
            _ => None,
        })
    }
}

/// How many words of the prompt a default agent name keeps.
pub const NAME_WORDS: usize = 4;
/// The longest agent name kept, in characters.
pub const NAME_MAX_CHARS: usize = 48;

/// The default name of an agent: the first [`NAME_WORDS`] words of its
/// prompt, or the basename of its workspace when there is no prompt (or
/// the prompt is only whitespace). Control characters are dropped and the
/// result is at most [`NAME_MAX_CHARS`] characters.
pub fn default_agent_name(prompt: Option<&str>, cwd: &str) -> String {
    // Quotes go wherever they are, and punctuation at either end of a
    // word (`echo "test` names the agent `echo test`; `run the shell
    // command:` names it `run the shell command`); a word of punctuation
    // alone is dropped before the words are counted.
    let prompt: String = prompt
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let words: Vec<String> = prompt
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| !matches!(c, '"' | '\'' | '`' | '“' | '”' | '‘' | '’'))
                .collect::<String>()
                .trim_matches(|c: char| c.is_ascii_punctuation() || c == '…')
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .take(NAME_WORDS)
        .collect();
    let named = clean_name(&words.join(" "));
    if !named.is_empty() {
        return named;
    }
    let base = std::path::Path::new(cwd.trim_end_matches(['/', '\\']))
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let base = clean_name(&base);
    if base.is_empty() {
        "agent".to_string()
    } else {
        base
    }
}

/// A name as given (`--name`, the form): trimmed, control characters
/// dropped, at most [`NAME_MAX_CHARS`] characters; `None` when nothing is
/// left.
pub fn given_agent_name(name: Option<&str>) -> Option<String> {
    let n = clean_name(name?);
    (!n.is_empty()).then_some(n)
}

fn clean_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(NAME_MAX_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// The name of the agent `events` record: the name in its `TaskStarted`,
/// else (older records) the default from its workspace. `None` without a
/// `TaskStarted`.
pub fn recorded_name(events: &[Event]) -> Option<String> {
    events.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { name, cwd, .. } => {
            Some(given_agent_name(name.as_deref()).unwrap_or_else(|| default_agent_name(None, cwd)))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_0_1_0_destination_row_parses_as_connected_and_a_named_one_round_trips() {
        let old =
            r#"{"type":"network_destination","host":"docs.rs","port":443,"initiator":"fetch"}"#;
        let k: EventKind = serde_json::from_str(old).unwrap();
        assert!(matches!(
            k,
            EventKind::NetworkDestination { ref host, port: 443, source: DestSource::Connected, .. }
                if host == "docs.rs"
        ));
        // A connected row is written as 0.1.0 wrote it.
        assert_eq!(serde_json::to_string(&k).unwrap(), old);
        let named = EventKind::NetworkDestination {
            host: "example.com".to_string(),
            port: 443,
            initiator: "bash".to_string(),
            source: DestSource::Named,
        };
        let text = serde_json::to_string(&named).unwrap();
        assert!(text.contains(r#""source":"named""#), "{text}");
        let back: EventKind = serde_json::from_str(&text).unwrap();
        assert!(matches!(
            back,
            EventKind::NetworkDestination {
                source: DestSource::Named,
                ..
            }
        ));
    }

    #[test]
    fn default_names_come_from_the_prompt_then_the_workspace() {
        assert_eq!(
            default_agent_name(Some("  fix the login bug in auth.rs please"), "/w/app"),
            "fix the login bug"
        );
        assert_eq!(default_agent_name(Some("refactor"), "/w/app"), "refactor");
        assert_eq!(
            default_agent_name(Some("run the shell command: ls -la"), "/w/app"),
            "run the shell command"
        );
        assert_eq!(default_agent_name(Some("fix it..."), "/w/app"), "fix it");
        assert_eq!(default_agent_name(Some("?!"), "/w/app"), "app");
        assert_eq!(default_agent_name(None, "/home/me/shop-api"), "shop-api");
        assert_eq!(
            default_agent_name(Some("   "), "/home/me/shop-api/"),
            "shop-api"
        );
        assert_eq!(default_agent_name(None, "/"), "agent");
        assert_eq!(default_agent_name(Some("a\x1b[2Jb c"), "/w"), "a 2Jb c");
        assert_eq!(default_agent_name(Some("echo \"test"), "/w"), "echo test");
        assert_eq!(
            default_agent_name(Some("say 'hi' to \"the\" world now"), "/w"),
            "say hi to the"
        );
        assert_eq!(
            default_agent_name(Some("- fix, the bug!"), "/w"),
            "fix the bug"
        );
        assert_eq!(given_agent_name(Some("  ")), None);
        assert_eq!(
            given_agent_name(Some(" docs pass ")),
            Some("docs pass".into())
        );
        let long = "x".repeat(80);
        assert_eq!(
            default_agent_name(Some(&long), "/w").chars().count(),
            NAME_MAX_CHARS
        );
    }

    #[test]
    fn ask_resolved_round_trips_with_and_without_via() {
        let old = r#"{"type":"ask_resolved","ask_id":"c1","answer":"allow"}"#;
        let k: EventKind = serde_json::from_str(old).expect("older row parses");
        assert!(matches!(&k, EventKind::AskResolved { via: None, .. }));
        assert_eq!(serde_json::to_string(&k).unwrap(), old);
        let remote = EventKind::AskResolved {
            ask_id: "c2".into(),
            answer: "deny".into(),
            via: Some(crate::remote::REMOTE_NTFY_VIA.into()),
        };
        let text = serde_json::to_string(&remote).unwrap();
        assert!(text.contains(r#""via":"remote:ntfy""#), "{text}");
        let back: EventKind = serde_json::from_str(&text).unwrap();
        assert!(matches!(back, EventKind::AskResolved { via: Some(v), .. } if v == "remote:ntfy"));
    }

    #[test]
    fn an_older_record_without_a_name_reads_its_workspace() {
        let task_id = Uuid::new_v4();
        let json = format!(
            r#"{{"id":"{}","task_id":"{task_id}","at":"2026-09-23T10:00:00Z","kind":{{"type":"task_started","engine":"codex","model":"gpt-5","cwd":"/w/billing"}}}}"#,
            Uuid::new_v4()
        );
        let ev: Event = serde_json::from_str(&json).expect("parse");
        assert_eq!(recorded_name(&[ev]).as_deref(), Some("billing"));
    }

    #[test]
    fn a_cleared_session_chains_to_the_one_it_continues() {
        let old = Uuid::new_v4();
        let ev = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            at: Utc::now(),
            kind: EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "m".to_string(),
                cwd: "/w".to_string(),
                pid: Some(7),
                enforced: Some(false),
                rules: None,
                name: Some("a".to_string()),
                session: Some("s".to_string()),
                continues: Some(old),
            },
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains(&format!("\"continues\":\"{old}\"")), "{json}");
        let back: Event = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back.kind,
            EventKind::TaskStarted { continues: Some(c), .. } if c == old
        ));
        // Absent when it continues nothing, and in older records.
        let mut first = ev.clone();
        if let EventKind::TaskStarted { continues, .. } = &mut first.kind {
            *continues = None;
        }
        let json = serde_json::to_string(&first).unwrap();
        assert!(!json.contains("continues"), "{json}");
        let older = json.replace(",\"session\":\"s\"", "");
        let back: Event = serde_json::from_str(&older).unwrap();
        assert!(matches!(
            back.kind,
            EventKind::TaskStarted {
                continues: None,
                session: None,
                ..
            }
        ));
    }

    fn sample_events(task_id: Uuid) -> Vec<Event> {
        let now = Utc::now();
        vec![
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::TaskStarted {
                    engine: EngineId::ClaudeCode,
                    model: "claude".to_string(),
                    cwd: "/tmp/project".to_string(),
                    pid: None,
                    enforced: None,
                    rules: None,
                    name: None,
                    session: None,
                    continues: None,
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::ModelCall {
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    provider: "anthropic".to_string(),
                    route: None,
                    model: "claude".to_string(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cost_usd: 0.01,
                    latency_ms: 250,
                    context_files: vec!["src/main.rs".to_string()],
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::ToolCall {
                    tool: "bash".to_string(),
                    command: Some("cargo test".to_string()),
                    paths: vec![],
                    exit_code: Some(0),
                    bytes_returned: 128,
                    error: None,
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::ChangeSet {
                    files: vec![ChangedFile {
                        path: "src/main.rs".to_string(),
                        added: 10,
                        removed: 2,
                        protected: false,
                    }],
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::NetworkDestination {
                    host: "api.anthropic.com".to_string(),
                    port: 443,
                    initiator: "govrun".to_string(),
                    source: DestSource::Connected,
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::SubagentSpawned {
                    child_task_id: Uuid::new_v4(),
                    engine: EngineId::Native,
                    model: "claude".to_string(),
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::Verdict {
                    tool: "bash".to_string(),
                    verdict: VerdictKind::Allow,
                    rule: Some("default-allow".to_string()),
                    reason: None,
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::Flag {
                    severity: Severity::High,
                    rule: "secret-exfil".to_string(),
                    what: "possible API key in output".to_string(),
                    where_to: Some("stdout".to_string()),
                },
            },
            Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id,
                at: now,
                kind: EventKind::TaskFinished {
                    cost_usd: 0.05,
                    files_changed: 1,
                    flags: 1,
                    exit_code: None,
                    reason: None,
                    error: None,
                },
            },
        ]
    }

    #[test]
    fn round_trips_one_event_of_each_variant() {
        let task_id = Uuid::new_v4();
        for event in sample_events(task_id) {
            let json = serde_json::to_string(&event).expect("serialize");
            let back: Event = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back.id, event.id);
            assert_eq!(back.task_id, event.task_id);
            let back_json = serde_json::to_string(&back).expect("re-serialize");
            assert_eq!(json, back_json);
        }
    }

    #[test]
    fn tool_call_error_marker_round_trips_and_is_absent_by_default() {
        let task_id = Uuid::new_v4();
        let event = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::ToolCall {
                tool: "read".to_string(),
                command: None,
                paths: vec!["/w/repo/main.rs".to_string()],
                exit_code: None,
                bytes_returned: 0,
                error: Some("not found: /w/repo/main.rs".to_string()),
            },
        };
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!(json["kind"]["error"], "not found: /w/repo/main.rs");
        let back: Event = serde_json::from_value(json).expect("deserialize");
        match back.kind {
            EventKind::ToolCall {
                error, exit_code, ..
            } => {
                assert_eq!(error.as_deref(), Some("not found: /w/repo/main.rs"));
                assert_eq!(exit_code, None);
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }

        // A succeeded call writes no key, and an older row without one
        // reads as no error.
        let ok = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::ToolCall {
                tool: "read".to_string(),
                command: None,
                paths: vec![],
                exit_code: None,
                bytes_returned: 3,
                error: None,
            },
        };
        let json = serde_json::to_value(&ok).expect("serialize");
        assert!(json["kind"].get("error").is_none(), "{json}");
        let raw = serde_json::json!({
            "id": Uuid::new_v4(),
            "task_id": task_id,
            "at": Utc::now(),
            "kind": {
                "type": "tool_call",
                "tool": "read",
                "command": null,
                "paths": [],
                "exit_code": null,
                "bytes_returned": 3
            }
        });
        let old: Event = serde_json::from_value(raw).expect("deserialize an older row");
        assert!(matches!(old.kind, EventKind::ToolCall { error: None, .. }));
    }

    #[test]
    fn non_finite_cost_usd_serializes_and_round_trips_as_zero() {
        let task_id = Uuid::new_v4();
        let event = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "anthropic".to_string(),
                route: None,
                model: "claude".to_string(),
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: f64::NAN,
                latency_ms: 1,
                context_files: vec![],
            },
        };

        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!(json["kind"]["cost_usd"], serde_json::json!(0.0));

        let back: Event = serde_json::from_value(json).expect("deserialize");
        match back.kind {
            EventKind::ModelCall { cost_usd, .. } => assert_eq!(cost_usd, 0.0),
            other => panic!("expected ModelCall, got {other:?}"),
        }
    }

    #[test]
    fn null_cost_usd_deserializes_as_zero() {
        let task_id = Uuid::new_v4();
        let raw = serde_json::json!({
            "id": Uuid::new_v4(),
            "task_id": task_id,
            "at": Utc::now(),
            "kind": {
                "type": "task_finished",
                "cost_usd": null,
                "files_changed": 3,
                "flags": 0
            }
        });

        let event: Event = serde_json::from_value(raw).expect("deserialize null cost_usd");
        match event.kind {
            EventKind::TaskFinished { cost_usd, .. } => assert_eq!(cost_usd, 0.0),
            other => panic!("expected TaskFinished, got {other:?}"),
        }
    }

    #[test]
    fn finish_reasons_are_additive_and_fall_back_to_the_exit_code() {
        let old =
            r#"{"type":"task_finished","cost_usd":0.0,"files_changed":0,"flags":0,"exit_code":2}"#;
        let k: EventKind = serde_json::from_str(old).expect("old record parses");
        let ev = |kind| Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            at: Utc::now(),
            kind,
        };
        assert_eq!(FinishReason::of(&[ev(k)]), Some(FinishReason::Failed));
        let stopped = EventKind::TaskFinished {
            cost_usd: 0.0,
            files_changed: 0,
            flags: 0,
            exit_code: None,
            reason: Some(FinishReason::StoppedByYou),
            error: None,
        };
        let json = serde_json::to_string(&stopped).unwrap();
        assert!(json.contains(r#""reason":"stopped_by_you""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(
            FinishReason::of(&[ev(back)]),
            Some(FinishReason::StoppedByYou)
        );
        assert_eq!(
            FinishReason::from_exit_code(Some(0)),
            FinishReason::Completed
        );
        assert_eq!(
            FinishReason::from_exit_code(Some(129)),
            FinishReason::Interrupted
        );
        assert_eq!(
            FinishReason::from_exit_code(None),
            FinishReason::Interrupted
        );
        assert_eq!(FinishReason::StoppedByYou.as_str(), "stopped by you");
        assert_eq!(FinishReason::Cleared.as_str(), "cleared");
        assert_eq!(FinishReason::of(&[]), None);
        let started = r#"{"type":"tool_call_started","tool":"Bash","summary":"ls"}"#;
        assert!(matches!(
            serde_json::from_str::<EventKind>(started).unwrap(),
            EventKind::ToolCallStarted { .. }
        ));
    }

    #[test]
    fn sensor_rows_serialize_and_round_trip() {
        let started = EventKind::SensorStarted {
            command: "cargo check".into(),
        };
        let line = serde_json::to_string(&started).unwrap();
        assert_eq!(line, r#"{"type":"sensor_started","command":"cargo check"}"#);
        match serde_json::from_str::<EventKind>(&line).unwrap() {
            EventKind::SensorStarted { command } => assert_eq!(command, "cargo check"),
            other => panic!("{other:?}"),
        }
        let finished = EventKind::SensorFinished {
            command: "cargo check".into(),
            ok: false,
            elapsed_ms: 1_250,
        };
        let line = serde_json::to_string(&finished).unwrap();
        assert_eq!(
            line,
            r#"{"type":"sensor_finished","command":"cargo check","ok":false,"elapsed_ms":1250}"#
        );
        match serde_json::from_str::<EventKind>(&line).unwrap() {
            EventKind::SensorFinished {
                command,
                ok,
                elapsed_ms,
            } => assert_eq!(
                (command.as_str(), ok, elapsed_ms),
                ("cargo check", false, 1_250)
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn harness_audit_variants_round_trip_and_old_records_still_parse() {
        let kinds = [
            EventKind::GuideApplied {
                source: "AGENTS.md".to_string(),
                tokens: 120,
            },
            EventKind::SensorRan {
                tool: "cargo fmt".to_string(),
                findings: 2,
                corrected: true,
                summary: "2 files formatted".to_string(),
            },
            EventKind::Ask {
                tool: "bash".to_string(),
                ask_id: "call-1".to_string(),
                justification: "delete".to_string(),
            },
            EventKind::AskResolved {
                ask_id: "call-1".to_string(),
                answer: "allow".to_string(),
                via: None,
            },
            EventKind::LessonsApplied {
                count: 3,
                tokens: 140,
                sessions: 5,
            },
            EventKind::HookRan {
                name: "no-prod-db".to_string(),
                event: "before_tool".to_string(),
                outcome: "deny · production database".to_string(),
                ms: 12,
            },
        ];
        let tags = [
            "guide_applied",
            "sensor_ran",
            "ask",
            "ask_resolved",
            "lessons_applied",
            "hook_ran",
        ];
        for (kind, tag) in kinds.into_iter().zip(tags) {
            let json = serde_json::to_value(&kind).expect("serialize");
            assert_eq!(json["type"], serde_json::json!(tag));
            let back: EventKind = serde_json::from_value(json.clone()).expect("deserialize");
            assert_eq!(serde_json::to_value(&back).expect("re-serialize"), json);
        }
        let task_id = Uuid::new_v4();
        let old_file: String = sample_events(task_id)
            .iter()
            .map(|e| serde_json::to_string(e).expect("serialize") + "\n")
            .collect();
        let parsed: Vec<Event> = old_file
            .lines()
            .map(|l| serde_json::from_str(l).expect("old line parses"))
            .collect();
        assert_eq!(parsed.len(), sample_events(task_id).len());
    }

    #[test]
    fn a_started_row_carries_its_subject_and_an_interrupted_deny_its_reason() {
        // The new fields are optional on the wire: an older row reads with
        // them empty, and an empty one is not written.
        let old = r#"{"type":"tool_call_started","tool":"bash","summary":"bash · read"}"#;
        match serde_json::from_str::<EventKind>(old).unwrap() {
            EventKind::ToolCallStarted { subject, .. } => assert_eq!(subject, ""),
            other => panic!("{other:?}"),
        }
        let started = EventKind::ToolCallStarted {
            tool: "bash".into(),
            summary: "bash · read".into(),
            subject: "bash · ls -la".into(),
        };
        let json = serde_json::to_value(&started).unwrap();
        assert_eq!(json["subject"], serde_json::json!("bash · ls -la"));
        let bare = serde_json::to_value(EventKind::ToolCallStarted {
            tool: "bash".into(),
            summary: "bash · read".into(),
            subject: String::new(),
        })
        .unwrap();
        assert!(bare.get("subject").is_none(), "{bare}");

        let old = r#"{"type":"verdict","tool":"bash","verdict":"deny","rule":"user"}"#;
        match serde_json::from_str::<EventKind>(old).unwrap() {
            EventKind::Verdict { reason, .. } => assert_eq!(reason, None),
            other => panic!("{other:?}"),
        }
        let cut = EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Deny,
            rule: None,
            reason: Some(INTERRUPTED_REASON.into()),
        };
        let json = serde_json::to_value(&cut).unwrap();
        assert_eq!(json["reason"], serde_json::json!("interrupted"));
        let plain = serde_json::to_value(EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Deny,
            rule: Some("user".into()),
            reason: None,
        })
        .unwrap();
        assert!(plain.get("reason").is_none(), "{plain}");
    }

    #[test]
    fn an_interrupted_event_round_trips() {
        let kind = EventKind::Interrupted {
            turn: 3,
            tokens_sent_estimate: 744,
        };
        let json = serde_json::to_value(&kind).expect("serialize");
        assert_eq!(json["type"], serde_json::json!("interrupted"));
        assert_eq!(json["turn"], serde_json::json!(3));
        assert_eq!(json["tokens_sent_estimate"], serde_json::json!(744));
        let back: EventKind = serde_json::from_value(json.clone()).expect("deserialize");
        assert_eq!(serde_json::to_value(&back).expect("re-serialize"), json);
    }

    #[test]
    fn a_model_call_started_row_round_trips_and_defaults_its_estimate() {
        let kind = EventKind::ModelCallStarted {
            tokens_estimate: 4_120,
        };
        let json = serde_json::to_value(&kind).expect("serialize");
        assert_eq!(json["type"], serde_json::json!("model_call_started"));
        assert_eq!(json["tokens_estimate"], serde_json::json!(4_120));
        let back: EventKind = serde_json::from_value(json.clone()).expect("deserialize");
        assert_eq!(serde_json::to_value(&back).expect("re-serialize"), json);
        let bare: EventKind =
            serde_json::from_str(r#"{"type":"model_call_started"}"#).expect("default");
        assert!(matches!(
            bare,
            EventKind::ModelCallStarted { tokens_estimate: 0 }
        ));
    }

    #[test]
    fn context_usage_round_trips_and_reads_as_the_pane_line() {
        let kind = EventKind::ContextUsage {
            used: 82_000,
            window: 200_000,
            soft_cap_pct: 60,
            spills: 3,
            compactions: 1,
        };
        let json = serde_json::to_value(&kind).expect("serialize");
        assert_eq!(json["type"], serde_json::json!("context_usage"));
        let back: EventKind = serde_json::from_value(json.clone()).expect("deserialize");
        assert_eq!(serde_json::to_value(&back).expect("re-serialize"), json);
        assert_eq!(context_detail(82_000, 200_000), "41% · 82k of 200k");
        assert_eq!(
            context_usage_line(82_000, 200_000, 60, 3, '#', '-'),
            "CONTEXT #####----- 41% · 82k of 200k · compacts at 60% · 3 spilled"
        );
        assert_eq!(context_pct(5, 0), 0);
    }

    /// The route field is optional both ways: an older row without it
    /// still reads, and a row without a route writes no `route` key, so
    /// existing audit lines (and their chain hashes) are unchanged.
    /// A `ModelCall` line written before the cache counts parses with
    /// zeros and writes back byte for byte, so the chain hash (sha256 of
    /// the stored line) of every row without cache tokens is unchanged; a
    /// row with them keeps them.
    #[test]
    fn model_call_cache_counts_are_optional_and_old_lines_hash_the_same() {
        let old = r#"{"id":"6f1c2a4e-0000-4000-8000-000000000001","task_id":"6f1c2a4e-0000-4000-8000-000000000002","at":"2026-10-30T12:00:00Z","kind":{"type":"model_call","provider":"bedrock","model":"us.anthropic.claude-haiku-4-5-20251001-v1:0","input_tokens":3600,"output_tokens":40,"cost_usd":0.002,"latency_ms":9,"context_files":[],"route":"region us-east-1, credentials sso"},"prev":"ab12"}"#;
        let ev: Event = serde_json::from_str(old).expect("old line");
        match &ev.kind {
            EventKind::ModelCall {
                cache_read_tokens,
                cache_write_tokens,
                ..
            } => assert_eq!((*cache_read_tokens, *cache_write_tokens), (0, 0)),
            other => panic!("{other:?}"),
        }
        let again = serde_json::to_string(&ev).unwrap();
        assert_eq!(again, old);
        assert_eq!(
            crate::fsutil::sha256_hex(again.as_bytes()),
            crate::fsutil::sha256_hex(old.as_bytes())
        );
        let mut cached = ev.clone();
        if let EventKind::ModelCall {
            cache_read_tokens,
            cache_write_tokens,
            ..
        } = &mut cached.kind
        {
            *cache_read_tokens = 3000;
            *cache_write_tokens = 500;
        }
        let line = serde_json::to_string(&cached).unwrap();
        assert!(
            line.contains(r#""cache_read_tokens":3000,"cache_write_tokens":500"#),
            "{line}"
        );
        let back: Event = serde_json::from_str(&line).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), line);
    }

    #[test]
    fn model_call_route_is_optional_and_absent_when_unset() {
        let call = |route: Option<&str>| EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: "bedrock".into(),
            model: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
            input_tokens: 1,
            output_tokens: 2,
            cost_usd: 0.0,
            latency_ms: 3,
            context_files: vec![],
            route: route.map(str::to_string),
        };
        let bare = serde_json::to_string(&call(None)).unwrap();
        assert!(!bare.contains("route"), "{bare}");
        let with = serde_json::to_string(&call(Some("region us-east-1, credentials sso"))).unwrap();
        assert!(
            with.contains("\"route\":\"region us-east-1, credentials sso\""),
            "{with}"
        );
        let route_of = |json: &str| match serde_json::from_str::<EventKind>(json).unwrap() {
            EventKind::ModelCall { route, .. } => route,
            other => panic!("{other:?}"),
        };
        assert_eq!(route_of(&bare), None);
        assert_eq!(
            route_of(&with).as_deref(),
            Some("region us-east-1, credentials sso")
        );
    }
}
