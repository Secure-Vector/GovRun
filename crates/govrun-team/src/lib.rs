//! govrun-team: more than one agent in a session.
//!
//! A [`Team`] is the registry of the subagents one session started: who
//! they are, who started them, what they may use and spend, and how they
//! ended. A child runs either inline (an agent on a task in this process,
//! sharing the parent's gate policy, audit, spill store, memory and
//! summariser) or as a separate session (its own process, through a
//! [`SessionRunner`]). The model reaches all of it through three tools,
//! `agent`, `agent_wait` and `agent_stop`, which [`Team::install`] adds to a
//! toolbox.

pub mod board;
pub mod events;
pub mod floor;
pub mod handback;
pub mod handoff;
pub mod lease;
pub mod mail;
pub mod observer;
pub mod plan;
pub mod policy;
pub mod queue;
pub mod runner;
pub mod tools;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use govrun_agent::scope::TurnScope;
use govrun_agent::{
    Agent, AgentConfig, AgentDeps, AskHandle, NullObserver, StopCause, TurnObserver,
};
use govrun_core::FinishReason;
use govrun_govern::Gate;
use govrun_tools::Toolbox;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use board::{Board, BoardEntry, BoardReadTool, BoardWriteTool};
pub use events::{TeamEvent, TeamEventKind};
/// The delegation guidance an agent holding the `agent` tool gets.
pub use govrun_agent::render::DELEGATION;
pub use handback::{Counts, Handback, Ran};
pub use handoff::{HandoffContext, HandoffTool};
pub use lease::{LeaseScope, LeaseTool, Leases};
pub use mail::{Mail, SendTool, Target};
pub use observer::{ChildObserver, IdleWatch};
pub use plan::{Join, Node, Plan, PlanRun, PlanSource, PlanTool, Role};
pub use policy::TeamPolicy;
pub use queue::Queue;
pub use runner::{ProcessRunner, SessionRunner};
pub use tools::{AgentStopTool, AgentTool, AgentWaitTool, SpawnInput};

/// The names of the tools [`Team::install`] adds.
pub const TEAM_TOOLS: [&str; 3] = ["agent", "agent_wait", "agent_stop"];

/// Tools that start agents: never given to a child at the deepest level.
pub const SPAWN_TOOLS: [&str; 4] = ["agent", "agent_wait", "agent_stop", "plan"];

/// Tools every child gets when its parent has them: mail, the board and
/// handoff.
pub const TALK_TOOLS: [&str; 4] = ["agent_send", "board_read", "board_write", "agent_handoff"];

/// Member rows kept; older finished rows are pruned past this.
pub const MAX_MEMBERS: usize = 128;

/// Where a child runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// An agent on a task in this process ("in one session").
    #[default]
    Inline,
    /// A separate process with its own session log.
    Session,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Mode::Inline => "inline",
            Mode::Session => "session",
        }
    }
}

/// A member's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    /// A call of the child's is paused on an ask.
    Waiting,
    Done,
    Failed,
    Stopped,
    OverBudget,
}

impl Status {
    pub fn word(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Done => "done",
            Status::Failed => "failed",
            Status::Stopped => "stopped",
            Status::OverBudget => "over budget",
        }
    }

    /// Still going (counts toward `max_concurrent`).
    pub fn is_live(self) -> bool {
        matches!(self, Status::Queued | Status::Running | Status::Waiting)
    }
}

/// What a child produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Result_ {
    /// The child's final text (the parent's ledger caps and spills it like
    /// any tool result).
    pub text: String,
    /// One line.
    pub summary: String,
    /// The session log a separate-session child reported, if any.
    pub session_log: Option<PathBuf>,
    /// What a separate-session child reported spending, in micro-dollars
    /// (`GOVRUN_CHILD_COST_MICRO_USD`); without it the child is charged its
    /// whole grant.
    pub cost_micro_usd: Option<u64>,
    /// What the child's calls did (changed, ran, blocked, not done); `None`
    /// for a separate-session child (it returns no hand-back lines) and a
    /// child that never started. Files changed through a shell command
    /// (`sed -i` and the like) are not on its `changed` list.
    pub handback: Option<Handback>,
}

/// One subagent.
#[derive(Debug, Clone)]
pub struct Member {
    pub id: Uuid,
    /// `explore-1`.
    pub name: String,
    /// The agent that started it; `None` never happens for a spawned child
    /// and is kept for rows read back from elsewhere.
    pub parent: Option<Uuid>,
    /// 1 for a child of the top agent.
    pub depth: u8,
    pub task: String,
    pub model: String,
    pub mode: Mode,
    pub status: Status,
    pub started: SystemTime,
    pub finished: Option<SystemTime>,
    /// Tool calls finished.
    pub steps: u32,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_micro_usd: u64,
    /// Tokens in the member's context window after its last model call
    /// (`Agent::context_used_tokens`); 0 for a separate-session child,
    /// whose runner does not report it.
    pub context_tokens: u64,
    /// The member's model context window from the catalog; 0 when unknown.
    pub context_window: u32,
    pub session_log: PathBuf,
    pub result: Option<Result_>,
}

impl Member {
    /// `agent explore-1 · done · 12 steps · 38k in · 2k out · $0.04`.
    pub fn line(&self) -> String {
        let steps = if self.steps == 1 { "step" } else { "steps" };
        format!(
            "agent {} · {} · {} {steps} · {} in · {} out · ${:.2}",
            self.name,
            self.status.word(),
            self.steps,
            govrun_core::tokens_k(self.tokens_in),
            govrun_core::tokens_k(self.tokens_out),
            self.cost_micro_usd as f64 / 1_000_000.0,
        )
    }
}

/// Why a spawn (or another team call) was refused.
#[derive(Debug, thiserror::Error)]
pub enum TeamError {
    #[error("subagents are off for this workspace ([team] enabled = false)")]
    Disabled,
    #[error(
        "too deep: a child here would sit at level {depth}, the limit is {max} ([team] max_depth raises it)"
    )]
    TooDeep { depth: u8, max: u8 },
    #[error("{max} subagents are already running; collect one with agent_wait (or stop one) first")]
    TooMany { max: usize },
    #[error("tools not available to this agent: {}", .0.join(", "))]
    ToolsNotAllowed(Vec<String>),
    #[error("separate-session subagents are off for this workspace")]
    SessionDisabled,
    #[error("no budget left for a subagent")]
    NoBudget,
    #[error("the calling agent's gate is unknown (no turn in progress)")]
    NoGate,
    #[error("{0} is not reachable from here (parent, children and plan siblings only)")]
    NotReachable(String),
    #[error("cannot deliver to {0}: {1}")]
    CannotDeliver(String, String),
    #[error("plan: {0}")]
    Plan(String),
    #[error("the plan asks for {asked} micro-dollars; its share of the parent's budget is {share}")]
    PlanBudget { asked: u64, share: u64 },
    #[error("at most {max} handoffs in a row")]
    TooManyHandoffs { max: u32 },
    #[error("the team has no agent factory (Team::install was not called)")]
    NoFactory,
    #[error("no subagent named {0}")]
    NotFound(String),
    #[error("bad input: {0}")]
    BadInput(String),
    #[error("agent: {0}")]
    Agent(String),
    /// A separate-session child that ran and failed: what it reported
    /// spending (charged to its parent like a finished child's) and the
    /// answer it gave before it failed, if any.
    #[error("agent: {why}")]
    ChildFailed {
        why: String,
        cost_micro_usd: Option<u64>,
        text: String,
    },
    #[error("stopped")]
    Stopped,
    #[error("session command template: {0}")]
    BadTemplate(String),
    #[error("policy: {0}")]
    Policy(String),
    /// The safety floor refused the child (it asked for more than its
    /// parent holds); it never started.
    #[error("blocked by the safety floor: {0}")]
    Floor(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl From<govrun_agent::AgentError> for TeamError {
    fn from(e: govrun_agent::AgentError) -> Self {
        TeamError::Agent(e.to_string())
    }
}

/// Everything a factory needs to build one child.
#[derive(Clone)]
pub struct ChildSpec {
    pub id: Uuid,
    pub parent: Uuid,
    pub name: String,
    pub task: String,
    pub model: String,
    /// Already a subset of the parent's tools.
    pub tools: Vec<String>,
    /// Spend limit in micro-dollars; `None` when neither the parent nor the
    /// call set one.
    pub budget_micro_usd: Option<u64>,
    /// One user turn; the tool loop inside it is the work.
    pub max_turns: u32,
    pub depth: u8,
    /// `.govrun/sessions/<parent id>.<name>.jsonl`.
    pub session_log: PathBuf,
    /// The child's observer (a [`ChildObserver`] for inline children).
    pub observer: Arc<dyn TurnObserver>,
    /// Swarm worker: its write tools check leases.
    pub lease: Option<LeaseScope>,
    /// Tools only this child gets (such as `agent_lease`).
    pub extra_tools: Vec<Arc<dyn govrun_tools::Tool>>,
    /// The floor context the child is given (never wider than its
    /// parent's); a separate session receives it as `GOVRUN_CHILD_*`
    /// variables. `None` sends none.
    pub floor: Option<floor::ChildFloor>,
}

impl fmt::Debug for ChildSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildSpec")
            .field("id", &self.id)
            .field("parent", &self.parent)
            .field("name", &self.name)
            .field("task", &self.task)
            .field("model", &self.model)
            .field("tools", &self.tools)
            .field("budget_micro_usd", &self.budget_micro_usd)
            .field("max_turns", &self.max_turns)
            .field("depth", &self.depth)
            .field("session_log", &self.session_log)
            .field("lease", &self.lease)
            .field("floor", &self.floor)
            .finish_non_exhaustive()
    }
}

impl ChildSpec {
    /// `base` limited to this child's tools.
    pub fn toolbox(&self, base: &Toolbox) -> Toolbox {
        let names: Vec<&str> = self.tools.iter().map(String::as_str).collect();
        base.with_allowlist(&names)
    }

    /// `base` with this child's model, turn limit and budget.
    pub fn config(&self, base: &AgentConfig) -> AgentConfig {
        let mut cfg = base.clone();
        cfg.model = self.model.clone();
        cfg.max_turns = self.max_turns;
        cfg.max_cost_micro_usd = self.budget_micro_usd;
        cfg
    }

    /// Builds the child from `deps` the factory assembled: its gate must
    /// carry this child's id, its observer and session log are this spec's,
    /// and its toolbox is cut to this spec's tools whatever it held.
    pub fn build(&self, cfg: AgentConfig, mut deps: AgentDeps) -> Result<Agent, TeamError> {
        if deps.gate.task_id() != self.id {
            return Err(TeamError::Agent(
                "the child's gate must carry the child's task id".into(),
            ));
        }
        deps.toolbox = self.toolbox(&deps.toolbox);
        if let Some(scope) = &self.lease {
            deps.toolbox = lease::LeasedTool::wrap(deps.toolbox, scope);
        }
        for tool in &self.extra_tools {
            deps.toolbox = deps.toolbox.with_tool(tool.clone());
        }
        deps.observer = self.observer.clone();
        let cfg = self.config(&cfg);
        Ok(Agent::from_deps_at(cfg, deps, &self.session_log)?)
    }
}

/// Builds inline children.
pub trait AgentFactory: Send + Sync {
    /// Build a child agent that shares the parent's gate policy and audit,
    /// spill, memory and summariser but has its own ledger, session log and
    /// observer. `spec.tools` is already reduced to a subset of the
    /// parent's tools; [`ChildSpec::build`] applies the rest of the spec.
    fn child(&self, spec: &ChildSpec) -> Result<Agent, TeamError>;
}

/// The agent asking for a child, as the team sees it.
#[derive(Clone)]
pub struct ParentView {
    pub id: Uuid,
    /// 0 for the top agent.
    pub depth: u8,
    pub tools: Vec<String>,
    pub model: String,
    /// `None`: no budget.
    pub budget_remaining: Option<u64>,
    pub cancel: CancellationToken,
    pub observer: Arc<dyn TurnObserver>,
    /// The parent's gate: `SubagentSpawned` is recorded through it. A
    /// spawn without one is refused.
    pub gate: Option<Arc<Gate>>,
}

struct Slot {
    member: Member,
    cancel: CancellationToken,
    asks: Option<AskHandle>,
    tools: Vec<String>,
    budget: Option<u64>,
    stop_asked: bool,
    collected: bool,
    /// Its spend was added to the parent's.
    charged: bool,
    /// The running agent's spend as it is priced (inline members): the
    /// session total reads it before the member ends.
    live: Option<Arc<std::sync::atomic::AtomicU64>>,
}

impl Slot {
    /// What this member spent so far: its live reading while an inline
    /// agent runs, else the figure its row settled at.
    fn spent(&self) -> u64 {
        let live = self
            .live
            .as_ref()
            .map_or(0, |l| l.load(std::sync::atomic::Ordering::Relaxed));
        live.max(self.member.cost_micro_usd)
    }
}

impl TeamState {
    /// Member `root`'s spend with its descendants' (their shares came out
    /// of its own).
    fn subtree_spent(&self, root: Uuid) -> u64 {
        let mut ids = vec![root];
        let mut total = 0u64;
        while let Some(id) = ids.pop() {
            // Rows pruned off the list under `id` still count.
            total = total.saturating_add(self.pruned_under.get(&id).copied().unwrap_or(0));
            for x in &self.slots {
                if x.member.id == id {
                    total = total.saturating_add(x.spent());
                }
                if x.member.parent == Some(id) {
                    ids.push(x.member.id);
                }
            }
        }
        total
    }

    /// What `parent`'s children spent, at any depth (pruned rows too).
    fn descendants_spent(&self, parent: Uuid) -> u64 {
        self.slots
            .iter()
            .filter(|x| x.member.parent == Some(parent))
            .map(|x| self.subtree_spent(x.member.id))
            .fold(
                self.pruned_under.get(&parent).copied().unwrap_or(0),
                u64::saturating_add,
            )
    }

    /// What `parent`'s live children still hold of their shares.
    fn reserved_under(&self, parent: Uuid) -> u64 {
        self.slots
            .iter()
            .filter(|x| x.member.parent == Some(parent) && x.member.status.is_live())
            .filter_map(|x| {
                x.budget
                    .map(|b| b.saturating_sub(self.subtree_spent(x.member.id)))
            })
            .fold(0, u64::saturating_add)
    }
}

#[derive(Default)]
pub(crate) struct TeamState {
    slots: Vec<Slot>,
    /// What each parent's finished children spent, in micro-dollars (kept
    /// when their rows are pruned).
    spent: HashMap<Uuid, u64>,
    /// What rows pruned off the list spent, with their own pruned rows,
    /// by the parent they were under: a member's figure keeps them.
    pruned_under: HashMap<Uuid, u64>,
    /// What the rows pruned off the list spent, and how many there were,
    /// so the session total never drops when a row goes.
    pruned_cost: u64,
    pruned_count: u32,
    counters: HashMap<String, u32>,
    root_tools: Vec<String>,
    factory: Option<Arc<dyn AgentFactory>>,
    runner: Option<Arc<dyn SessionRunner>>,
    /// The plan run each plan member belongs to.
    plan_of: HashMap<Uuid, Uuid>,
    /// Mail and log records waiting per agent (the top agent included).
    boxes: HashMap<Uuid, mail::Mailbox>,
    /// Finished inline children kept for a steering turn.
    parked: HashMap<Uuid, Agent>,
    board: board::Board,
    leases: lease::Leases,
    events: VecDeque<TeamEvent>,
    /// Plan gates waiting for the user.
    plan_asks: HashMap<String, tokio::sync::oneshot::Sender<bool>>,
    /// Handoffs in each member's chain (a successor carries its
    /// predecessor's count plus one).
    chain: HashMap<Uuid, u32>,
    /// Members whose write tools check leases.
    leased: std::collections::HashSet<Uuid>,
    /// Plan runs that have ended (their members take no steering turn).
    ended_runs: std::collections::HashSet<Uuid>,
    /// Agents whose plan is waiting for room with nothing of its own
    /// running (they free nothing while they wait).
    pub(crate) plan_waiters: HashMap<Uuid, u32>,
    /// Steering turns each member has had.
    restarts: HashMap<Uuid, u32>,
    handoff: HashMap<Uuid, handoff::HandoffRequest>,
    /// The parent each member was started under.
    origin: HashMap<Uuid, ParentView>,
    observers: HashMap<Uuid, Arc<ChildObserver>>,
    /// `[limits] idle_minutes`: how long an inline sub-agent may show no
    /// activity before it is stopped; `None` is never.
    idle_limit: Option<std::time::Duration>,
    /// What each inline member's idle watch reads.
    watches: HashMap<Uuid, Arc<IdleWatch>>,
    /// Members the idle limit stopped, with why (`no activity for 15
    /// min`), until their turn settles.
    idle_stopped: HashMap<Uuid, String>,
    root: Option<RootBinding>,
}

/// One member's spend, for the `/cost` breakdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSpend {
    pub id: Uuid,
    pub name: String,
    pub parent: Option<Uuid>,
    pub depth: u8,
    pub started: SystemTime,
    pub cost_micro_usd: u64,
    /// Still going (queued, running or waiting).
    pub running: bool,
}

/// The top agent, as [`Team::bind`] recorded it.
#[derive(Clone)]
struct RootBinding {
    gate: Arc<Gate>,
    observer: Arc<dyn TurnObserver>,
    model: String,
    /// What the top agent has left, read when a run asks (a `/budget`
    /// change or the agent's own spend reaches it without a rebind).
    budget_left: govrun_agent::scope::BudgetLeft,
}

/// Options a plan or a handoff adds to a spawn.
#[derive(Debug, Clone, Default)]
pub(crate) struct SpawnExtra {
    /// The exact name (made unique with `.2`, `.3` when taken).
    pub(crate) name: Option<String>,
    pub(crate) plan_run: Option<Uuid>,
    pub(crate) lease: bool,
    /// A budget cap on top of the usual share.
    pub(crate) budget: Option<u64>,
    /// The member this one takes over from (not counted as running).
    pub(crate) replaces: Option<Uuid>,
    /// Handoffs already in this member's chain, recorded with the slot so
    /// the limit holds from its first call.
    pub(crate) chain: Option<u32>,
}

/// The agent calling a team tool.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    pub(crate) id: Uuid,
    pub(crate) name: String,
}

/// The subagents of one session.
#[derive(Clone)]
pub struct Team {
    inner: Arc<Mutex<TeamState>>,
    policy: TeamPolicy,
    root_task: Uuid,
    workspace: PathBuf,
    changed: Arc<Notify>,
}

impl Team {
    /// The team of the session whose top agent is `root_task`.
    pub fn new(root_task: Uuid, workspace: impl Into<PathBuf>, policy: TeamPolicy) -> Team {
        Team {
            inner: Arc::default(),
            policy,
            root_task,
            workspace: workspace.into(),
            changed: Arc::new(Notify::new()),
        }
    }

    /// Sets how long an inline sub-agent may show no activity (nothing in
    /// flight, nothing heard) before it is stopped through its cancel
    /// token; `None` is never. Applies to sub-agents started after.
    pub fn set_idle_limit(&self, limit: Option<std::time::Duration>) {
        self.lock().idle_limit = limit;
    }

    /// The idle watch of inline member `id` (when an idle limit is set).
    #[doc(hidden)]
    pub fn idle_watch_for_test(&self, id: Uuid) -> Option<Arc<IdleWatch>> {
        self.lock().watches.get(&id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, TeamState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn policy(&self) -> &TeamPolicy {
        &self.policy
    }

    pub fn root_task(&self) -> Uuid {
        self.root_task
    }

    /// Adds `agent`, `agent_wait` and `agent_stop` to the top agent's
    /// toolbox and keeps the factory and runner for spawns. With the team
    /// off, the toolbox comes back unchanged.
    pub fn install(
        &self,
        toolbox: Toolbox,
        factory: Arc<dyn AgentFactory>,
        runner: Option<Arc<dyn SessionRunner>>,
    ) -> Toolbox {
        let toolbox = self.with_tools(toolbox);
        let mut s = self.lock();
        s.root_tools = toolbox.names();
        s.factory = Some(factory);
        s.runner = runner;
        toolbox
    }

    /// `toolbox` with this team's tools (none while the team is off). An
    /// inline child's toolbox takes them too, so a child may start its own
    /// children: each call is checked as that child's (its level, tools
    /// and budget), and a child at `max_depth` is granted none of the
    /// tools that start agents.
    pub fn with_tools(&self, toolbox: Toolbox) -> Toolbox {
        if !self.policy.enabled {
            return toolbox;
        }
        toolbox
            .with_tool(Arc::new(AgentTool::new(self.clone())))
            .with_tool(Arc::new(AgentWaitTool::new(self.clone())))
            .with_tool(Arc::new(AgentStopTool::new(self.clone())))
            .with_tool(Arc::new(PlanTool::new(self.clone())))
            .with_tool(Arc::new(SendTool::new(self.clone())))
            .with_tool(Arc::new(BoardReadTool::new(self.clone())))
            .with_tool(Arc::new(BoardWriteTool::new(self.clone())))
            .with_tool(Arc::new(HandoffTool::new(self.clone())))
    }

    /// Adds `member` as a row that runs nothing (no agent, no cancel to
    /// honour): for screens' tests that draw a team without spawning one.
    /// Test support only (`test-support`): a row added `Running` would
    /// count as running for good.
    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_row(&self, member: Member) {
        self.lock().slots.push(Slot {
            member,
            cancel: CancellationToken::new(),
            asks: None,
            tools: Vec::new(),
            budget: None,
            stop_asked: false,
            collected: true,
            charged: true,
            live: None,
        });
        self.changed.notify_waiters();
    }

    /// A member is `Running` now (not queued or waiting): one lock, no
    /// copies. The agents strip's creatures swim only then.
    pub fn any_running(&self) -> bool {
        self.lock()
            .slots
            .iter()
            .any(|s| s.member.status == Status::Running)
    }

    /// Every member, in spawn order.
    pub fn members(&self) -> Vec<Member> {
        self.lock().slots.iter().map(|s| s.member.clone()).collect()
    }

    /// A member by name or id.
    pub fn get(&self, name_or_id: &str) -> Option<Member> {
        let s = self.lock();
        find(&s.slots, name_or_id).map(|i| s.slots[i].member.clone())
    }

    /// Members still going.
    pub fn running(&self) -> usize {
        self.lock()
            .slots
            .iter()
            .filter(|s| s.member.status.is_live())
            .count()
    }

    /// The next free name for `prefix`: `explore-1`, `explore-2`.
    pub fn next_name(&self, prefix: &str) -> String {
        next_in(&mut self.lock(), prefix)
    }

    /// Stops the named member; true when it was still going.
    pub fn stop(&self, name: &str) -> bool {
        let mut s = self.lock();
        let Some(i) = find(&s.slots, name) else {
            return false;
        };
        let slot = &mut s.slots[i];
        if !slot.member.status.is_live() {
            return false;
        }
        slot.stop_asked = true;
        slot.cancel.cancel();
        true
    }

    /// Stops every member still going; returns how many.
    pub fn stop_all(&self) -> usize {
        let mut s = self.lock();
        let mut n = 0;
        for slot in s.slots.iter_mut().filter(|s| s.member.status.is_live()) {
            slot.stop_asked = true;
            slot.cancel.cancel();
            n += 1;
        }
        n
    }

    /// Answers an ask raised by a child; true when a child was waiting on
    /// it. The pane calls this when its own agent does not know the ask.
    pub fn answer(&self, ask_id: &str, allow: bool) -> bool {
        if let Some(tx) = self.lock().plan_asks.remove(ask_id) {
            return tx.send(allow).is_ok();
        }
        let handles: Vec<AskHandle> = self
            .lock()
            .slots
            .iter()
            .filter_map(|s| s.asks.clone())
            .collect();
        handles.iter().any(|h| h.answer(ask_id, allow))
    }

    /// Waits until the named members (empty: all members still going) have
    /// finished, or `cancel` fires; returns their rows as they stand.
    pub async fn wait(&self, names: &[String], cancel: &CancellationToken) -> Vec<Member> {
        let ids: Vec<Uuid> = {
            let s = self.lock();
            if names.is_empty() {
                s.slots
                    .iter()
                    .filter(|x| x.member.status.is_live())
                    .map(|x| x.member.id)
                    .collect()
            } else {
                names
                    .iter()
                    .filter_map(|n| find(&s.slots, n).map(|i| s.slots[i].member.id))
                    .collect()
            }
        };
        self.wait_ids(&ids, cancel).await
    }

    pub(crate) async fn wait_ids(&self, ids: &[Uuid], cancel: &CancellationToken) -> Vec<Member> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (rows, done) = self.rows(ids);
            if done || cancel.is_cancelled() {
                return rows;
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = cancel.cancelled() => return self.rows(ids).0,
            }
        }
    }

    fn rows(&self, ids: &[Uuid]) -> (Vec<Member>, bool) {
        let s = self.lock();
        let rows: Vec<Member> = ids
            .iter()
            .filter_map(|id| s.slots.iter().find(|x| x.member.id == *id))
            .map(|x| x.member.clone())
            .collect();
        let done = rows.iter().all(|m| !m.status.is_live());
        (rows, done)
    }

    /// Marks members as handed to their parent.
    pub(crate) fn collect(&self, ids: &[Uuid]) {
        let mut s = self.lock();
        for slot in s.slots.iter_mut().filter(|x| ids.contains(&x.member.id)) {
            if !slot.member.status.is_live() {
                slot.collected = true;
            }
        }
    }

    /// Children of `parent` still going or finished and not yet collected.
    pub(crate) fn pending_of(&self, parent: Uuid) -> Vec<Uuid> {
        self.lock()
            .slots
            .iter()
            .filter(|x| x.member.parent == Some(parent))
            .filter(|x| x.member.status.is_live() || !x.collected)
            .map(|x| x.member.id)
            .collect()
    }

    /// Resolves names among the children of `parent`.
    pub(crate) fn children_named(
        &self,
        parent: Uuid,
        names: &[String],
    ) -> Result<Vec<Uuid>, TeamError> {
        let s = self.lock();
        names
            .iter()
            .map(|n| {
                s.slots
                    .iter()
                    .find(|x| {
                        x.member.parent == Some(parent)
                            && (x.member.name == *n || x.member.id.to_string() == *n)
                    })
                    .map(|x| x.member.id)
                    .ok_or_else(|| TeamError::NotFound(n.clone()))
            })
            .collect()
    }

    pub(crate) fn stop_ids(&self, ids: &[Uuid]) {
        let mut s = self.lock();
        for slot in s.slots.iter_mut().filter(|x| ids.contains(&x.member.id)) {
            if slot.member.status.is_live() {
                slot.stop_asked = true;
                slot.cancel.cancel();
            }
        }
    }

    pub(crate) fn update(&self, id: Uuid, f: impl FnOnce(&mut Member)) {
        {
            let mut s = self.lock();
            if let Some(slot) = s.slots.iter_mut().find(|x| x.member.id == id) {
                f(&mut slot.member);
            }
        }
        self.changed.notify_waiters();
    }

    /// Records how a member ended and, when given, parks its agent for a
    /// steering turn, under one lock and without waking waiters: that is
    /// [`Team::release`]'s job, once the `Finished` event is recorded. A
    /// parent woken by the row therefore finds the event in place and can
    /// steer the member at once, instead of being told it has ended.
    fn settle(&self, id: Uuid, f: impl FnOnce(&mut Member), park: Option<Agent>) {
        let mut s = self.lock();
        if let Some(slot) = s.slots.iter_mut().find(|x| x.member.id == id) {
            f(&mut slot.member);
        }
        if let Some(agent) = park {
            s.parked.insert(id, agent);
        }
    }

    /// The calling agent as the team sees it: the top agent, or one of the
    /// members when the turn scope names one.
    pub fn parent_view(&self, scope: Option<TurnScope>) -> ParentView {
        // The budget is read before the lock: the reading may itself ask
        // the team (its children's spend).
        let left = match &scope {
            Some(sc) => sc.budget_left.as_ref().map_or(sc.budget_remaining, |f| f()),
            None => {
                let root = self.lock().root.as_ref().map(|r| r.budget_left.clone());
                root.and_then(|f| f())
            }
        };
        let s = self.lock();
        let (id, model, cancel, budget, observer, gate) = match scope {
            Some(sc) => (
                sc.task_id,
                sc.model,
                sc.cancel,
                left,
                sc.observer,
                Some(sc.gate),
            ),
            None => match &s.root {
                Some(r) => (
                    self.root_task,
                    r.model.clone(),
                    CancellationToken::new(),
                    left,
                    r.observer.clone(),
                    Some(r.gate.clone()),
                ),
                None => (
                    self.root_task,
                    String::new(),
                    CancellationToken::new(),
                    None,
                    Arc::new(NullObserver) as Arc<dyn TurnObserver>,
                    None,
                ),
            },
        };
        let (depth, tools, budget) = match s.slots.iter().find(|x| x.member.id == id) {
            Some(slot) => (
                slot.member.depth,
                slot.tools.clone(),
                budget.or(slot.budget),
            ),
            None => (0, s.root_tools.clone(), budget),
        };
        ParentView {
            id,
            depth,
            tools,
            model,
            budget_remaining: budget,
            cancel,
            observer,
            gate,
        }
    }

    /// Starts a child for `input` under `parent`, after every rule of the
    /// team policy. Returns the member as it stands (running). Must be
    /// called inside a tokio runtime: the child runs on a task.
    pub fn spawn(&self, input: SpawnInput, parent: &ParentView) -> Result<Member, TeamError> {
        self.spawn_with(input, parent, SpawnExtra::default())
    }

    /// [`Team::spawn`] with a plan's or a handoff's options.
    pub(crate) fn spawn_with(
        &self,
        input: SpawnInput,
        parent: &ParentView,
        extra: SpawnExtra,
    ) -> Result<Member, TeamError> {
        let p = &self.policy;
        if !p.enabled {
            return Err(TeamError::Disabled);
        }
        let Some(gate) = parent.gate.clone() else {
            return Err(TeamError::NoGate);
        };
        if gate.task_id() != parent.id {
            return Err(TeamError::NoGate);
        }
        if input.task.trim().is_empty() {
            return Err(TeamError::BadInput("task is empty".into()));
        }
        let depth = parent.depth.saturating_add(1);
        if depth > p.max_depth {
            return Err(TeamError::TooDeep {
                depth,
                max: p.max_depth,
            });
        }
        let mode = input.mode.unwrap_or_default();
        if mode == Mode::Session && !p.allow_session {
            return Err(TeamError::SessionDisabled);
        }
        let tools = self.child_tools(input.tools.as_deref(), &parent.tools, depth)?;
        let model = input
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| parent.model.clone());
        let prefix = input
            .name
            .as_deref()
            .and_then(|n| n.split_whitespace().next())
            .unwrap_or("agent")
            .to_string();

        // Reserve the slot under one lock, so two spawns cannot both pass
        // the concurrency check.
        let id = Uuid::new_v4();
        let cancel = parent.cancel.child_token();
        let (name, budget, factory, runner) = {
            let mut s = self.lock();
            let live = s
                .slots
                .iter()
                .filter(|x| x.member.status.is_live() && Some(x.member.id) != extra.replaces)
                .count();
            if live >= p.max_concurrent {
                return Err(TeamError::TooMany {
                    max: p.max_concurrent,
                });
            }
            let mut budget = self.child_budget(&s, parent, input.budget_usd, extra.replaces)?;
            if let Some(cap) = extra.budget {
                budget = Some(budget.map_or(cap, |b| b.min(cap)));
            }
            let (factory, runner) = (s.factory.clone(), s.runner.clone());
            match mode {
                Mode::Inline if factory.is_none() => return Err(TeamError::NoFactory),
                Mode::Session if runner.is_none() => return Err(TeamError::SessionDisabled),
                _ => {}
            }
            Self::prune(&mut s);
            let name = match &extra.name {
                Some(n) => unique_name(&s, n),
                None => next_in(&mut s, &prefix),
            };
            if let Some(run) = extra.plan_run {
                s.plan_of.insert(id, run);
            }
            if let Some(n) = extra.chain {
                s.chain.insert(id, n);
            }
            s.origin.insert(id, parent.clone());
            let session_log = self.session_path(parent.id, &name);
            s.slots.push(Slot {
                member: Member {
                    id,
                    name: name.clone(),
                    parent: Some(parent.id),
                    depth,
                    task: input.task.clone(),
                    model: model.clone(),
                    mode,
                    status: Status::Queued,
                    started: SystemTime::now(),
                    finished: None,
                    steps: 0,
                    tokens_in: 0,
                    tokens_out: 0,
                    cost_micro_usd: 0,
                    context_tokens: 0,
                    context_window: 0,
                    session_log,
                    result: None,
                },
                cancel: cancel.clone(),
                asks: None,
                tools: tools.clone(),
                budget,
                stop_asked: false,
                collected: false,
                charged: false,
                live: None,
            });
            (name, budget, factory, runner)
        };

        let mut child_observer =
            ChildObserver::new(name.clone(), parent.observer.clone()).for_member(self.clone(), id);
        if mode == Mode::Inline && self.lock().idle_limit.is_some() {
            let watch = Arc::new(IdleWatch::default());
            self.lock().watches.insert(id, watch.clone());
            child_observer = child_observer.with_watch(watch);
        }
        let observer = Arc::new(child_observer);
        let spec = ChildSpec {
            id,
            parent: parent.id,
            name: name.clone(),
            task: input.task.clone(),
            model: model.clone(),
            tools,
            budget_micro_usd: budget,
            max_turns: 1,
            depth,
            session_log: self.session_path(parent.id, &name),
            observer: observer.clone(),
            lease: None,
            extra_tools: Vec::new(),
            floor: None,
        };
        let mut spec = spec;
        // The safety floor: the child never holds more than its parent
        // (tools, mode, budget, depth, egress, acknowledged, workspace).
        let floor_check = self.child_floor(&gate, parent, &spec);
        spec.floor = floor_check.as_ref().ok().cloned();
        if extra.lease {
            self.lock().leased.insert(id);
            let scope = LeaseScope {
                leases: self.lock().leases.clone(),
                member: id,
                name: name.clone(),
            };
            spec.extra_tools
                .push(Arc::new(LeaseTool::new(self.clone(), scope.clone())));
            spec.lease = Some(scope);
        }
        let started = match (floor_check, mode, factory, runner) {
            (Err(hit), ..) => {
                gate.record_floor_hit(&hit);
                Err(TeamError::Floor(hit.reason().to_string()))
            }
            (Ok(_), Mode::Inline, Some(f), _) => {
                self.start_inline(&spec, f.as_ref(), &gate, observer, cancel)
            }
            (Ok(_), Mode::Session, _, Some(r)) => {
                spawned(&gate, &spec);
                self.start_session(spec.clone(), r, cancel);
                Ok(())
            }
            _ => Err(TeamError::NoFactory),
        };
        if let Err(e) = started {
            {
                let mut s = self.lock();
                s.slots.retain(|x| x.member.id != id);
                s.plan_of.remove(&id);
                s.origin.remove(&id);
            }
            self.changed.notify_waiters();
            return Err(e);
        }
        self.event(TeamEventKind::Spawned {
            name: name.clone(),
            parent: self.name_of(parent.id),
        });
        Ok(self.get(&id.to_string()).expect("the slot was just added"))
    }

    fn child_tools(
        &self,
        asked: Option<&[String]>,
        parent: &[String],
        depth: u8,
    ) -> Result<Vec<String>, TeamError> {
        let mut tools: Vec<String> = match asked {
            Some(asked) => {
                let missing: Vec<String> = asked
                    .iter()
                    .filter(|t| !parent.contains(t))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    return Err(TeamError::ToolsNotAllowed(missing));
                }
                asked.to_vec()
            }
            // Defaults the parent lacks are left out, not refused.
            None => self
                .policy
                .default_tools
                .iter()
                .filter(|t| parent.contains(t))
                .cloned()
                .collect(),
        };
        if depth >= self.policy.max_depth {
            tools.retain(|t| !SPAWN_TOOLS.contains(&t.as_str()));
        }
        tools.extend(
            TALK_TOOLS
                .iter()
                .filter(|t| parent.iter().any(|p| p == *t))
                .map(|t| t.to_string()),
        );
        // Drop repeats, keeping the order asked for.
        let mut seen = std::collections::HashSet::new();
        tools.retain(|t| seen.insert(t.clone()));
        Ok(tools)
    }

    /// The floor context for `spec`, after [`floor::check_child`] passes
    /// on the parent's grant and context against the child's.
    fn child_floor(
        &self,
        gate: &Gate,
        parent: &ParentView,
        spec: &ChildSpec,
    ) -> Result<floor::ChildFloor, govrun_govern::floor::Hit> {
        let parent_floor = floor::ChildFloor::of_gate(gate, &self.workspace);
        let child_floor = parent_floor.for_child();
        let parent_budget = parent.budget_remaining.unwrap_or(u64::MAX);
        let parent_grant = govrun_govern::floor::Grant {
            mode: parent_floor.mode,
            tools: parent.tools.iter().cloned().collect(),
            budget_micro_usd: parent_budget,
            depth: u32::from(parent.depth),
        };
        let child_grant = govrun_govern::floor::Grant {
            mode: child_floor.mode,
            tools: spec.tools.iter().cloned().collect(),
            budget_micro_usd: spec.budget_micro_usd.unwrap_or(parent_budget),
            depth: u32::from(spec.depth),
        };
        floor::check_child(&parent_grant, &parent_floor, &child_grant, &child_floor)?;
        Ok(child_floor)
    }

    /// min(asked, what the parent has left × child_budget_pct), where what
    /// it has left excludes what its finished children spent and the
    /// budgets its live children still hold.
    fn child_budget(
        &self,
        s: &TeamState,
        parent: &ParentView,
        asked_usd: Option<f64>,
        skip: Option<Uuid>,
    ) -> Result<Option<u64>, TeamError> {
        let asked = match asked_usd {
            Some(usd) if !(usd.is_finite() && usd > 0.0) => {
                return Err(TeamError::BadInput(
                    "budget_usd must be a positive number".into(),
                ));
            }
            Some(usd) => Some((usd * 1_000_000.0).round() as u64),
            None => None,
        };
        let Some(remaining) = parent.budget_remaining else {
            return Ok(asked);
        };
        let held: u64 = s
            .slots
            .iter()
            .filter(|x| x.member.parent == Some(parent.id) && x.member.status.is_live())
            .filter(|x| Some(x.member.id) != skip)
            .filter_map(|x| x.budget)
            .sum();
        let spent = s.spent.get(&parent.id).copied().unwrap_or(0);
        let left = remaining.saturating_sub(held).saturating_sub(spent);
        let cap = (u128::from(left) * u128::from(self.policy.child_budget_pct) / 100) as u64;
        if cap == 0 {
            return Err(TeamError::NoBudget);
        }
        Ok(Some(asked.map_or(cap, |a| a.min(cap))))
    }

    fn session_path(&self, parent: Uuid, name: &str) -> PathBuf {
        child_session_path(&self.workspace, parent, name)
    }

    fn start_inline(
        &self,
        spec: &ChildSpec,
        factory: &dyn AgentFactory,
        parent_gate: &Gate,
        observer: Arc<ChildObserver>,
        cancel: CancellationToken,
    ) -> Result<(), TeamError> {
        let mut agent = factory.child(spec)?;
        if agent.gate().task_id() != spec.id {
            return Err(TeamError::Agent(
                "the child's gate must carry the child's task id".into(),
            ));
        }
        spawned(parent_gate, spec);
        agent.gate().task_started_named(
            &spec.model,
            &self.workspace.display().to_string(),
            std::process::id(),
            Some(spec.name.clone()),
        );
        let asks = agent.ask_handle();
        let window = agent.model().context_window;
        self.update(spec.id, |m| {
            m.status = Status::Running;
            m.context_window = window;
        });
        if let Some(slot) = self
            .lock()
            .slots
            .iter_mut()
            .find(|x| x.member.id == spec.id)
        {
            slot.asks = Some(asks);
            slot.live = Some(agent.spend_handle());
        }
        agent.set_incoming(mail::source(self, spec.id));
        // Its own children's spend and held shares count against its cap.
        if agent.outside_spend().is_none() {
            agent.set_outside_spend(self.outside_spend_for(spec.id));
        }
        self.lock().observers.insert(spec.id, observer);
        let task = handback::with_not_done_ask(&spec.task);
        self.drive(spec.id, agent, task, cancel);
        Ok(())
    }

    /// Runs one turn of an inline member on a task and records how it
    /// ended; afterwards the agent is parked for a steering turn, or its
    /// handoff is carried out.
    fn drive(&self, id: Uuid, mut agent: Agent, task: String, cancel: CancellationToken) {
        let team = self.clone();
        self.supervise(id, async move {
            let (observer, budget) = {
                let s = team.lock();
                (
                    s.observers.get(&id).cloned(),
                    s.slots
                        .iter()
                        .find(|x| x.member.id == id)
                        .and_then(|x| x.budget),
                )
            };
            // The idle limit: nothing in flight and nothing heard for the
            // limit stops the member through the same cancel token as a
            // stop does.
            let over = CancellationToken::new();
            let idle = {
                let s = team.lock();
                s.watches.get(&id).cloned().zip(s.idle_limit)
            };
            if let Some((watch, limit)) = idle {
                let (team, cancel, over) = (team.clone(), cancel.clone(), over.clone());
                watch.touch();
                tokio::spawn(async move {
                    let tick = (limit / 4).clamp(
                        std::time::Duration::from_millis(10),
                        std::time::Duration::from_secs(5),
                    );
                    loop {
                        tokio::select! {
                            _ = over.cancelled() => return,
                            _ = tokio::time::sleep(tick) => {}
                        }
                        if watch.idle_for().is_some_and(|d| d >= limit) {
                            let why = format!(
                                "no activity for {}",
                                govrun_core::limits::span_word(limit)
                            );
                            team.lock().idle_stopped.insert(id, why);
                            cancel.cancel();
                            return;
                        }
                    }
                });
            }
            let report = agent.run_turn(&task, cancel).await;
            over.cancel();
            let stop_asked = team.stop_asked(id);
            let idle_why = team.lock().idle_stopped.remove(&id);
            let handoff = team.lock().handoff.remove(&id);
            // A handoff starts its successor while this member still holds
            // its row, so nothing sees it Done before the outcome is known.
            let handed: Option<Result<String, String>> = match handoff {
                Some(req) => {
                    let said = observer.as_ref().map(|o| o.text()).unwrap_or_default();
                    let context = match req.context {
                        HandoffContext::Summary => Some(handoff_summary(&mut agent, &said).await),
                        HandoffContext::None => None,
                    };
                    let left = budget.map(|b| b.saturating_sub(agent.session_cost()));
                    Some(team.hand_over(id, req, context, left))
                }
                None => None,
            };
            let (status, reason) = match &report {
                _ if matches!(handed, Some(Err(_))) => (Status::Failed, FinishReason::Failed),
                _ if handed.is_some() => (Status::Done, FinishReason::Completed),
                Ok(r) => match r.stop {
                    StopCause::EndTurn | StopCause::MaxToolCalls => {
                        (Status::Done, FinishReason::Completed)
                    }
                    StopCause::Budget => (Status::OverBudget, FinishReason::Failed),
                    StopCause::Interrupted if stop_asked => {
                        (Status::Stopped, FinishReason::StoppedByYou)
                    }
                    StopCause::Interrupted => (Status::Stopped, FinishReason::Interrupted),
                    _ => (Status::Failed, FinishReason::Failed),
                },
                Err(_) => (Status::Failed, FinishReason::Failed),
            };
            let said = observer.as_ref().map(|o| o.text()).unwrap_or_default();
            let mut text = said.clone();
            match (&report, status) {
                _ if handed.is_some() => {
                    text = match &handed {
                        Some(Ok(to)) => format!("handed off to {to}"),
                        Some(Err(e)) => e.clone(),
                        None => String::new(),
                    };
                }
                (_, Status::OverBudget) => text.push_str(&format!(
                    "\n[stopped at its budget of ${:.2}; the text above is partial]",
                    budget.unwrap_or(0) as f64 / 1_000_000.0
                )),
                (_, Status::Stopped) if stop_asked => {
                    text.push_str("\n[stopped by the parent; the text above is partial]")
                }
                (_, Status::Stopped) if idle_why.is_some() => text.push_str(&format!(
                    "\n[stopped: {}; the text above is partial]",
                    idle_why.as_deref().unwrap_or_default()
                )),
                (_, Status::Stopped) => text.push_str("\n[interrupted; the text above is partial]"),
                (Ok(r), Status::Failed) => {
                    text.push_str(&format!("\n[ended early: {}]", r.stop.word()))
                }
                (Err(e), _) => text.push_str(&format!("\n[failed: {e}]")),
                _ => {}
            }
            let handback = match &handed {
                Some(_) => None,
                None => observer.as_ref().map(|o| o.handback(&said)),
            };
            let cost = agent.session_cost();
            agent
                .gate()
                .task_finished(reason, cost as f64 / 1_000_000.0, 0, 0);
            let summary = match &idle_why {
                Some(why) if status == Status::Stopped && !stop_asked => {
                    agent.gate().idle_stopped(&format!(
                        "sub-agent {} stopped: {why}",
                        observer.as_ref().map(|o| o.name()).unwrap_or("agent")
                    ));
                    format!("stopped: {why}")
                }
                _ => clip(
                    text.lines().find(|l| !l.trim().is_empty()).unwrap_or(""),
                    120,
                ),
            };
            // The row settles and the agent is parked in one step; waiters
            // wake in release(), after the Finished event.
            let context = (agent.context_used_tokens().0, agent.model().context_window);
            let park = if handed.is_none() { Some(agent) } else { None };
            team.settle(
                id,
                |m| {
                    if let Ok(r) = &report {
                        m.steps = m.steps.max(r.tool_calls);
                        m.tokens_in = u64::from(r.usage.input)
                            + u64::from(r.usage.cache_read)
                            + u64::from(r.usage.cache_write);
                        m.tokens_out = u64::from(r.usage.output);
                    }
                    m.cost_micro_usd = cost;
                    (m.context_tokens, m.context_window) = context;
                    m.status = status;
                    m.finished = Some(SystemTime::now());
                    m.result = Some(Result_ {
                        text,
                        summary,
                        session_log: None,
                        cost_micro_usd: None,
                        handback,
                    });
                },
                park,
            );
            team.release(id);
        });
    }

    /// A parked member's next turn on `text` (a steering message).
    pub(crate) fn relaunch(&self, id: Uuid, mut agent: Agent, text: String) {
        let cancel = {
            let mut s = self.lock();
            let origin = s.origin.get(&id).map(|o| o.cancel.clone());
            let cancel = origin.map_or_else(CancellationToken::new, |c| c.child_token());
            let mut undo = None;
            if let Some(slot) = s.slots.iter_mut().find(|x| x.member.id == id) {
                slot.cancel = cancel.clone();
                slot.stop_asked = false;
                slot.asks = Some(agent.ask_handle());
                if slot.charged {
                    slot.charged = false;
                    undo = slot.member.parent.map(|p| (p, slot.member.cost_micro_usd));
                }
            }
            // The whole spend is charged again when this turn ends.
            if let Some((p, c)) = undo
                && let Some(x) = s.spent.get_mut(&p)
            {
                *x = x.saturating_sub(c);
            }
            cancel
        };
        if let Some(o) = self.lock().observers.get(&id) {
            o.reset();
        }
        agent.set_max_turns(agent.turns_run().saturating_add(1));
        let text = handback::with_not_done_ask(&text);
        self.drive(id, agent, text, cancel);
    }

    /// Starts the sibling a handoff asked for.
    fn hand_over(
        &self,
        from: Uuid,
        req: handoff::HandoffRequest,
        context: Option<String>,
        budget: Option<u64>,
    ) -> Result<String, String> {
        let (origin, plan_run, caller, leased, chain) = {
            let s = self.lock();
            let slot = s.slots.iter().find(|x| x.member.id == from);
            (
                s.origin.get(&from).cloned(),
                s.plan_of.get(&from).copied(),
                slot.map(|x| {
                    (
                        x.member.name.clone(),
                        x.tools.clone(),
                        x.member.model.clone(),
                        x.member.mode,
                    )
                }),
                s.leased.contains(&from),
                s.chain.get(&from).copied().unwrap_or(0),
            )
        };
        let (Some(origin), Some((from_name, tools, model, mode))) = (origin, caller) else {
            return Err(format!(
                "handoff to {} failed: the caller is gone",
                req.to_name
            ));
        };
        let (task, _) = govrun_tools::secrets::redact(&req.task);
        let task = match context {
            Some(c) if !c.trim().is_empty() => {
                let (c, _) = govrun_tools::secrets::redact(&c);
                format!("{task}\n\nContext from {from_name}:\n{c}")
            }
            _ => task,
        };
        // The successor runs as the caller did: same tools, model, mode and
        // leases, never more.
        let input = SpawnInput {
            task,
            model: Some(model),
            tools: Some(
                tools
                    .into_iter()
                    .filter(|t| !TALK_TOOLS.contains(&t.as_str()))
                    .collect(),
            ),
            mode: Some(mode),
            ..SpawnInput::default()
        };
        let extra = SpawnExtra {
            name: Some(req.to_name.clone()),
            plan_run,
            budget,
            lease: leased,
            replaces: Some(from),
            // Set with the slot: the successor runs as soon as it is
            // spawned, and must not hand off again past the limit.
            chain: Some(chain + 1),
        };
        let started = if budget == Some(0) {
            Err(TeamError::NoBudget)
        } else {
            self.spawn_with(input, &origin, extra)
        };
        match started {
            Ok(m) => {
                self.event(TeamEventKind::Handoff {
                    from: from_name,
                    to: m.name.clone(),
                });
                Ok(m.name)
            }
            Err(e) => Err(format!("handoff to {} failed: {e}", req.to_name)),
        }
    }

    fn start_session(
        &self,
        spec: ChildSpec,
        runner: Arc<dyn SessionRunner>,
        cancel: CancellationToken,
    ) {
        self.update(spec.id, |m| m.status = Status::Running);
        let team = self.clone();
        let id = spec.id;
        self.supervise(id, async move {
            let out = runner.run(&spec, cancel).await;
            let stop_asked = team.stop_asked(spec.id);
            let grant = spec.budget_micro_usd.unwrap_or(0);
            team.settle(
                spec.id,
                |m| {
                    m.finished = Some(SystemTime::now());
                    // The parent pays what the child reported, else its grant.
                    m.cost_micro_usd = match &out {
                        Ok(r) => r.cost_micro_usd,
                        Err(TeamError::ChildFailed { cost_micro_usd, .. }) => *cost_micro_usd,
                        Err(_) => None,
                    }
                    // Never above the grant, whatever a runner reports.
                    .map(|c| spec.budget_micro_usd.map_or(c, |b| c.min(b)))
                    .unwrap_or(grant);
                    match out {
                        Ok(r) => {
                            if let Some(p) = &r.session_log {
                                m.session_log = p.clone();
                            }
                            m.status = Status::Done;
                            m.result = Some(r);
                        }
                        Err(TeamError::Stopped) => {
                            m.status = Status::Stopped;
                            let why = if stop_asked {
                                "stopped by the parent"
                            } else {
                                "interrupted"
                            };
                            m.result = Some(Result_ {
                                text: format!("[{why}]"),
                                summary: why.to_string(),
                                session_log: None,
                                cost_micro_usd: None,
                                handback: None,
                            });
                        }
                        Err(e) => {
                            m.status = Status::Failed;
                            // A partial answer stays, after the failure line.
                            let partial = match &e {
                                TeamError::ChildFailed { text, .. } if !text.trim().is_empty() => {
                                    format!("\n{text}")
                                }
                                _ => String::new(),
                            };
                            m.result = Some(Result_ {
                                text: format!("[failed: {e}]{partial}"),
                                summary: clip(&e.to_string(), 120),
                                session_log: None,
                                cost_micro_usd: None,
                                handback: None,
                            });
                        }
                    }
                },
                None,
            );
            team.release(spec.id);
        });
    }

    fn stop_asked(&self, id: Uuid) -> bool {
        self.lock()
            .slots
            .iter()
            .any(|x| x.member.id == id && x.stop_asked)
    }

    /// Runs a member's work on a task; if it panics (or is torn down), the
    /// member ends `Failed` instead of staying live forever.
    fn supervise<F>(&self, id: Uuid, work: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(work);
        let team = self.clone();
        tokio::spawn(async move {
            if let Err(e) = handle.await {
                let why = if e.is_panic() {
                    "the subagent panicked"
                } else {
                    "the subagent's task was dropped"
                };
                team.settle(
                    id,
                    |m| {
                        if m.status.is_live() {
                            m.status = Status::Failed;
                            m.finished = Some(SystemTime::now());
                            m.result = Some(Result_ {
                                text: format!("[failed: {why}]"),
                                summary: why.to_string(),
                                session_log: None,
                                cost_micro_usd: None,
                                handback: None,
                            });
                        }
                    },
                    None,
                );
                team.release(id);
            }
        });
    }

    /// Drops what a finished member no longer needs and charges what it
    /// spent to its parent (once).
    fn release(&self, id: Uuid) {
        let finished = {
            let s = self.lock();
            s.leases.release(id);
            s.slots
                .iter()
                .find(|x| x.member.id == id)
                .map(|x| (x.member.name.clone(), x.member.status))
        };
        if let Some((name, status)) = finished {
            self.event(TeamEventKind::Finished { name, status });
        }
        {
            let mut s = self.lock();
            let mut charge = None;
            if let Some(slot) = s.slots.iter_mut().find(|x| x.member.id == id) {
                slot.asks = None;
                if !slot.charged {
                    slot.charged = true;
                    charge = slot.member.parent.map(|p| (p, slot.member.cost_micro_usd));
                }
            }
            if let Some((parent, cost)) = charge {
                *s.spent.entry(parent).or_insert(0) += cost;
            }
        }
        self.changed.notify_waiters();
    }

    /// Keeps the list bounded: past [`MAX_MEMBERS`] rows, the oldest
    /// finished rows go, collected ones first.
    /// Rows go leaves first: a row with children still listed stays, so
    /// a member's subtree walk always reaches every listed descendant
    /// (each pruned row's spend is kept under its parent). A finished row
    /// whose descendants are all finished has a finished leaf below it,
    /// so pruning goes on; when every finished row still has a running
    /// descendant (or nothing is finished), nothing is prunable and the
    /// list grows past [`MAX_MEMBERS`] until rows finish, as it does when
    /// every member is running.
    fn prune(s: &mut TeamState) {
        while s.slots.len() >= MAX_MEMBERS {
            let parents: std::collections::HashSet<Uuid> =
                s.slots.iter().filter_map(|x| x.member.parent).collect();
            let prunable = |x: &Slot| {
                !x.member.status.is_live() && x.charged && !parents.contains(&x.member.id)
            };
            let at = s
                .slots
                .iter()
                .position(|x| prunable(x) && x.collected)
                .or_else(|| s.slots.iter().position(prunable));
            match at {
                Some(i) => {
                    let row = s.slots.remove(i);
                    s.pruned_cost = s.pruned_cost.saturating_add(row.spent());
                    let below = s.pruned_under.remove(&row.member.id).unwrap_or(0);
                    if let Some(parent) = row.member.parent {
                        let kept = s.pruned_under.entry(parent).or_insert(0);
                        *kept = kept.saturating_add(row.spent()).saturating_add(below);
                    }
                    s.pruned_count = s.pruned_count.saturating_add(1);
                    let gone = row.member.id;
                    s.parked.remove(&gone);
                    s.observers.remove(&gone);
                    s.origin.remove(&gone);
                    s.boxes.remove(&gone);
                }
                None => break,
            }
        }
    }
}

/// `SubagentSpawned` through the parent's gate (its task id), before the
/// child's own `TaskStarted`.
fn spawned(parent_gate: &Gate, spec: &ChildSpec) {
    parent_gate.record_subagent_spawned(spec.id, &spec.model);
}

impl Team {
    /// Binds the top agent: its gate, observer and model for runs started
    /// outside a turn (a plan file), and its mailbox.
    pub fn bind(&self, agent: &mut Agent) {
        agent.set_incoming(mail::source(self, self.root_task));
        self.lock().root = Some(RootBinding {
            gate: agent.gate_handle(),
            observer: agent.observer_handle(),
            model: agent.model().id.clone(),
            budget_left: agent.budget_left_fn(),
        });
    }

    /// What the top agent's live children still hold of the budget
    /// shares they were given and have not spent: not the top agent's to
    /// spend while they run.
    pub fn children_reserved(&self) -> u64 {
        self.lock().reserved_under(self.root_task)
    }

    /// The outside spend of member `id`'s own agent: what its children
    /// spent (at any depth) and what its live children still hold, so its
    /// cap check counts them as the top agent's does. Reads the team while
    /// it lives (a weak handle: no cycle through a parked agent).
    pub fn outside_spend_for(&self, id: Uuid) -> govrun_agent::OutsideSpend {
        let (a, b) = (Arc::downgrade(&self.inner), Arc::downgrade(&self.inner));
        let read = |w: &std::sync::Weak<Mutex<TeamState>>, f: &dyn Fn(&TeamState) -> u64| {
            w.upgrade().map_or(0, |m| {
                let s = m.lock().unwrap_or_else(|e| e.into_inner());
                f(&s)
            })
        };
        govrun_agent::OutsideSpend {
            other: Arc::new(|| 0),
            children: Arc::new(move || read(&a, &|s| s.descendants_spent(id))),
            reserved: Arc::new(move || read(&b, &|s| s.reserved_under(id))),
        }
    }

    /// What every member spent on its own calls, summed under the lock
    /// (for the top agent's budget and the session total; nothing is
    /// cloned): running members as their calls are priced, finished ones
    /// as they settled, and rows pruned off the list.
    pub fn children_cost(&self) -> u64 {
        let s = self.lock();
        s.slots
            .iter()
            .map(Slot::spent)
            .fold(s.pruned_cost, u64::saturating_add)
    }

    /// How many members the session started, pruned rows included.
    pub fn children_count(&self) -> u32 {
        let s = self.lock();
        (s.slots.len() as u32).saturating_add(s.pruned_count)
    }

    /// Each member's spend in start order (running ones as priced so far),
    /// and what the pruned rows spent with their count.
    pub fn children_spend(&self) -> (Vec<ChildSpend>, u64, u32) {
        let s = self.lock();
        let mut rows: Vec<ChildSpend> = s
            .slots
            .iter()
            .map(|x| ChildSpend {
                id: x.member.id,
                name: x.member.name.clone(),
                parent: x.member.parent,
                depth: x.member.depth,
                started: x.member.started,
                cost_micro_usd: x.spent(),
                running: x.member.status.is_live(),
            })
            .collect();
        rows.sort_by_key(|r| r.started);
        (rows, s.pruned_cost, s.pruned_count)
    }

    /// The agent running the current turn (the top agent outside one).
    pub(crate) fn caller(&self) -> Caller {
        let id = govrun_agent::scope::current().map_or(self.root_task, |s| s.task_id);
        Caller {
            id,
            name: self.name_of(id),
        }
    }

    /// Adds an event (the oldest go past [`events::MAX_EVENTS`]).
    pub(crate) fn event(&self, kind: TeamEventKind) {
        let mut s = self.lock();
        if s.events.len() >= events::MAX_EVENTS {
            s.events.pop_front();
        }
        s.events.push_back(TeamEvent {
            at: SystemTime::now(),
            kind,
        });
    }

    /// Everything that happened, in order.
    pub fn events(&self) -> Vec<TeamEvent> {
        self.lock().events.iter().cloned().collect()
    }

    /// A note on the top agent's observer, when one is bound.
    pub(crate) fn root_note(&self, kind: govrun_agent::NoteKind, text: &str) {
        let observer = self.lock().root.as_ref().map(|r| r.observer.clone());
        if let Some(o) = observer {
            o.note(kind, text);
        }
    }
}

/// The summary a handoff passes on: the ledger's summary after a
/// compaction (through the agent's summariser, audited and priced), else
/// what the caller wrote.
async fn handoff_summary(agent: &mut Agent, said: &str) -> String {
    agent.compact_now().await;
    let summary = agent
        .ledger()
        .entries()
        .iter()
        .rev()
        .find(|e| e.kind == govrun_context::EntryKind::Summary)
        .map(|e| e.text.clone());
    summary.unwrap_or_else(|| clip(said, 4_000))
}

/// `wanted`, or `wanted.2`, `wanted.3` when taken.
fn unique_name(s: &TeamState, wanted: &str) -> String {
    let taken = |n: &str| s.slots.iter().any(|x| x.member.name == n);
    if !taken(wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|i| format!("{wanted}.{i}"))
        .find(|n| !taken(n))
        .expect("an unused name")
}

fn next_in(s: &mut TeamState, prefix: &str) -> String {
    let prefix = name_prefix(prefix);
    let n = s.counters.entry(prefix.clone()).or_insert(0);
    *n += 1;
    format!("{prefix}-{n}")
}

/// Index of the slot named `name_or_id`.
fn find(slots: &[Slot], name_or_id: &str) -> Option<usize> {
    slots
        .iter()
        .position(|s| s.member.name == name_or_id || s.member.id.to_string() == name_or_id)
}

/// A name prefix: lower case letters, digits and dashes, `agent` when
/// nothing is left.
fn name_prefix(raw: &str) -> String {
    let p: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect::<String>()
        .to_ascii_lowercase();
    let p = p.trim_matches('-').to_string();
    if p.is_empty() { "agent".to_string() } else { p }
}

/// `s` cut to `max` characters, with an ellipsis when cut.
pub(crate) fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The session log of `name`, a child of `parent`, under `workspace`.
pub fn child_session_path(workspace: &Path, parent: Uuid, name: &str) -> PathBuf {
    workspace
        .join(".govrun")
        .join("sessions")
        .join(format!("{parent}.{}.jsonl", name.replace(['/', '\\'], ".")))
}
