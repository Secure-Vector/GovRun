//! govrun-agent: the governed turn loop of GovRun's native harness.
//!
//! One turn is think, act, check, decide, with explicit data-driven rules
//! for pause, retry and stop, so two runs with the same inputs take the same
//! control path. Everything the model sees comes from the context ledger,
//! every tool call passes through the gate, and every turn ends with durable
//! facts handed to shared memory. The algorithm itself is in [`turn`], one
//! file, top to bottom.

pub mod approach;
pub mod args;
pub mod behaviour;
pub mod cache;
pub mod compact;
pub mod decide_tool;
pub mod facts;
pub mod goal_tool;
pub mod harness;
pub mod images;
pub mod incoming;
pub mod mcp_files;
pub mod memory;
pub mod note_tool;
pub mod notes;
pub mod observer;
pub mod offturn;
pub mod outside;
pub mod question;
pub mod remember_tool;
pub mod render;
pub mod result_line;
pub mod review;
pub mod scope;
pub mod session;
pub mod shown;
pub mod spillq;
pub mod strategy;
pub mod turn;
pub mod untrusted;
pub mod user_run;
pub mod wait_tool;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_context::{EntryId, Ledger, SpillStore, Summarizer};
use govrun_govern::Gate;
use govrun_provider::{Catalog, Cost, Effort, ModelInfo, Provider, ProviderError, Usage};
use govrun_tools::Toolbox;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// The harness crate, for the CLI and the pane (`doctor`, `init`, `/gc`).
pub use govrun_sense as sense;
pub use incoming::{Incoming, IncomingSource, NoteQueue, STEER_MAX, SteerQueue};
pub use memory::{Fact, FactKind, InMemory, MemoryStore};
pub use observer::{AskView, NoteKind, NullObserver, StatusLine, ToolCallView, TurnObserver};
pub use session::{SessionLine, SessionLog};
pub use turn::{Afford, OUTPUT_FLOOR, TURN_STOPPED_BY_YOU, afford, afford_with_margin};

/// Output cap asked for when the model entry sets none.
pub const DEFAULT_MAX_OUTPUT: u32 = 16_000;

/// The project instruction files (`[brief] also`) and the brief's cap
/// they share, for the session owner's welcome and `/brief`.
pub mod instructions {
    pub use govrun_sense::guides::BRIEF_TOKENS;
    pub use govrun_sense::instructions::{InstructionFile, MAX_FILE_BYTES, candidates, load};
}

/// Knobs of the loop. Every stop rule reads from here.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub workspace: PathBuf,
    /// Resolved through [`Catalog`] (window per model).
    pub model: String,
    pub window_override: Option<u32>,
    pub max_tool_calls_per_turn: u32,
    /// `[mcp] inline_files`: an MCP result's links to files it just wrote
    /// in the workspace carry the files' text (on by default).
    pub mcp_inline_files: bool,
    /// 0 = unlimited (interactive).
    pub max_turns: u32,
    /// Budget stop, for the whole session, in micro-dollars.
    pub max_cost_micro_usd: Option<u64>,
    /// Independent read/glob/grep calls in one response run concurrently.
    pub parallel_reads: usize,
    /// Same tool with the same input this many times: corrective note, then stop.
    pub stuck_repeat: u8,
    /// This many consecutive failing edits: corrective note, then stop.
    pub stuck_failed_edits: u8,
    /// Hook point only in this release.
    pub reviewer_at_turn_end: bool,
    /// Guides, the repository map and the sensors after edits.
    pub sensors: bool,
    /// How long one sensor command may run.
    pub sensor_timeout: Duration,
    /// The context strategies: demotion of seen results, soft-cap
    /// compaction and the `note` tool. Off only to measure them; the hard
    /// guard stays on either way.
    pub context_strategies: bool,
    /// The context strategist's policy (`[context]` in policy.toml; see
    /// [`strategy::strategy_policy_from_toml`]). Validated where loaded.
    pub strategy: govrun_strategy::StrategyPolicy,
    /// End the turn with `acceptance check green` when a test run after an
    /// edit has no findings. Set by the brief's `check-first: true`.
    pub stop_on_green: bool,
    /// Reasoning effort sent with every turn's model call (`[model] effort`
    /// in policy.toml, `/effort` in the pane). `None` sends nothing: the
    /// provider's own default.
    pub effort: Option<Effort>,
    /// Project instruction files read beside the brief (`[brief] also`):
    /// plain file names; empty turns them off.
    pub instructions: Vec<String>,
    /// Where the session started, for the nearest nested instruction
    /// file; `None` reads only the workspace root's.
    pub instructions_cwd: Option<PathBuf>,
    /// Waiting out a provider's usage limit (`[limits]` in the user
    /// config, `--resume-on-reset`): a child inherits its parent's.
    pub limit_wait: govrun_core::limits::LimitWait,
    /// The ceiling on one model call (`[limits] call_deadline_s`, lowered
    /// by the policy's); `None` sizes it from the request.
    pub call_deadline: Option<std::time::Duration>,
    /// Whether compaction starts by itself at the soft cap (`/compact auto
    /// off|on`, `[context] auto_compact`). Off, the session still compacts
    /// once near the window rather than fail the call.
    pub auto_compact: bool,
    /// A behaviour rule set to `ask` pauses the call (the default). Off
    /// for a driver nobody answers (the bench): the ask is noted instead.
    pub behaviour_asks: bool,
    /// Tool-call repair. Off only for the bench's `plain` arm:
    /// a call whose arguments came as text is then answered with the
    /// schema and never run, and no call written as text is promoted.
    pub repair: bool,
    /// The arm this attempt runs: `plain` outside the bench.
    pub approach: approach::Approach,
    /// The task's check, run after each edit batch by an enforced arm.
    pub approach_check: Option<String>,
}

impl AgentConfig {
    /// The defaults for `model` in `workspace`.
    pub fn new(workspace: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        Self {
            workspace: workspace.into(),
            model: model.into(),
            window_override: None,
            max_tool_calls_per_turn: 40,
            mcp_inline_files: true,
            max_turns: 0,
            max_cost_micro_usd: None,
            parallel_reads: 4,
            stuck_repeat: 3,
            stuck_failed_edits: 3,
            reviewer_at_turn_end: false,
            sensors: true,
            sensor_timeout: Duration::from_secs(govrun_sense::brief::DEFAULT_SENSOR_TIMEOUT),
            context_strategies: true,
            strategy: govrun_strategy::StrategyPolicy::default(),
            stop_on_green: false,
            effort: None,
            instructions: govrun_govern::DEFAULT_INSTRUCTION_FILES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            instructions_cwd: None,
            limit_wait: govrun_core::limits::LimitWait::default(),
            call_deadline: None,
            auto_compact: true,
            behaviour_asks: true,
            repair: true,
            approach: approach::Approach::Plain,
            approach_check: None,
        }
    }
}

/// Why a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopCause {
    EndTurn,
    MaxToolCalls,
    Budget,
    Interrupted,
    Stuck,
    GateRefusedAll,
    ProviderError,
    /// The request could not be made to fit the model's window, or the
    /// provider still said it was too long after one refit.
    ContextWindow,
}

impl StopCause {
    pub fn word(self) -> &'static str {
        match self {
            StopCause::EndTurn => "end_turn",
            StopCause::MaxToolCalls => "max_tool_calls",
            StopCause::Budget => "budget",
            StopCause::Interrupted => "interrupted",
            StopCause::Stuck => "stuck",
            StopCause::GateRefusedAll => "gate_refused_all",
            StopCause::ProviderError => "provider_error",
            StopCause::ContextWindow => "context_window",
        }
    }
}

/// What one turn did.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnReport {
    pub stop: StopCause,
    pub tool_calls: u32,
    pub usage: Usage,
    pub cost: Cost,
    pub compactions: u32,
    /// Output tokens counted from the stream as it arrived.
    pub streamed_output: u32,
    pub facts_recorded: u32,
    pub duration: Duration,
    /// Input tokens of calls cut mid-stream (Ctrl-C while the model
    /// streamed): the request estimates, since the provider reported and
    /// priced nothing for them. Not in `usage` or `cost`; shown with a `~`
    /// and an unknown spend.
    pub cut_input_tokens: u32,
}

/// What a decision question can be about, read from the agent between
/// turns ([`Agent::decide_context`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecideContext {
    /// `user: …` and `agent (untrusted): …` lines, oldest first.
    pub transcript: Vec<String>,
    /// The last tool result's text in the context.
    pub last_result: Option<String>,
    /// The files the last turn changed.
    pub turn_files: Vec<String>,
}

/// Errors that keep a turn (or the agent) from starting.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("model: {0}")]
    Model(#[from] ProviderError),
    #[error("session log: {0}")]
    Session(#[from] io::Error),
    #[error("turn limit reached ({0} turns)")]
    MaxTurns(u32),
}

/// Everything an agent is built from, besides its config.
pub struct AgentDeps {
    pub provider: Arc<dyn Provider>,
    pub toolbox: Toolbox,
    pub gate: Gate,
    pub ledger: Ledger,
    pub spill: Arc<dyn SpillStore + Send + Sync>,
    pub memory: Arc<dyn MemoryStore>,
    pub summarizer: Arc<dyn Summarizer + Send + Sync>,
    pub observer: Arc<dyn TurnObserver>,
}

/// The open `ask_user` question: its ask id and where its reply goes.
type OpenQuestion = (
    String,
    oneshot::Sender<govrun_tools::tools::ask_user::Reply>,
);

/// Answers to paused calls, shared between the loop and the pane. Only a
/// call the loop is waiting on can be answered: an answer for an unknown or
/// finished ask is ignored, so nothing accumulates.
#[derive(Clone, Default)]
pub struct AskHandle {
    waiting: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    /// Why an ask was answered when no person answered it, by ask id.
    reasons: Arc<Mutex<HashMap<String, String>>>,
    /// The one open `ask_user` question (see [`crate::question`]).
    question: Arc<Mutex<Option<OpenQuestion>>>,
    /// Asks answered with `s` in the pane: a write outside the workspace
    /// then opens its folder for the session. Only the pane sets it.
    sessions: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl AskHandle {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<bool>>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks `ask_id` as answered `s` (this session) by a keypress in the
    /// pane, before [`AskHandle::answer`] allows it. Never called for an
    /// answer from the phone.
    pub fn mark_session(&self, ask_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ask_id.to_string());
    }

    /// Whether `ask_id` was answered `s`, taken once.
    pub(crate) fn take_session(&self, ask_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(ask_id)
    }

    /// Unblocks the call paused under `ask_id`; true when one was waiting.
    pub fn answer(&self, ask_id: &str, allow: bool) -> bool {
        match self.lock().remove(ask_id) {
            Some(tx) => tx.send(allow).is_ok(),
            None => false,
        }
    }

    /// [`AskHandle::answer`] with the reason the gate records (an
    /// unattended run's deny, say: [`govrun_core::UNATTENDED_REASON`]).
    pub fn answer_with(&self, ask_id: &str, allow: bool, reason: &str) -> bool {
        self.reasons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ask_id.to_string(), reason.to_string());
        let ok = self.answer(ask_id, allow);
        if !ok {
            self.take_reason(ask_id);
        }
        ok
    }

    /// The reason given with the answer to `ask_id`, taken once.
    pub(crate) fn take_reason(&self, ask_id: &str) -> Option<String> {
        self.reasons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(ask_id)
    }

    /// Opens the wait for the question `id`; `Err` carries the reply to
    /// give at once when one is already open (`busy`).
    pub(crate) fn open_question(
        &self,
        id: &str,
    ) -> Result<
        oneshot::Receiver<govrun_tools::tools::ask_user::Reply>,
        govrun_tools::tools::ask_user::Reply,
    > {
        let mut slot = self.question.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(_, tx)| !tx.is_closed()) {
            return Err(govrun_tools::tools::ask_user::Reply::Busy);
        }
        let (tx, rx) = oneshot::channel();
        *slot = Some((id.to_string(), tx));
        Ok(rx)
    }

    /// Answers the open question `id` with `reply`; true when it was open.
    pub fn reply_question(&self, id: &str, reply: govrun_tools::tools::ask_user::Reply) -> bool {
        let mut slot = self.question.lock().unwrap_or_else(|e| e.into_inner());
        match slot.take() {
            Some((open, tx)) if open == id => tx.send(reply).is_ok(),
            other => {
                *slot = other;
                false
            }
        }
    }

    /// Drops the open question `id` (the turn was cancelled).
    pub(crate) fn forget_question(&self, id: &str) {
        let mut slot = self.question.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(open, _)| open == id) {
            *slot = None;
        }
    }

    /// The id of the open question, if one waits.
    pub fn question_open(&self) -> Option<String> {
        let slot = self.question.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref()
            .filter(|(_, tx)| !tx.is_closed())
            .map(|(id, _)| id.clone())
    }

    /// Asks the loop is waiting on.
    pub fn pending(&self) -> usize {
        self.lock().len()
    }

    /// Registers a wait for `ask_id`. Register before showing the ask, so
    /// an immediate answer finds it.
    pub(crate) fn wait(&self, ask_id: &str) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.lock().insert(ask_id.to_string(), tx);
        rx
    }

    /// Drops the wait for `ask_id` (the turn was cancelled).
    pub(crate) fn forget(&self, ask_id: &str) {
        self.lock().remove(ask_id);
    }
}

/// The native harness agent: one ledger, one gate, one session log.
pub struct Agent {
    pub(crate) cfg: AgentConfig,
    pub(crate) model: ModelInfo,
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) toolbox: Toolbox,
    pub(crate) gate: Arc<Gate>,
    pub(crate) ledger: Ledger,
    pub(crate) spill: Arc<dyn SpillStore + Send + Sync>,
    pub(crate) memory: Arc<dyn MemoryStore>,
    pub(crate) summarizer: Arc<dyn Summarizer + Send + Sync>,
    pub(crate) observer: Arc<dyn TurnObserver>,
    pub(crate) asks: AskHandle,
    pub(crate) session: SessionLog,
    /// The L1 memory digest entry, refreshed each turn.
    pub(crate) digest_entry: Option<EntryId>,
    /// Spill keys whose write did not land; their stubs say so.
    pub(crate) lost_spills: std::collections::HashSet<String>,
    /// Results demoted to stubs this turn, noted once at its end.
    pub(crate) demoted: govrun_context::DemoteReport,
    /// Session spend, for the budget stop.
    pub(crate) session_cost: u64,
    /// Turns run in this session, resumed ones included (for `max_turns`).
    pub(crate) turns_run: u32,
    /// Compactions over the session, for the `ContextUsage` rows.
    pub(crate) compactions_run: u32,
    /// The provider's input count (input + cache read + cache write) of
    /// the last model call; `None` before the first call of a task and
    /// after a compaction, until the next call measures again.
    pub(crate) ctx_measured: Option<u64>,
    /// Input tokens of calls cut mid-stream over the session (see
    /// [`TurnReport::cut_input_tokens`]).
    pub(crate) cut_input_tokens: u64,
    pub(crate) harness: Option<harness::Harness>,
    /// The issue ledger a resume restored, taken by the first turn.
    pub(crate) restored_issues: Option<govrun_sense::IssueLedger>,
    /// The model's working notes (the `note` tool edits them).
    pub(crate) notes: note_tool::Notes,
    /// Prompt-cache numbers over the session.
    pub(crate) cache: cache::CacheStats,
    /// L1 (memory digest, repository map) is rebuilt at the next turn:
    /// set at the task boundary and by `refresh_prefix`.
    pub(crate) prefix_refresh: bool,
    /// The context strategist's view of the session and its counters.
    pub(crate) strategy: strategy::StrategyState,
    /// Messages from other agents, drained each tool round.
    pub(crate) incoming: Option<Arc<dyn incoming::IncomingSource>>,
    /// The files the last turn changed (workspace-relative names), for
    /// the turn-end checkpoint.
    pub(crate) turn_files: Vec<String>,
    /// Run once per new task, before its first model call.
    pub(crate) task_start: Option<TaskStartHook>,
    /// Sourced task-start hooks (lessons), one per source, run after
    /// [`Agent::task_start`] on the same first turn.
    pub(crate) start_blocks: Vec<(String, StartBlockHook)>,
    /// The session log's notes when this agent was resumed, taken on its
    /// first turn: a sourced block whose note (`<source>: ...`) is among
    /// them went in before, so it is put back into L1 with no new event
    /// or note (a resume or a `/mode` rebuild keeps what the audit says).
    pub(crate) replay_notes: Option<Vec<String>>,
    /// Calls of the latest response no strict repair could save, by call
    /// id: the corrective text the model gets instead of a run.
    pub(crate) repair_failed: std::collections::HashMap<String, String>,
    /// Calls of the latest response the arm refused, by call
    /// id: the corrective text the model gets instead of a run.
    pub(crate) approach_refused: std::collections::HashMap<String, String>,
    /// The attempt's progress through its arm.
    pub(crate) approach_state: approach::Tracker,
    /// Eight hex digits of the session, the middle of every tool-call id
    /// the loop gives out (`call_<tag>_<turn>_<n>`).
    pub(crate) call_tag: String,
    /// Ids given out so far (the `<n>`).
    pub(crate) call_seq: u32,
    /// Tool calls repaired over the session (the status row's `n
    /// repaired`).
    pub(crate) repaired_calls: u32,
    /// Calls promoted from text over the session (each gets its own id).
    pub(crate) promoted_calls: u32,
    /// The pinned instruction-file entries: source, entry, text.
    pub(crate) instruction_entries: Vec<(String, EntryId, String)>,
    /// What the session's savers kept off the bill, by source; shared so
    /// a rebuild (`/mode`) and the precedent hook keep adding to it.
    pub(crate) savings: govrun_core::savings::SharedSavings,
    /// The user's spend budget (`[budget]`, `/budget`), besides
    /// [`AgentConfig::max_cost_micro_usd`].
    pub(crate) budget: govrun_core::budget::SpendBudget,
    /// The limit each budget kind (session, month) last warned at, so the
    /// 80 % line comes once per limit.
    pub(crate) budget_warned: [Option<u64>; 2],
    /// Spend outside this agent's own calls that counts toward its
    /// budget: the summarizer's and the subagents'.
    pub(crate) outside_spend: Option<OutsideSpend>,
    /// [`Agent::session_cost`] as other threads read it (a team sizing a
    /// child's share mid-turn).
    pub(crate) spent_live: Arc<std::sync::atomic::AtomicU64>,
    /// [`Agent::budget`] as other threads read it, so `/budget` reaches a
    /// team's view without a rebind.
    pub(crate) budget_shared: Arc<Mutex<govrun_core::budget::SpendBudget>>,
    /// Image settings, the attachments waiting for the next turn, and
    /// the images sent this session.
    pub(crate) images: images::ImageState,
    /// The behaviour rules' counts for this session (see [`behaviour`]).
    pub(crate) behaviour: Mutex<behaviour::State>,
    /// The session's goal board, when the harness has one: whether a goal
    /// or queue run is going, and what the last turn's rules found.
    pub(crate) goal_board: Option<goal_tool::GoalSlot>,
    /// The clock the stuck detector reads (a test sets its own).
    pub(crate) clock: Clock,
    /// The root dot-folders each MCP server's results named (where an
    /// inlined file may come from when no creation time is kept).
    pub(crate) mcp_dirs: HashMap<String, Vec<String>>,
}

/// A clock: the time now.
pub type Clock = Arc<dyn Fn() -> std::time::Instant + Send + Sync>;

/// Reads one spend in micro-dollars.
pub type SpendFn = Arc<dyn Fn() -> u64 + Send + Sync>;

/// What may still be spent, the limit that binds, and which of the
/// user's limits it is (`None`: the agent's own cap).
pub(crate) type RoomFn =
    Arc<dyn Fn() -> Option<(u64, u64, Option<govrun_core::budget::Kind>)> + Send + Sync>;

/// The pre-call stop's note: `budget: the next call could pass $4.00 ·
/// stopped before sending it`, ending with how to raise the user's limit
/// when it is the one that binds (not a subagent's share or a run cap).
pub fn precall_note(limit: u64, kind: Option<govrun_core::budget::Kind>) -> String {
    let base = format!(
        "budget: the next call could pass {} · stopped before sending it",
        govrun_core::money::usd_exact(limit)
    );
    match kind {
        Some(k) => format!("{base} · {}", govrun_core::budget::raise_hint(k)),
        None => base,
    }
}

/// Spend made outside the agent's own model calls that its budget counts.
#[derive(Clone)]
pub struct OutsideSpend {
    /// The summarizer's and anything else outside a team.
    pub other: SpendFn,
    /// Every subagent's own spend. A team sizes a child's share from what
    /// is left before these and subtracts its children itself, so only
    /// the stop rule adds them.
    pub children: SpendFn,
    /// What live subagents still hold of the shares they were given and
    /// have not spent: not this agent's to spend while they run.
    pub reserved: SpendFn,
}

/// The session's spend in micro-dollars, split as `/cost` shows it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSpend {
    /// This agent's own model calls.
    pub main: u64,
    /// The summarizer's calls and decision calls.
    pub summarizer: u64,
    /// Every subagent's own calls, at any depth.
    pub children: u64,
}

impl SessionSpend {
    /// The one session total: main, summarizer and subagents.
    pub fn total(&self) -> u64 {
        self.main
            .saturating_add(self.summarizer)
            .saturating_add(self.children)
    }
}

/// What a new task starts with, for [`Agent::on_task_start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStart {
    /// The user's first message of the task.
    pub task: String,
    pub workspace: PathBuf,
}

/// A task-start hook: may return text (a precedent recall) to place in L1
/// for the whole task; `None` adds nothing.
pub type TaskStartHook = Arc<dyn Fn(&TaskStart) -> Option<String> + Send + Sync>;

/// The boxed form [`Agent::on_task_start`] takes.
pub type TaskStartFn = Box<dyn Fn(&TaskStart) -> Option<String> + Send + Sync>;

/// What a sourced task-start hook adds ([`Agent::on_task_start_block`]):
/// `text` for L1 under the hook's source, and what to record once it is
/// in: a session log note and, for lessons, the `LessonsApplied` counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartBlock {
    pub text: String,
    /// A `Note` line for the session log (and the pane).
    pub note: Option<String>,
    /// `(lessons, sessions)`: recorded as `LessonsApplied` with the
    /// block's tokens.
    pub lessons: Option<(u32, u32)>,
}

/// A sourced task-start hook: `None` adds nothing and records nothing.
pub type StartBlockFn = Box<dyn Fn(&TaskStart) -> Option<StartBlock> + Send + Sync>;
pub(crate) type StartBlockHook = Arc<dyn Fn(&TaskStart) -> Option<StartBlock> + Send + Sync>;

/// Resolves the model window and output cap through the catalog.
/// A local Ollama model the catalog does not list (`qwen2.5-coder:7b`)
/// resolves from the server at `OLLAMA_HOST`, pinned with the user
/// config's `[egress].allow`: a host outside the pin is never asked.
fn resolve_model(cfg: &AgentConfig) -> Result<ModelInfo, AgentError> {
    let allow = govrun_provider::UserEgressAllow::load();
    match govrun_provider::OllamaConfig::from_env().pinned(&allow) {
        Ok(ollama) => resolve_model_at(cfg, &ollama),
        Err(e) => {
            let mut catalog = Catalog::for_user();
            if let Some(w) = cfg.window_override {
                catalog = catalog.with_override(&cfg.model, w);
            }
            catalog.get(&cfg.model).cloned().ok_or(AgentError::Model(e))
        }
    }
}

/// [`resolve_model`] against the Ollama server at `ollama`.
fn resolve_model_at(
    cfg: &AgentConfig,
    ollama: &govrun_provider::OllamaConfig,
) -> Result<ModelInfo, AgentError> {
    let mut catalog = Catalog::for_user();
    if let Some(w) = cfg.window_override {
        catalog = catalog.with_override(&cfg.model, w);
    }
    Ok(catalog.resolve_or_local(&cfg.model, ollama)?)
}

fn session_path(cfg: &AgentConfig, gate: &Gate) -> PathBuf {
    cfg.workspace
        .join(".govrun")
        .join("sessions")
        .join(format!("{}.jsonl", gate.task_id()))
}

impl Agent {
    /// A new agent and a new session log under `.govrun/sessions/`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: AgentConfig,
        provider: Arc<dyn Provider>,
        toolbox: Toolbox,
        gate: Gate,
        ledger: Ledger,
        spill: Arc<dyn SpillStore + Send + Sync>,
        memory: Arc<dyn MemoryStore>,
        summarizer: Arc<dyn Summarizer + Send + Sync>,
        observer: Arc<dyn TurnObserver>,
    ) -> Result<Agent, AgentError> {
        Self::from_deps(
            cfg,
            AgentDeps {
                provider,
                toolbox,
                gate,
                ledger,
                spill,
                memory,
                summarizer,
                observer,
            },
        )
    }

    /// [`Agent::new`] with the dependencies in one struct.
    pub fn from_deps(cfg: AgentConfig, deps: AgentDeps) -> Result<Agent, AgentError> {
        let path = session_path(&cfg, &deps.gate);
        let model = resolve_model(&cfg)?;
        let session = open_session(&path, &model, &cfg.workspace, cfg.effort, false, false)?;
        Ok(Self::build(cfg, deps, model, session, false))
    }

    /// [`Agent::from_deps`] with the session log at `session_path` instead
    /// of `.govrun/sessions/<task id>.jsonl` (a subagent's log sits next to
    /// its parent's).
    pub fn from_deps_at(
        cfg: AgentConfig,
        deps: AgentDeps,
        session_path: &Path,
    ) -> Result<Agent, AgentError> {
        let model = resolve_model(&cfg)?;
        let session = open_session(
            session_path,
            &model,
            &cfg.workspace,
            cfg.effort,
            false,
            false,
        )?;
        Ok(Self::build(cfg, deps, model, session, true))
    }

    fn build(
        mut cfg: AgentConfig,
        deps: AgentDeps,
        model: ModelInfo,
        session: SessionLog,
        subagent: bool,
    ) -> Agent {
        install_redaction();
        // The lock came from a holder that was gone: said in the audit.
        if let Some(pid) = session.take_reclaimed() {
            deps.gate.lock_reclaimed(pid);
        }
        // `[context]` in the workspace policy sets the strategist, unless
        // the caller already set a policy of its own.
        if cfg.strategy == govrun_strategy::StrategyPolicy::default() {
            match strategy::load_strategy_policy(&cfg.workspace) {
                Ok(Some(p)) => cfg.strategy = p,
                Ok(None) => {}
                Err(e) => deps.observer.note(NoteKind::Error, &e),
            }
        }
        let tag = call_tag(session.path());
        // What this session spills goes with its log (a resumed session
        // keeps writing to its first run's folder). A subagent shares its
        // parent's store and folder.
        if let Some(stem) = session.path().file_stem() {
            if subagent {
                deps.spill.adopt_session(&stem.to_string_lossy());
            } else {
                deps.spill.bind_session(&stem.to_string_lossy());
            }
        }
        let mut ledger = deps.ledger;
        // Stubs name the folder the spills above now go to.
        ledger.set_spill_folder(deps.spill.folder());
        ledger.set_window(model.context_window);
        // Text the ledger spills itself (messages, call inputs) is
        // redacted like tool output.
        ledger.set_redactor(Arc::new(|t: &str| govrun_tools::secrets::redact(t).0));
        let notes: note_tool::Notes = Arc::default();
        // Bash (the agent's calls and `!` runs) carries the gate's child
        // floor context, so a `govrun` it starts re-checks against it.
        let floor_env = deps
            .gate
            .child_floor_env()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let toolbox = deps.toolbox.with_env_set(floor_env);
        // The floor reads the folders `/add-dir` grants at each call: a
        // shell write into one is not a write outside the workspace.
        deps.gate
            .share_floor_write_roots(toolbox.fence().write_roots_shared());
        // And the folders it may read: a `cd` into one is not a `cd`
        // outside the workspace.
        deps.gate.share_floor_read_roots(
            toolbox.fence().grants_shared(),
            toolbox.fence().extra_roots().to_vec(),
        );
        // The edit and write tools keep pre-images under
        // `.govrun/checkpoints/<session>/` for `/undo`; a subagent that
        // shares its parent's fence keeps the parent's.
        if toolbox.fence().checkpoints().is_none() {
            let id = session
                .path()
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let file_cap = govrun_core::config::checkpoint_file_mib(&cfg.workspace) * 1024 * 1024;
            toolbox.fence().set_checkpoints(Arc::new(
                govrun_tools::checkpoint::Checkpoints::new(&cfg.workspace, &id)
                    .with_file_cap(file_cap),
            ));
        }
        let toolbox = if cfg.context_strategies {
            toolbox.with_tool(Arc::new(note_tool::NoteTool(notes.clone())))
        } else {
            toolbox
        };
        let input_price = model.input_per_mtok;
        let agent = Agent {
            cfg,
            model,
            provider: deps.provider,
            toolbox,
            gate: Arc::new(deps.gate),
            ledger,
            spill: deps.spill,
            memory: deps.memory,
            summarizer: deps.summarizer,
            observer: deps.observer,
            asks: AskHandle::default(),
            session,
            digest_entry: None,
            lost_spills: Default::default(),
            demoted: Default::default(),
            session_cost: 0,
            turns_run: 0,
            compactions_run: 0,
            ctx_measured: None,
            cut_input_tokens: 0,
            harness: None,
            restored_issues: None,
            notes,
            cache: cache::CacheStats::default(),
            prefix_refresh: true,
            strategy: strategy::StrategyState::default(),
            incoming: None,
            turn_files: Vec::new(),
            task_start: None,
            start_blocks: Vec::new(),
            replay_notes: None,
            repair_failed: Default::default(),
            approach_refused: Default::default(),
            approach_state: Default::default(),
            call_tag: tag,
            call_seq: 0,
            repaired_calls: 0,
            promoted_calls: 0,
            instruction_entries: Vec::new(),
            savings: {
                let mut l = govrun_core::savings::SavingsLedger::default();
                l.set_input_price(input_price);
                Arc::new(Mutex::new(l))
            },
            budget: govrun_core::budget::SpendBudget::default(),
            budget_warned: [None; 2],
            outside_spend: None,
            spent_live: Arc::default(),
            budget_shared: Arc::default(),
            images: images::ImageState::default(),
            behaviour: Mutex::new(behaviour::State::default()),
            goal_board: None,
            clock: Arc::new(std::time::Instant::now),
            mcp_dirs: HashMap::new(),
        };
        // A subagent's `read` keeps the toolbox default: an image file
        // reads as the text-only line, whatever its model takes.
        if !subagent {
            agent.sync_image_reads();
        }
        agent.share_room();
        agent
    }

    /// Rebuilds an agent from a session file: the ledger is replayed (tool
    /// results as stubs when their spill exists, else as the summary line),
    /// the turn counter is restored, and the window follows `cfg.model`, so
    /// a different model may compact before its first call. The effort
    /// the log last recorded comes back, including an explicit `/effort
    /// off`; a log that says nothing (older, or never set) keeps
    /// `cfg.effort`. A session another govrun, or another agent of this
    /// process, has open is refused.
    pub async fn resume(
        cfg: AgentConfig,
        deps: AgentDeps,
        session_path: &Path,
    ) -> Result<Agent, AgentError> {
        Self::resume_in(cfg, deps, session_path, false).await
    }

    /// [`Agent::resume`] for the native rebuild of the live session (a
    /// `/mode` change resumes it while the old agent still holds its log):
    /// shares the hold this process has instead of being refused. The one
    /// exception to one writer per session.
    pub async fn resume_rebuild(
        cfg: AgentConfig,
        deps: AgentDeps,
        session_path: &Path,
    ) -> Result<Agent, AgentError> {
        Self::resume_in(cfg, deps, session_path, true).await
    }

    async fn resume_in(
        mut cfg: AgentConfig,
        deps: AgentDeps,
        session_path: &Path,
        share: bool,
    ) -> Result<Agent, AgentError> {
        // File reads and spill lookups run off the runtime thread.
        let mut deps = deps;
        let path = session_path.to_path_buf();
        let spill = deps.spill.clone();
        let mut ledger = std::mem::replace(&mut deps.ledger, placeholder_ledger());
        // Bound before the replay (as `build` binds it again), so what the
        // replay spills and the stubs it writes name the session folder.
        if let Some(stem) = session_path.file_stem() {
            deps.spill.bind_session(&stem.to_string_lossy());
            ledger.set_spill_folder(deps.spill.folder());
        }
        let (ledger, (replayed, issues, (effort, notes), last)) =
            tokio::task::spawn_blocking(move || {
                let lines = SessionLog::read(&path)?;
                let last = session::last_start(&lines).map(|(m, _)| m);
                let r = session::replay(&lines, &mut ledger, spill.as_ref());
                let issues = session::issues(&lines);
                let effort = session::effort(&lines);
                let notes: Vec<String> = lines
                    .iter()
                    .filter_map(|l| match l {
                        SessionLine::Note { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .collect();
                Ok::<_, io::Error>((ledger, (r, issues, (effort, notes), last)))
            })
            .await
            .map_err(io::Error::other)??;
        deps.ledger = ledger;
        if let Some(logged) = effort {
            cfg.effort = logged;
        }
        // Carry an explicit off onto the new model line, so the next resume
        // still sees it.
        let off = effort == Some(None);
        let model = resolve_model(&cfg)?;
        let (path, m, ws, e) = (
            session_path.to_path_buf(),
            model.clone(),
            cfg.workspace.clone(),
            cfg.effort,
        );
        let session =
            tokio::task::spawn_blocking(move || open_session(&path, &m, &ws, e, off, share))
                .await
                .map_err(io::Error::other)??;
        // Resumed on another model than the log last ran: said in the log.
        if let Some(old) = last.filter(|old| *old != model.id) {
            session.append(&SessionLine::Note {
                turn: replayed.turns,
                text: format!("resumed on {} (was {old})", model.id),
            })?;
        }
        let mut agent = Self::build(cfg, deps, model, session, false);
        agent.charge(replayed.cost);
        agent.turns_run = replayed.turns;
        agent.restored_issues = Some(issues);
        agent.replay_notes = Some(notes);
        agent.load_notes().await;
        Ok(agent)
    }

    /// Unblocks a paused call. From another task, use [`Agent::ask_handle`].
    pub fn answer_ask(&self, ask_id: &str, allow: bool) {
        self.asks.answer(ask_id, allow);
    }

    /// A handle the pane keeps to answer asks while a turn runs.
    pub fn ask_handle(&self) -> AskHandle {
        self.asks.clone()
    }

    /// The transcript on disk.
    pub fn session(&self) -> &SessionLog {
        &self.session
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// The oldest turn `/rewind` can reach ([`Ledger::rewind_reach`]).
    pub fn rewind_reach(&self) -> u32 {
        self.ledger.rewind_reach()
    }

    /// `/rewind`: the model forgets turn `turn` and every later one. The
    /// ledger goes back to before it and a `Rewind` line is appended to
    /// the session log, so a resume forgets them too. The turns run and
    /// the spend stay counted. Refused with the oldest reachable turn when
    /// a fold already took `turn` ([`Ledger::rewind_to`]).
    pub async fn rewind_to(&mut self, turn: u32) -> Result<usize, u32> {
        let dropped = self.ledger.rewind_to(turn)?;
        self.log(SessionLine::Rewind {
            to_turn: turn,
            ts: chrono::Utc::now().to_rfc3339(),
        })
        .await;
        Ok(dropped)
    }

    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    /// The agent's tools (its fence holds the session's read grants).
    pub fn toolbox(&self) -> &Toolbox {
        &self.toolbox
    }

    pub fn model(&self) -> &ModelInfo {
        &self.model
    }

    /// The reasoning effort the next model call carries; `None` is the
    /// provider's own default.
    pub fn effort(&self) -> Option<Effort> {
        self.cfg.effort
    }

    /// Sets the reasoning effort (`/effort`). A call already sent keeps
    /// its level; the next call carries this one. The cached prefix does
    /// not change. A change is recorded on a model line in the session log
    /// so a resume restores it.
    pub fn set_effort(&mut self, level: Option<Effort>) {
        if self.cfg.effort == level {
            return;
        }
        self.cfg.effort = level;
        // Clearing a level is recorded as an explicit off, so a resume does
        // not bring back the configured level.
        let line = start_line(&self.model, &self.cfg.workspace, level, level.is_none());
        if let Err(e) = self.session.append(&line) {
            self.observer
                .note(NoteKind::Error, &format!("session log: {e}"));
        }
    }

    /// The footer word for the effort: `effort –` when unset, `effort
    /// <level>` when the served model maps the level, `effort n/a` when it
    /// cannot (nothing is sent).
    pub fn effort_status(&self) -> String {
        match self.cfg.effort {
            None => "effort –".to_string(),
            Some(level) if self.provider.model().effort_param(level).is_some() => {
                format!("effort {level}")
            }
            Some(_) => "effort n/a".to_string(),
        }
    }

    /// The context line with the local clock, filled with
    /// [`Agent::context_used_tokens`].
    pub fn context_line(&self) -> String {
        let used = u32::try_from(self.context_used_tokens().0).unwrap_or(u32::MAX);
        self.ledger.context_line_used(&now_hhmm(), used)
    }

    /// Tokens in the context window, one number for the meter, the status
    /// line and the `ContextUsage` audit row. `(n, false)`: measured, the
    /// provider's input count of the last call (input + cache read + cache
    /// write). `(n, true)`: estimated by the ledger, before the first call
    /// of a task or after a compaction until the next call. Between
    /// compactions the value never goes down.
    pub fn context_used_tokens(&self) -> (u64, bool) {
        match self.ctx_measured {
            Some(n) => (n, false),
            None => (u64::from(self.ledger.request_tokens()), true),
        }
    }

    /// The context reading while a call of about `estimate` input tokens
    /// is in flight: that estimate, never below the last measurement (the
    /// reading does not go down without a compaction). Always shown with a
    /// `~`; the call's usage replaces it.
    pub(crate) fn context_in_flight(&self, estimate: u64) -> u64 {
        self.ctx_measured.map_or(estimate, |m| m.max(estimate))
    }

    /// A call's reported input count: measured from here on, never below
    /// the previous measurement unless a compaction came between.
    pub(crate) fn context_measured(&mut self, reported: u64) {
        if reported == 0 {
            return;
        }
        self.ctx_measured = Some(self.ctx_measured.map_or(reported, |m| m.max(reported)));
    }

    /// The context shrank (a compaction, a demotion, a smaller window):
    /// the meter reads the estimate until the next call measures it.
    pub(crate) fn context_shrank(&mut self) {
        self.ctx_measured = None;
    }

    /// A call was cut mid-stream after sending about `estimate` tokens:
    /// when that is more than the last measurement, the meter reads the
    /// ledger's estimate (which that request was composed from) until the
    /// next call measures again, so the reading counts what went out.
    pub(crate) fn context_cut(&mut self, estimate: u64) {
        if self.ctx_measured.is_none_or(|m| m < estimate) {
            self.ctx_measured = None;
        }
    }

    /// Spend over the session, in micro-dollars.
    pub fn session_cost(&self) -> u64 {
        self.session_cost
    }

    /// Input tokens of model calls cut mid-stream over the session (Ctrl-C
    /// while the model streamed): the request estimates, which the
    /// provider never reported or priced. Not in [`Agent::session_cost`];
    /// a status or exit line counts them with a `~` and, when nothing else
    /// was priced, says the spend is unknown.
    pub fn unpriced_input_tokens(&self) -> u64 {
        self.cut_input_tokens
    }

    /// Spend left under the session budget, in micro-dollars; `None` when
    /// the agent has no budget. The user's budget counts the spend outside
    /// this agent's calls too (summaries, subagents), so a child's share
    /// is cut from what is really left.
    pub fn budget_remaining(&self) -> Option<u64> {
        (self.budget_left_fn())()
    }

    /// [`Agent::budget_remaining`] as a reading that stays current: the
    /// agent's spend, its `/budget` and the summarizer's spend as they
    /// are when it is called. Subagents' spend is left to the team, which
    /// subtracts its children itself.
    pub fn budget_left_fn(&self) -> scope::BudgetLeft {
        let max = self.cfg.max_cost_micro_usd;
        let live = self.spent_live.clone();
        let shared = self.budget_shared.clone();
        let other = self.outside_spend.as_ref().map(|o| o.other.clone());
        Arc::new(move || {
            let session = live.load(std::sync::atomic::Ordering::Relaxed);
            let own = max.map(|m| m.saturating_sub(session));
            let b = shared.lock().map(|b| *b).unwrap_or_default();
            let spent = session
                .saturating_add(b.carried)
                .saturating_add(other.as_ref().map_or(0, |f| f()));
            match (own, b.remaining(spent)) {
                (Some(a), Some(u)) => Some(a.min(u)),
                (a, u) => a.or(u),
            }
        })
    }

    /// What may still be spent before this agent's next priced call, with
    /// the limit that binds, as a reading that stays current: the agent's
    /// own cap, or the user's budget less every spend it counts and the
    /// shares live subagents still hold, whichever leaves less. `None`
    /// with no limit. The pre-call check reads it, and so does the
    /// summarizer (see [`Agent::share_room`]).
    pub(crate) fn room_fn(&self) -> RoomFn {
        let max = self.cfg.max_cost_micro_usd;
        let live = self.spent_live.clone();
        let shared = self.budget_shared.clone();
        let outside = self.outside_spend.clone();
        Arc::new(move || {
            let session = live.load(std::sync::atomic::Ordering::Relaxed);
            let (other, children, reserved) = outside
                .as_ref()
                .map_or((0, 0, 0), |o| ((o.other)(), (o.children)(), (o.reserved)()));
            // The own cap covers this agent's children too (their shares
            // came out of it, spent or still held) and the spend made for
            // it outside its calls (the summarizer's).
            let own = max.map(|m| {
                let left = m
                    .saturating_sub(session)
                    .saturating_sub(other)
                    .saturating_sub(children)
                    .saturating_sub(reserved);
                (left, m, None)
            });
            let b = shared.lock().map(|b| *b).unwrap_or_default();
            let spent = session
                .saturating_add(b.carried)
                .saturating_add(other)
                .saturating_add(children);
            let user = b
                .binding_kind(spent)
                .map(|(left, limit, kind)| (left.saturating_sub(reserved), limit, Some(kind)));
            match (own, user) {
                (Some(o), Some(u)) if u.0 < o.0 => Some(u),
                (Some(o), _) => Some(o),
                (None, u) => u,
            }
        })
    }

    /// Hands the summarizer the current [`Agent::room_fn`] reading, so
    /// its own priced call is checked against what is left.
    pub(crate) fn share_room(&self) {
        let room = self.room_fn();
        self.summarizer
            .set_budget_left(Arc::new(move || room().map(|(left, _, _)| left)));
    }

    /// Adds `micro` to the session spend.
    pub(crate) fn charge(&mut self, micro: u64) {
        self.session_cost = self.session_cost.saturating_add(micro);
        self.spent_live
            .store(self.session_cost, std::sync::atomic::Ordering::Relaxed);
    }

    /// The spend the user's budget counts: this agent's calls, the spend
    /// before a mid-session `/resume`, and the spend outside them
    /// ([`Agent::set_outside_spend`]), subagents included.
    pub fn budget_spent(&self) -> u64 {
        let outside = self
            .outside_spend
            .as_ref()
            .map_or(0, |o| (o.other)().saturating_add((o.children)()));
        self.session_cost
            .saturating_add(self.budget.carried)
            .saturating_add(outside)
    }

    /// The user's spend budget in force.
    pub fn spend_budget(&self) -> govrun_core::budget::SpendBudget {
        self.budget
    }

    /// Sets the user's spend budget. A turn starts no model call once a
    /// limit is reached, and a running turn stops after the call that
    /// reaches it.
    pub fn set_spend_budget(&mut self, budget: govrun_core::budget::SpendBudget) {
        self.budget = budget;
        if let Ok(mut b) = self.budget_shared.lock() {
            *b = budget;
        }
    }

    /// Counts spend outside this agent's own calls toward its budget (the
    /// summarizer's, the subagents').
    pub fn set_outside_spend(&mut self, spend: OutsideSpend) {
        self.outside_spend = Some(spend);
        self.share_room();
    }

    /// The outside spend set with [`Agent::set_outside_spend`] (a rebuild
    /// keeps it).
    pub fn outside_spend(&self) -> Option<OutsideSpend> {
        self.outside_spend.clone()
    }

    /// The session's spend as every figure shows it: this agent's own
    /// calls, the summarizer's (and decision calls'), and every subagent's
    /// at any depth, running ones included as their calls are priced.
    pub fn session_spend(&self) -> SessionSpend {
        let (summarizer, children) = self
            .outside_spend
            .as_ref()
            .map_or((0, 0), |o| ((o.other)(), (o.children)()));
        SessionSpend {
            main: self.session_cost,
            summarizer,
            children,
        }
    }

    /// [`Agent::session_cost`] as other threads read it while this agent
    /// runs (a team adds a running child's spend to the session total).
    pub fn spend_handle(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.spent_live.clone()
    }

    /// What the session's savers kept off the bill so far.
    pub fn savings(&self) -> govrun_core::savings::SavingsLedger {
        self.savings.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// The shared savings ledger, for a hook that counts a saving (the
    /// precedent recall) and for a rebuilt agent to keep.
    pub fn savings_handle(&self) -> govrun_core::savings::SharedSavings {
        self.savings.clone()
    }

    /// Continues `handle` (a rebuild keeps the session's savings), priced
    /// at this agent's model from here on.
    pub fn set_savings_handle(&mut self, handle: govrun_core::savings::SharedSavings) {
        if let Ok(mut l) = handle.lock() {
            l.set_input_price(self.model.input_per_mtok);
        }
        self.savings = handle;
    }

    /// Counts one saving; `micro_usd` when the source knows its dollars,
    /// else the model's input price.
    pub(crate) fn count_saving(
        &self,
        source: govrun_core::savings::SavingSource,
        tokens: u64,
        micro_usd: Option<u64>,
    ) {
        if let Ok(mut l) = self.savings.lock() {
            l.add(source, tokens, micro_usd);
        }
    }

    /// Writes a `Saved` row per source that saved since the last flush.
    pub(crate) async fn flush_savings(&self) {
        let rows = match self.savings.lock() {
            Ok(mut l) => l.take_unflushed(),
            Err(_) => return,
        };
        if rows.is_empty() {
            return;
        }
        let gate = self.gate.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for r in rows {
                gate.saved(r.source.key(), r.tokens, r.micro_usd, r.count);
            }
        })
        .await;
    }

    /// Turns run in this session (resumed turns included).
    pub fn turns_run(&self) -> u32 {
        self.turns_run
    }

    /// Compactions over the session.
    pub fn compactions(&self) -> u32 {
        self.compactions_run
    }

    /// Prompt-cache numbers over the session (`cache 82%` on the status
    /// line, the reads, writes and savings in the drawer and `/cost`).
    pub fn cache_stats(&self) -> cache::CacheStats {
        self.cache
    }

    /// The session's working notes (`/notes`).
    pub fn notes(&self) -> govrun_context::NoteBook {
        self.notes.lock().map(|b| b.clone()).unwrap_or_default()
    }

    /// Rebuild L1 (memory digest, repository map) at the next turn: after
    /// `/learn apply`, `/compact` or a precedent recall. Anything else
    /// keeps the prefix byte-stable so the provider's cache holds.
    pub fn refresh_prefix(&mut self) {
        self.prefix_refresh = true;
    }

    /// Installs the task-start hook: it runs once per new task (the first
    /// turn of a session that was not resumed), off the async thread,
    /// before the first model call. Text it returns goes into L1 with
    /// source `precedent`, part of the cached prefix for the whole task.
    pub fn on_task_start(&mut self, hook: TaskStartFn) {
        self.task_start = Some(Arc::from(hook));
    }

    /// Installs a sourced task-start hook (lessons): like
    /// [`Agent::on_task_start`], once per new task, off the async thread;
    /// its text goes into L1 with `source`, its note into the session log
    /// and its counts into the audit. A second hook with the same source
    /// replaces the first.
    pub fn on_task_start_block(&mut self, source: &str, hook: StartBlockFn) {
        let hook: StartBlockHook = Arc::from(hook);
        match self.start_blocks.iter_mut().find(|(s, _)| s == source) {
            Some(slot) => slot.1 = hook,
            None => self.start_blocks.push((source.to_string(), hook)),
        }
    }

    /// Removes the note with `key`, through the same checks as the `note`
    /// tool's `clear` (the key is redacted, then held to the key rule).
    pub async fn clear_note(&mut self, key: &str) -> Result<(), note_tool::NoteError> {
        note_tool::clear_in(&self.notes, key)?;
        self.sync_notes().await;
        Ok(())
    }

    /// Turns the hard guard dropped this session.
    pub fn drops(&self) -> u32 {
        self.ledger.drops()
    }

    /// The learned ratio between the provider's input count and ours.
    pub fn estimate_ratio(&self) -> f64 {
        self.ledger.calibration_factor()
    }

    /// Switches to `model` served by `provider`, with the window from the
    /// catalog. When the new window is smaller the ledger is compacted
    /// first, then fitted to it. True when a compaction folded anything.
    pub async fn switch_model(
        &mut self,
        provider: Arc<dyn Provider>,
        model: &str,
    ) -> Result<bool, AgentError> {
        self.switch_model_with(provider, model, None, None).await
    }

    /// [`Agent::switch_model`] keeping a configured window override and,
    /// when given, replacing the summarizer (built for the new provider).
    pub async fn switch_model_with(
        &mut self,
        provider: Arc<dyn Provider>,
        model: &str,
        window_override: Option<u32>,
        summarizer: Option<Arc<dyn Summarizer + Send + Sync>>,
    ) -> Result<bool, AgentError> {
        let mut cfg = self.cfg.clone();
        cfg.model = model.to_string();
        cfg.window_override = window_override;
        let info = resolve_model(&cfg)?;
        let mut compacted = false;
        if info.context_window < self.ledger.budget().window {
            // Compact against the new, smaller window.
            self.ledger.set_window(info.context_window);
            compacted = self.compact_now().await;
        }
        self.ledger.set_window(info.context_window);
        self.cfg = cfg;
        self.model = info;
        if let Ok(mut l) = self.savings.lock() {
            l.set_input_price(self.model.input_per_mtok);
        }
        self.provider = provider;
        // `read` returns images only to a model that takes them.
        self.sync_image_reads();
        // Another model counts tokens its own way.
        self.context_shrank();
        if let Some(s) = summarizer {
            self.summarizer = s;
            self.share_room();
        }
        // A model line, so a resume starts on this model and its provider
        // (an explicit `/effort off` carried over).
        let off = self.cfg.effort.is_none()
            && SessionLog::read(self.session.path())
                .ok()
                .and_then(|l| session::effort(&l))
                == Some(None);
        let line = start_line(&self.model, &self.cfg.workspace, self.cfg.effort, off);
        if let Err(e) = self.session.append(&line) {
            self.observer
                .note(NoteKind::Error, &format!("session log: {e}"));
        }
        Ok(compacted)
    }
}

impl Agent {
    /// Takes `info`'s prices (and their source) for the model in use when
    /// `info` is that model: a price corrected with `/model cost update`
    /// counts from the next call. True when the prices changed.
    pub fn reprice(&mut self, info: &ModelInfo) -> bool {
        if info.id != self.model.id {
            return false;
        }
        let m = &mut self.model;
        let before = (
            m.input_per_mtok,
            m.output_per_mtok,
            m.cache_read_per_mtok,
            m.cache_write_per_mtok,
        );
        m.input_per_mtok = info.input_per_mtok;
        m.output_per_mtok = info.output_per_mtok;
        m.cache_read_per_mtok = info.cache_read_per_mtok;
        m.cache_write_per_mtok = info.cache_write_per_mtok;
        m.source_url = info.source_url.clone();
        m.source_date = info.source_date.clone();
        m.note = info.note.clone();
        if let Ok(mut l) = self.savings.lock() {
            l.set_input_price(self.model.input_per_mtok);
        }
        before
            != (
                info.input_per_mtok,
                info.output_per_mtok,
                info.cache_read_per_mtok,
                info.cache_write_per_mtok,
            )
    }
}

/// Makes every ledger created from now on redact what it spills itself
/// with the tool secret patterns. Idempotent; the agent calls it when it
/// is built, and a harness can call it at startup.
pub fn install_redaction() {
    govrun_context::set_default_redactor(Arc::new(|t: &str| govrun_tools::secrets::redact(t).0));
}

/// Eight hex digits of the session log's name (FNV-1a), stable across
/// resumes of the same session.
fn call_tag(path: &Path) -> String {
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// Opens the session log and writes its `start` line.
fn open_session(
    path: &Path,
    model: &ModelInfo,
    workspace: &Path,
    effort: Option<Effort>,
    effort_off: bool,
    share: bool,
) -> io::Result<SessionLog> {
    let session = if share {
        SessionLog::open_shared(path)?
    } else {
        SessionLog::open_exclusive(path)?
    };
    session.append(&start_line(model, workspace, effort, effort_off))?;
    Ok(session)
}

/// The model line: the model, its window and the effort level from here on
/// (`effort_off` marks an explicit `/effort off`).
fn start_line(
    model: &ModelInfo,
    workspace: &Path,
    effort: Option<Effort>,
    effort_off: bool,
) -> SessionLine {
    SessionLine::Start {
        model: model.id.clone(),
        window: model.context_window,
        cwd: workspace.display().to_string(),
        ts: chrono::Utc::now().to_rfc3339(),
        effort,
        effort_off: effort_off && effort.is_none(),
        provider: Some(session::provider_name(model)),
    }
}

/// An empty ledger that holds the place of the real one while it is on a
/// blocking thread.
pub(crate) fn placeholder_ledger() -> Ledger {
    Ledger::new(govrun_context::Budget::default(), govrun_context::Heuristic)
}

pub(crate) fn now_hhmm() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// A spend in micro-dollars as the audit's `task_finished.cost_usd`:
/// formatted from the integer and clamped at zero, so a run with no priced
/// call (an interrupted one, say) writes `0.0`, never `-0.0`.
pub fn usd_from_micros(micros: u64) -> f64 {
    let usd = micros as f64 / 1_000_000.0;
    if usd > 0.0 { usd } else { 0.0 }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unlisted_local_model_starts_with_the_servers_window() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/show"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "parameters": "num_predict 4096",
                "model_info": {"general.architecture": "qwen2", "qwen2.context_length": 32768},
                "capabilities": ["completion", "tools"],
            })))
            .mount(&server)
            .await;
        let ollama = govrun_provider::OllamaConfig {
            base_url: server.uri(),
            num_ctx: None,
        };
        let cfg = AgentConfig::new(std::env::temp_dir(), "qwen2.5-coder:7b");
        let m = resolve_model_at(&cfg, &ollama).unwrap();
        assert_eq!(
            (m.id.as_str(), m.context_window),
            ("qwen2.5-coder:7b", 32_768)
        );
        // A model the catalog lists never asks the server.
        let listed = AgentConfig::new(std::env::temp_dir(), "claude-sonnet-5");
        assert!(resolve_model_at(&listed, &ollama).is_ok());
    }
}
