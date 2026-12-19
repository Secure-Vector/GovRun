#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use govrun_agent::{
    Agent, AgentConfig, AgentDeps, AskView, InMemory, NoteKind, StatusLine, ToolCallView,
    TurnObserver,
};
use govrun_context::{
    Budget, Entry, EntryKind, FakeSummarizer, Heuristic, Layer, Ledger, MemSpill, SpillHandle,
    SpillStore, StructuredSummary, Summarizer,
};
use govrun_govern::{AuditSink, Gate, Mode, Policy, VecSink};
use govrun_provider::ToolSpec;
use govrun_provider::{
    Block, Catalog, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use govrun_tools::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, Toolbox,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub const MODEL: &str = "claude-sonnet-5";

/// A provider that answers from a script and records every request.
pub struct FakeProvider {
    model: ModelInfo,
    script: Mutex<VecDeque<Result<Response, ProviderError>>>,
    pub requests: Mutex<Vec<Request>>,
    /// When set, the next call records its request and then never answers,
    /// so a turn that must be dropped mid-way is provably pending there.
    pub stall_next: std::sync::atomic::AtomicBool,
    /// What [`Provider::audit_route`] answers (`None`, as most providers).
    pub route: Mutex<Option<String>>,
}

impl FakeProvider {
    pub fn new(script: Vec<Result<Response, ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            model: Catalog::bundled().get(MODEL).unwrap().clone(),
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
            stall_next: std::sync::atomic::AtomicBool::new(false),
            route: Mutex::new(None),
        })
    }

    /// A scripted provider serving `model` instead of the bundled entry.
    pub fn with_model(model: ModelInfo, script: Vec<Result<Response, ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            model,
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
            stall_next: std::sync::atomic::AtomicBool::new(false),
            route: Mutex::new(None),
        })
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Provider for FakeProvider {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    fn audit_route(&self) -> Option<String> {
        self.route.lock().unwrap().clone()
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.requests.lock().unwrap().push(req.clone());
        if self
            .stall_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            std::future::pending::<()>().await;
        }
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(text("done")));
        if let Ok(r) = &next {
            for b in &r.blocks {
                if let Block::Text(s) = b {
                    sink.event(StreamEvent::TextDelta(s.clone()));
                }
            }
            sink.event(StreamEvent::Done(r.usage));
        }
        next
    }
}

pub fn usage(output: u32) -> Usage {
    Usage {
        input: 0,
        output,
        cache_read: 0,
        cache_write: 0,
    }
}

/// A final text answer.
pub fn text(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: usage(5),
        model: MODEL.to_string(),
    }
}

/// A response with optional text and tool calls `(id, name, input)`.
pub fn tools(say: &str, calls: &[(&str, &str, Value)]) -> Response {
    let mut blocks = Vec::new();
    if !say.is_empty() {
        blocks.push(Block::Text(say.to_string()));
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
        usage: usage(5),
        model: MODEL.to_string(),
    }
}

pub fn read(id: &str, path: &str) -> (&'static str, &'static str, Value) {
    (leak(id), "read", json!({ "path": path }))
}

pub fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    Text(String),
    Started(String),
    Finished {
        tool: String,
        summary: String,
        verdict: String,
    },
    Status(StatusLine),
    Context(String),
    Ask(AskView),
    Note(NoteKind, String),
    /// The loop's automatic compaction started (`true`) or ended.
    Compacting(bool),
}

/// Records everything; optionally cancels a token when the first tool finishes.
#[derive(Default)]
pub struct Recorder {
    pub seen: Mutex<Vec<Seen>>,
    pub cancel_on_finish: Mutex<Option<CancellationToken>>,
    /// The views `tool_finished` carried, in order.
    pub finished: Mutex<Vec<ToolCallView>>,
    /// Sensor commands as they started, in order.
    pub sensor_starts: Mutex<Vec<String>>,
    /// Sensor rows as they finished, in order.
    pub sensors: Mutex<Vec<govrun_agent::observer::SensorView>>,
    /// Cancelled when the first sensor command starts.
    pub cancel_on_sensor: Mutex<Option<CancellationToken>>,
    /// The limit-wait lines as they came (`None`: the wait ended).
    pub limit_lines: Mutex<Vec<Option<String>>>,
    /// Cancelled when the first limit wait starts.
    pub cancel_on_limit: Mutex<Option<CancellationToken>>,
    /// Subagents' limit waits: (name, waiting).
    pub child_waits: Mutex<Vec<(String, bool)>>,
    /// Stores this spend when the first limit wait starts.
    pub on_limit: Mutex<Option<(Arc<std::sync::atomic::AtomicU64>, u64)>>,
}

impl Recorder {
    pub fn all(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
    pub fn notes(&self, kind: NoteKind) -> Vec<String> {
        self.all()
            .into_iter()
            .filter_map(|s| match s {
                Seen::Note(k, t) if k == kind => Some(t),
                _ => None,
            })
            .collect()
    }
    pub fn asks(&self) -> Vec<AskView> {
        self.all()
            .into_iter()
            .filter_map(|s| match s {
                Seen::Ask(a) => Some(a),
                _ => None,
            })
            .collect()
    }
    fn add(&self, s: Seen) {
        self.seen.lock().unwrap().push(s);
    }
}

impl TurnObserver for Recorder {
    fn text_delta(&self, s: &str) {
        self.add(Seen::Text(s.to_string()));
    }
    fn tool_started(&self, call: &ToolCallView) {
        self.add(Seen::Started(call.tool.clone()));
    }
    fn tool_finished(&self, call: &ToolCallView, outcome_summary: &str, verdict: &str) {
        self.finished.lock().unwrap().push(call.clone());
        self.add(Seen::Finished {
            tool: call.tool.clone(),
            summary: outcome_summary.to_string(),
            verdict: verdict.to_string(),
        });
        if let Some(t) = self.cancel_on_finish.lock().unwrap().as_ref() {
            t.cancel();
        }
    }
    fn status(&self, line: StatusLine) {
        self.add(Seen::Status(line));
    }
    fn context_line(&self, line: &str) {
        self.add(Seen::Context(line.to_string()));
    }
    fn ask(&self, ask: AskView) {
        self.add(Seen::Ask(ask));
    }
    fn note(&self, kind: NoteKind, text: &str) {
        self.add(Seen::Note(kind, text.to_string()));
    }
    fn compacting(&self, on: bool) {
        self.add(Seen::Compacting(on));
    }
    fn sensor_started(&self, command: &str) {
        self.sensor_starts.lock().unwrap().push(command.to_string());
        if let Some(t) = self.cancel_on_sensor.lock().unwrap().as_ref() {
            t.cancel();
        }
    }
    fn sensor_finished(&self, view: &govrun_agent::observer::SensorView) {
        self.sensors.lock().unwrap().push(view.clone());
    }
    fn limit_wait(&self, line: Option<&str>) {
        self.limit_lines
            .lock()
            .unwrap()
            .push(line.map(str::to_string));
        if line.is_some()
            && let Some(t) = self.cancel_on_limit.lock().unwrap().as_ref()
        {
            t.cancel();
        }
        if line.is_some()
            && let Some((spend, v)) = self.on_limit.lock().unwrap().as_ref()
        {
            spend.store(*v, std::sync::atomic::Ordering::Relaxed);
        }
    }
    fn child_limit_wait(&self, child: &str, waiting: bool) {
        self.child_waits
            .lock()
            .unwrap()
            .push((child.to_string(), waiting));
    }
}

/// Everything a test needs to drive and inspect one agent.
pub struct Rig {
    pub dir: tempfile::TempDir,
    pub ws: PathBuf,
    pub provider: Arc<FakeProvider>,
    pub observer: Arc<Recorder>,
    pub audit: Arc<VecSink>,
    pub memory: Arc<InMemory>,
    pub spill: Arc<dyn SpillStore + Send + Sync>,
}

pub struct Setup {
    pub policy: Policy,
    pub mode: Mode,
    pub budget: Budget,
    pub cfg: Box<dyn Fn(&mut AgentConfig)>,
    pub spill: Option<Arc<dyn SpillStore + Send + Sync>>,
    /// Extra tools registered in the toolbox.
    pub tools: Vec<Arc<dyn Tool>>,
    pub summarizer: Option<Arc<dyn Summarizer + Send + Sync>>,
    /// The session's decision model routing, when the test sets one.
    pub decision: Option<govrun_govern::DecisionRouting>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            policy: Policy::default(),
            mode: Mode::Observe,
            budget: Budget::default(),
            cfg: Box::new(|_| {}),
            spill: None,
            tools: Vec::new(),
            summarizer: None,
            decision: None,
        }
    }
}

pub const SYSTEM: &str = "You are a careful coding agent working in one repository.";

pub fn ledger(budget: Budget) -> Ledger {
    let mut l = Ledger::new(budget, Heuristic);
    l.push(Layer::StablePrefix, EntryKind::System, SYSTEM, None);
    l
}

pub fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    (dir, ws)
}

/// How long a test waits for an ask before it fails.
pub const ASK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

impl Rig {
    /// The newest ask, waiting up to [`ASK_WAIT`] for one: a test that
    /// expects an ask fails with `what` instead of waiting forever.
    pub async fn next_ask(&self, what: &str) -> AskView {
        let deadline = std::time::Instant::now() + ASK_WAIT;
        loop {
            if let Some(a) = self.observer.asks().pop() {
                return a;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no ask within {} s: {what}",
                ASK_WAIT.as_secs()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// The `n`th ask of the run (from 1), waiting up to [`ASK_WAIT`] for
    /// it; fails the test with `what` when it never comes.
    pub async fn nth_ask(&self, n: usize, what: &str) -> AskView {
        let deadline = std::time::Instant::now() + ASK_WAIT;
        loop {
            let asks = self.observer.asks();
            if asks.len() >= n {
                return asks[n - 1].clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no ask {n} within {} s: {what}",
                ASK_WAIT.as_secs()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    pub fn new(script: Vec<Result<Response, ProviderError>>) -> Rig {
        let (dir, ws) = workspace();
        Rig {
            ws,
            dir,
            provider: FakeProvider::new(script),
            observer: Arc::new(Recorder::default()),
            audit: Arc::new(VecSink::default()),
            memory: Arc::new(InMemory::default()),
            spill: Arc::new(MemSpill::default()),
        }
    }

    pub fn file(&self, name: &str, body: &str) -> PathBuf {
        let p = self.ws.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.ws.join(name)).unwrap()
    }

    pub fn config(&self) -> AgentConfig {
        AgentConfig::new(&self.ws, MODEL)
    }

    pub fn deps(&self, s: &Setup) -> AgentDeps {
        let spill = s.spill.clone().unwrap_or_else(|| self.spill.clone());
        let audit: Box<dyn AuditSink> = Box::new(self.audit.clone());
        let gate = Gate::new(
            s.policy.clone(),
            s.mode,
            &self.ws,
            uuid::Uuid::new_v4(),
            audit,
        );
        let gate = match &s.decision {
            Some(r) => gate.with_decision(r.clone()),
            None => gate,
        };
        AgentDeps {
            provider: self.provider.clone(),
            toolbox: s.tools.iter().fold(
                Toolbox::new(
                    Limits::default(),
                    Fence::new(&self.ws).unwrap(),
                    spill.clone(),
                ),
                |tb, t| tb.with_tool(t.clone()),
            ),
            gate,
            ledger: ledger(s.budget),
            spill,
            memory: self.memory.clone(),
            summarizer: s
                .summarizer
                .clone()
                .unwrap_or_else(|| Arc::new(FakeSummarizer::default())),
            observer: self.observer.clone(),
        }
    }

    pub fn agent(&self, s: Setup) -> Agent {
        let mut cfg = self.config();
        (s.cfg)(&mut cfg);
        let deps = self.deps(&s);
        Agent::from_deps(cfg, deps).unwrap()
    }
}

/// The last user message of a request.
pub fn last_user_results(req: &Request) -> Vec<(String, String, bool)> {
    req.messages
        .last()
        .unwrap()
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((tool_use_id.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

pub fn policy(toml: &str) -> Policy {
    Policy::parse(toml).unwrap()
}

pub fn exists(p: &Path) -> bool {
    p.exists()
}

/// A tool that panics when run (for the panic path).
pub struct Boom;

#[async_trait::async_trait]
impl Tool for Boom {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "boom".into(),
            description: "panics".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: vec![fence.workspace().to_path_buf()],
            writes: false,
            network: None,
            shape: None,
            summary: "boom".into(),
        })
    }
    async fn run(&self, _call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        panic!("kaboom")
    }
}

/// A slow summarizer that reports each start on a channel before it blocks,
/// so a test knows the compaction ran without timing it.
pub struct Signalled {
    pub started: Mutex<std::sync::mpsc::Sender<()>>,
    pub pause: std::time::Duration,
}

impl Summarizer for Signalled {
    fn summarize(&self, entries: &[&Entry], prev: Option<&StructuredSummary>) -> StructuredSummary {
        let _ = self.started.lock().unwrap().send(());
        std::thread::sleep(self.pause);
        FakeSummarizer::default().summarize(entries, prev)
    }
}

/// A spill store that accepts writes and keeps nothing.
pub struct LostSpill;

impl SpillStore for LostSpill {
    fn put(&self, _call_id: &str, content: &str) -> SpillHandle {
        SpillHandle {
            key: govrun_context::spill::spill_key(content),
            bytes: content.len() as u64,
        }
    }
    fn get(&self, _h: &SpillHandle, _r: Option<std::ops::Range<usize>>) -> Option<String> {
        None
    }
}
