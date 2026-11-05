#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_agent::{
    Agent, AgentConfig, AgentDeps, AskView, InMemory, NoteKind, StatusLine, ToolCallView,
    TurnObserver,
};
use govrun_context::{
    Budget, EntryKind, FakeSummarizer, Heuristic, Layer, Ledger, MemSpill, SpillStore,
};
use govrun_govern::{Gate, Mode, Policy, VecSink};
use govrun_provider::{
    Block, Catalog, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use govrun_team::{AgentFactory, ChildSpec, SessionRunner, Team, TeamError, TeamPolicy};
use govrun_tools::{Fence, Limits, Toolbox};
use serde_json::{Value, json};
use uuid::Uuid;

pub const MODEL: &str = "claude-sonnet-5";
pub const SMALL: &str = "claude-haiku-4-5";

/// Answers from a list, optionally after a pause; records requests.
pub struct Scripted {
    model: ModelInfo,
    replies: Mutex<VecDeque<Response>>,
    pause: Duration,
    barrier: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    boom: bool,
    on: Vec<(String, Response)>,
    tracker: Option<Arc<Tracker>>,
    /// Calls after the first wait at the first barrier (reached), then at
    /// the second (released).
    hold: Option<(Arc<tokio::sync::Barrier>, Arc<tokio::sync::Barrier>)>,
    pub requests: Mutex<Vec<Request>>,
}

impl Scripted {
    pub fn new(model: &str, replies: Vec<Response>, pause: Duration) -> Arc<Self> {
        Arc::new(Self {
            model: Catalog::bundled().resolve(model).unwrap().clone(),
            replies: Mutex::new(replies.into()),
            pause,
            barrier: Mutex::new(None),
            boom: false,
            on: Vec::new(),
            tracker: None,
            hold: None,
            requests: Mutex::new(Vec::new()),
        })
    }

    pub fn from_plan(model: &str, plan: Plan) -> Arc<Self> {
        Arc::new(Self {
            model: Catalog::bundled().resolve(model).unwrap().clone(),
            replies: Mutex::new(plan.replies.into()),
            pause: plan.pause,
            barrier: Mutex::new(plan.barrier),
            boom: plan.boom,
            on: plan.on,
            tracker: None,
            hold: plan.hold,
            requests: Mutex::new(Vec::new()),
        })
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let first = {
            let mut r = self.requests.lock().unwrap();
            r.push(req.clone());
            r.len() == 1
        };
        if let (false, Some((reached, released))) = (first, &self.hold) {
            reached.wait().await;
            released.wait().await;
        }
        let _inside = self.tracker.as_ref().map(|t| t.enter());
        assert!(!self.boom, "provider blew up");
        // The barrier holds the first call only.
        let barrier = self.barrier.lock().unwrap().take();
        if let Some(b) = barrier {
            b.wait().await;
        }
        if !self.pause.is_zero() {
            tokio::time::sleep(self.pause).await;
        }
        let seen = serde_json::to_string(&req.messages).unwrap_or_default();
        let ruled = self
            .on
            .iter()
            .find(|(key, _)| {
                let esc = serde_json::to_string(key).unwrap();
                seen.contains(&esc[1..esc.len() - 1])
            })
            .map(|(_, r)| r.clone());
        let r = match ruled {
            Some(r) => r,
            None => self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| say("nothing more")),
        };
        for b in &r.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
        sink.event(StreamEvent::Done(r.usage));
        Ok(r)
    }
}

fn usage() -> Usage {
    Usage {
        input: 10,
        output: 5,
        cache_read: 0,
        cache_write: 0,
    }
}

/// A final answer.
pub fn say(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: usage(),
        model: MODEL.to_string(),
    }
}

/// Text plus tool calls `(id, name, input)`.
pub fn call(text: &str, calls: &[(&str, &str, Value)]) -> Response {
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(Block::Text(text.to_string()));
    }
    for (id, name, input) in calls {
        blocks.push(Block::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input: input.clone(),
        });
    }
    Response {
        usage_reported: true,
        blocks,
        stop: StopReason::ToolUse,
        usage: usage(),
        model: MODEL.to_string(),
    }
}

/// The tool results of a request's last message: (call id, content).
pub fn results(req: &Request) -> Vec<(String, String)> {
    req.messages
        .last()
        .map(|m| {
            m.blocks
                .iter()
                .filter_map(|b| match b {
                    Block::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => Some((tool_use_id.clone(), content.clone())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    Started(ToolCallView),
    Finished(ToolCallView, String),
    Status(StatusLine),
    Ask(AskView),
    Note(NoteKind, String),
    Text(String),
}

/// Records what an observer is told.
#[derive(Default)]
pub struct Recorder(pub Mutex<Vec<Seen>>);

impl Recorder {
    pub fn all(&self) -> Vec<Seen> {
        self.0.lock().unwrap().clone()
    }
    fn add(&self, s: Seen) {
        self.0.lock().unwrap().push(s);
    }
}

impl TurnObserver for Recorder {
    fn text_delta(&self, s: &str) {
        self.add(Seen::Text(s.to_string()));
    }
    fn tool_started(&self, call: &ToolCallView) {
        self.add(Seen::Started(call.clone()));
    }
    fn tool_finished(&self, call: &ToolCallView, summary: &str, _verdict: &str) {
        self.add(Seen::Finished(call.clone(), summary.to_string()));
    }
    fn status(&self, line: StatusLine) {
        self.add(Seen::Status(line));
    }
    fn context_line(&self, _line: &str) {}
    fn ask(&self, ask: AskView) {
        self.add(Seen::Ask(ask));
    }
    fn note(&self, kind: NoteKind, text: &str) {
        self.add(Seen::Note(kind, text.to_string()));
    }
}

pub fn ledger(budget: Budget) -> Ledger {
    let mut l = Ledger::new(budget, Heuristic);
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "You are a careful coding agent.",
        None,
    );
    l
}

/// What a child does: its replies and how long each takes.
#[derive(Clone, Default)]
pub struct Plan {
    pub replies: Vec<Response>,
    pub pause: Duration,
    /// Answer only once every child sharing it has asked.
    pub barrier: Option<Arc<tokio::sync::Barrier>>,
    /// Panic instead of answering.
    pub boom: bool,
    /// Answer with this when the request holds the text (checked first).
    pub on: Vec<(String, Response)>,
    /// The factory refuses to build this child.
    pub refuse: bool,
    /// Hold every call after the first: (reached, released).
    pub hold: Option<(Arc<tokio::sync::Barrier>, Arc<tokio::sync::Barrier>)>,
}

/// Counts provider calls in flight across children, and the most at once.
#[derive(Default)]
pub struct Tracker {
    now: std::sync::atomic::AtomicUsize,
    pub most: std::sync::atomic::AtomicUsize,
}

pub struct Inside<'a>(&'a Tracker);

impl Tracker {
    pub fn enter(&self) -> Inside<'_> {
        use std::sync::atomic::Ordering::SeqCst;
        let n = self.now.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(n, SeqCst);
        Inside(self)
    }
}

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        self.0.now.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Builds children from per-task plans, sharing the parent's audit sink,
/// spill store and memory; records every spec it was given.
pub struct Factory {
    pub ws: PathBuf,
    pub audit: Arc<VecSink>,
    pub spill: Arc<MemSpill>,
    pub memory: Arc<InMemory>,
    pub plans: Mutex<HashMap<String, Plan>>,
    pub specs: Mutex<Vec<ChildSpec>>,
    pub base: Mutex<Option<Toolbox>>,
    pub tracker: Arc<Tracker>,
    /// Each child's provider, by member name.
    pub providers: Mutex<HashMap<String, Arc<Scripted>>>,
}

impl Factory {
    pub fn plan(&self, task: &str, replies: Vec<Response>, pause: Duration) {
        self.plans.lock().unwrap().insert(
            task.to_string(),
            Plan {
                replies,
                pause,
                ..Plan::default()
            },
        );
    }

    pub fn plan_with(&self, task: &str, plan: Plan) {
        self.plans.lock().unwrap().insert(task.to_string(), plan);
    }

    pub fn specs(&self) -> Vec<ChildSpec> {
        self.specs.lock().unwrap().clone()
    }

    /// The provider of member `name`.
    pub fn provider(&self, name: &str) -> Arc<Scripted> {
        self.providers
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .expect("a child by that name")
    }

    /// Tasks given to children, in order.
    pub fn tasks(&self) -> Vec<String> {
        self.specs().iter().map(|s| s.task.clone()).collect()
    }
}

impl AgentFactory for Factory {
    fn child(&self, spec: &ChildSpec) -> Result<Agent, TeamError> {
        self.specs.lock().unwrap().push(spec.clone());
        // The plan whose key is the longest prefix of the task.
        let plan = self
            .plans
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| spec.task.starts_with(k.as_str()))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| Plan {
                replies: vec![say("child done")],
                ..Plan::default()
            });
        if plan.refuse {
            return Err(TeamError::Agent("refused by the test factory".into()));
        }
        let base = self.base.lock().unwrap().clone().expect("base toolbox");
        let gate = Gate::new(
            Policy::default(),
            Mode::Observe,
            &self.ws,
            spec.id,
            Box::new(self.audit.clone()),
        );
        let spill: Arc<dyn SpillStore + Send + Sync> = self.spill.clone();
        let deps = AgentDeps {
            provider: {
                let p = Scripted::from_plan(&spec.model, plan);
                let p = Arc::new(Scripted {
                    tracker: Some(self.tracker.clone()),
                    ..Arc::try_unwrap(p).ok().expect("fresh provider")
                });
                self.providers
                    .lock()
                    .unwrap()
                    .insert(spec.name.clone(), p.clone());
                p
            },
            toolbox: base,
            gate,
            ledger: ledger(Budget::default()),
            spill,
            memory: self.memory.clone(),
            summarizer: Arc::new(FakeSummarizer::default()),
            observer: spec.observer.clone(),
        };
        let mut cfg = AgentConfig::new(&self.ws, &spec.model);
        cfg.sensors = false;
        spec.build(cfg, deps)
    }
}

/// A parent agent with a team, over a temporary workspace.
pub struct Rig {
    pub dir: tempfile::TempDir,
    pub ws: PathBuf,
    pub audit: Arc<VecSink>,
    pub spill: Arc<MemSpill>,
    pub factory: Arc<Factory>,
    pub team: Team,
    pub root: Uuid,
    pub observer: Arc<Recorder>,
    pub toolbox: Toolbox,
    /// The top agent's gate, for spawns made outside a turn.
    pub gate: Arc<Gate>,
}

impl Rig {
    /// A read-only parent (read, glob, grep plus the team tools).
    pub fn new(policy: TeamPolicy) -> Rig {
        Self::with_runner(policy, None)
    }

    pub fn with_runner(policy: TeamPolicy, runner: Option<Arc<dyn SessionRunner>>) -> Rig {
        Self::build(policy, runner, &["read", "glob", "grep"])
    }

    /// A parent with every tool (swarm workers that write).
    pub fn writer(policy: TeamPolicy) -> Rig {
        Self::build(
            policy,
            None,
            &[
                "read", "glob", "grep", "write", "edit", "patch", "bash", "fetch", "todo",
            ],
        )
    }

    fn build(policy: TeamPolicy, runner: Option<Arc<dyn SessionRunner>>, allow: &[&str]) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().canonicalize().unwrap();
        let audit = Arc::new(VecSink::default());
        let spill = Arc::new(MemSpill::default());
        let memory = Arc::new(InMemory::default());
        let root = Uuid::new_v4();
        let factory = Arc::new(Factory {
            ws: ws.clone(),
            audit: audit.clone(),
            spill: spill.clone(),
            memory,
            plans: Mutex::default(),
            specs: Mutex::default(),
            base: Mutex::default(),
            tracker: Arc::default(),
            providers: Mutex::default(),
        });
        let team = Team::new(root, &ws, policy);
        let gate = Arc::new(Gate::new(
            Policy::default(),
            Mode::Observe,
            &ws,
            root,
            Box::new(audit.clone()),
        ));
        let store: Arc<dyn SpillStore + Send + Sync> = spill.clone();
        let full = Toolbox::new(Limits::default(), Fence::new(&ws).unwrap(), store);
        let toolbox = team.install(full.with_allowlist(allow), factory.clone(), runner);
        *factory.base.lock().unwrap() = Some(toolbox.clone());
        Rig {
            dir,
            ws,
            audit,
            spill,
            factory,
            team,
            root,
            observer: Arc::new(Recorder::default()),
            toolbox,
            gate,
        }
    }

    /// The parent agent, answering from `replies`.
    pub fn parent(
        &self,
        replies: Vec<Response>,
        budget: Budget,
        max_cost: Option<u64>,
    ) -> (Agent, Arc<Scripted>) {
        let provider = Scripted::new(MODEL, replies, Duration::ZERO);
        let gate = Gate::new(
            Policy::default(),
            Mode::Observe,
            &self.ws,
            self.root,
            Box::new(self.audit.clone()),
        );
        let spill: Arc<dyn SpillStore + Send + Sync> = self.spill.clone();
        let deps = AgentDeps {
            provider: provider.clone(),
            toolbox: self.toolbox.clone(),
            gate,
            ledger: ledger(budget),
            spill,
            memory: Arc::new(InMemory::default()),
            summarizer: Arc::new(FakeSummarizer::default()),
            observer: self.observer.clone(),
        };
        let mut cfg = AgentConfig::new(&self.ws, MODEL);
        cfg.sensors = false;
        cfg.max_cost_micro_usd = max_cost;
        (Agent::from_deps(cfg, deps).unwrap(), provider)
    }

    /// Rebuilds an agent (any task id) from its session log.
    pub async fn resume(&self, task: Uuid, path: &std::path::Path) -> Agent {
        let gate = Gate::new(
            Policy::default(),
            Mode::Observe,
            &self.ws,
            task,
            Box::new(self.audit.clone()),
        );
        let spill: Arc<dyn SpillStore + Send + Sync> = self.spill.clone();
        let deps = AgentDeps {
            provider: Scripted::new(MODEL, vec![], Duration::ZERO),
            toolbox: self.toolbox.clone(),
            gate,
            ledger: ledger(Budget::default()),
            spill,
            memory: Arc::new(InMemory::default()),
            summarizer: Arc::new(FakeSummarizer::default()),
            observer: Arc::new(Recorder::default()),
        };
        let mut cfg = AgentConfig::new(&self.ws, MODEL);
        cfg.sensors = false;
        Agent::resume_rebuild(cfg, deps, path).await.unwrap()
    }
}

/// Every text an agent's ledger holds, joined.
pub fn ledger_text(agent: &Agent) -> String {
    agent
        .ledger()
        .entries()
        .iter()
        .map(|e| e.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every text of a request's messages, joined.
pub fn request_text(req: &Request) -> String {
    req.messages
        .iter()
        .flat_map(|m| m.blocks.iter())
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.clone()),
            Block::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn agent_call(id: &str, input: Value) -> (&'static str, &'static str, Value) {
    (Box::leak(id.to_string().into_boxed_str()), "agent", input)
}

pub fn task(t: &str) -> Value {
    json!({ "task": t })
}
