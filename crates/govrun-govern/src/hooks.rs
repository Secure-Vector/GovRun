//! Configured hooks: programs the gate runs around tool calls and tasks.
//!
//! A hook gets one JSON object on stdin (`event`, `task_id`, `cwd`,
//! `tool`, `input_summary`, and `command`, `paths`, `host` when the call
//! has them; every string redacted like the audit) and answers by its
//! exit code: 0 continue, 2 deny, 3 ask (the first line of stderr is the
//! reason or the question). Anything else, a timeout, or a program that
//! cannot start is a `hook error`: for `before_tool` it asks (a broken
//! hook never lets a call through silently), for every other event it
//! continues. A hook can only tighten: its `allow` does not exist, and
//! the gate combines its answer with the policy's by taking the stricter.
//! `after_tool` hooks may print up to [`AFTER_OUTPUT_MAX`] characters,
//! which reach the model fenced as untrusted text.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;

use govrun_app::Decision;
use govrun_core::VerdictKind;
use govrun_core::ext::{HookDef, HookEvent, Origin};
use govrun_core::secrets::redact;
use govrun_mcp::{BoxSpec, RunResult, run_once, run_until};
use govrun_tools::{Intent, ToolOutcome};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::GateHooks;
use crate::policy::{Match, hook_match};

/// The most an `after_tool` hook may add to a result, in characters.
pub const AFTER_OUTPUT_MAX: usize = 2_000;
/// The time all `before_tool` hooks of one call share.
pub const BEFORE_BUDGET: Duration = Duration::from_secs(30);
/// The most of a reason or question kept from a hook's stderr.
const REASON_MAX: usize = 200;

/// One hook run, for the audit's `HookRan` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRun {
    pub name: String,
    pub event: HookEvent,
    pub outcome: String,
    pub ms: u64,
}

/// One hook as configured, with where it came from.
#[derive(Debug, Clone)]
pub struct HookEntry {
    pub def: HookDef,
    pub origin: Origin,
}

/// The last outcome of each hook, for `/hooks`.
pub type HookBoard = Arc<Mutex<BTreeMap<String, String>>>;

struct Loaded {
    def: HookDef,
    when: Option<Match>,
    /// A repository hook's hash as approved: re-checked before each run.
    approved: Option<String>,
}

/// What a hook's run means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAnswer {
    Continue,
    Deny(String),
    Ask(String),
    Error(String),
}

impl HookAnswer {
    /// The `outcome` text of the audit row.
    pub fn outcome(&self) -> String {
        match self {
            HookAnswer::Continue => "continue".into(),
            HookAnswer::Deny(r) => format!("deny · {r}"),
            HookAnswer::Ask(q) => format!("ask · {q}"),
            HookAnswer::Error(e) => format!("hook error · {e}"),
        }
    }
}

/// Maps a finished run to its answer (see the module notes).
pub fn answer(r: &RunResult) -> HookAnswer {
    let first = redact(
        r.stderr
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or(""),
    )
    .0
    .chars()
    .filter(|c| !c.is_control())
    .take(REASON_MAX)
    .collect::<String>();
    if r.timed_out {
        return HookAnswer::Error("timed out".into());
    }
    match r.code {
        Some(0) => HookAnswer::Continue,
        Some(2) => HookAnswer::Deny(if first.is_empty() {
            "no reason given".into()
        } else {
            first
        }),
        Some(3) => HookAnswer::Ask(if first.is_empty() {
            "a hook asks".into()
        } else {
            first
        }),
        Some(c) => HookAnswer::Error(format!("exit {c}")),
        None => HookAnswer::Error("killed".into()),
    }
}

/// The hooks the gate runs, replacing [`crate::NoHooks`] when any exist.
pub struct ConfiguredHooks {
    hooks: Vec<Loaded>,
    task_id: Uuid,
    cwd: PathBuf,
    runs: Mutex<Vec<HookRun>>,
    board: HookBoard,
    /// Set when the task is stopped: a running hook is killed.
    stop: AtomicBool,
}

impl ConfiguredHooks {
    /// The active hooks of `entries` (the user's, and the repository's
    /// that are approved); a hook whose match does not parse is left out
    /// and named in the returned problems.
    pub fn new(
        entries: Vec<HookEntry>,
        task_id: Uuid,
        cwd: &Path,
    ) -> (ConfiguredHooks, Vec<String>) {
        let mut problems = Vec::new();
        let mut hooks = Vec::new();
        let board: HookBoard = Arc::new(Mutex::new(BTreeMap::new()));
        for e in entries {
            if !e.origin.active() {
                lock(&board).insert(e.def.name.clone(), "not approved".into());
                continue;
            }
            let approved = (e.origin == Origin::RepoApproved)
                .then(|| govrun_core::ext::hook_hash(&e.def, cwd));
            match hook_match(&e.def.when) {
                Ok(when) => hooks.push(Loaded {
                    def: e.def,
                    when,
                    approved,
                }),
                Err(err) => problems.push(format!("hook `{}`: {err}", e.def.name)),
            }
        }
        (
            ConfiguredHooks {
                hooks,
                task_id,
                cwd: cwd.to_path_buf(),
                runs: Mutex::new(Vec::new()),
                board,
                stop: AtomicBool::new(false),
            },
            problems,
        )
    }

    /// The last outcome per hook, shared with the screen.
    pub fn board(&self) -> HookBoard {
        self.board.clone()
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    fn rel(&self, p: &Path) -> String {
        let r = p.strip_prefix(&self.cwd).unwrap_or(p);
        r.to_string_lossy().replace('\\', "/")
    }

    fn payload(&self, event: HookEvent, intent: Option<&Intent>, input: &Value) -> Value {
        let mut v = json!({
            "event": event.name(),
            "task_id": self.task_id.to_string(),
            "cwd": self.cwd.display().to_string(),
            "tool": intent.map(|i| i.kind.name()).unwrap_or(""),
            "input_summary": intent.map(|i| redact(&i.summary).0).unwrap_or_default(),
        });
        if let Some(c) = input.get("command").and_then(Value::as_str) {
            v["command"] = Value::String(redact(c).0);
        }
        if let Some(i) = intent {
            if !i.paths.is_empty() {
                v["paths"] = json!(
                    i.paths
                        .iter()
                        .map(|p| redact(&p.display().to_string()).0)
                        .collect::<Vec<_>>()
                );
            }
            if let Some(h) = &i.network {
                v["host"] = Value::String(h.clone());
            }
        }
        v
    }

    fn applies(&self, h: &Loaded, event: HookEvent, intent: Option<&Intent>) -> bool {
        if h.def.event != event {
            return false;
        }
        match (&h.when, intent) {
            (None, _) => true,
            (Some(m), Some(i)) => {
                let rel: Vec<String> = i.paths.iter().map(|p| self.rel(p)).collect();
                m.matches(i, &rel)
            }
            (Some(_), None) => false,
        }
    }

    /// Runs one hook and records it; the answer and the stdout.
    fn run(
        &self,
        h: &Loaded,
        event: HookEvent,
        payload: &Value,
        left: Duration,
    ) -> (HookAnswer, String) {
        let spec = BoxSpec {
            argv: &h.def.command,
            env: &h.def.env,
            cwd: &self.cwd,
        };
        let body = payload.to_string();
        let timeout = Duration::from_millis(h.def.timeout_ms()).min(left);
        let changed = h
            .approved
            .as_ref()
            .is_some_and(|a| *a != govrun_core::ext::hook_hash(&h.def, &self.cwd));
        let (answer, stdout, ms) = if changed {
            (
                HookAnswer::Error("changed since it was approved · govrun hook approve".into()),
                String::new(),
                0,
            )
        } else if timeout.is_zero() || self.stop.load(Ordering::Relaxed) {
            (HookAnswer::Error("no time left".into()), String::new(), 0)
        } else {
            match run_until(&spec, body.as_bytes(), timeout, Some(&self.stop)) {
                Ok(r) => (answer(&r), r.stdout.clone(), r.elapsed.as_millis() as u64),
                Err(e) => (
                    HookAnswer::Error(format!("cannot start: {}", e.kind())),
                    String::new(),
                    0,
                ),
            }
        };
        let outcome = answer.outcome();
        lock(&self.board).insert(h.def.name.clone(), outcome.clone());
        lock(&self.runs).push(HookRun {
            name: h.def.name.clone(),
            event,
            outcome,
            ms,
        });
        (answer, stdout)
    }

    /// Runs every hook for `event` (task and ask events); their answers
    /// change nothing.
    fn notify(&self, event: HookEvent, intent: Option<&Intent>) {
        let payload = self.payload(event, intent, &Value::Null);
        for h in self.hooks.iter().filter(|h| self.applies(h, event, intent)) {
            self.run(h, event, &payload, BEFORE_BUDGET);
        }
    }
}

impl GateHooks for ConfiguredHooks {
    fn has_before(&self) -> bool {
        self.hooks
            .iter()
            .any(|h| h.def.event == HookEvent::BeforeTool)
    }

    fn before_input(&self, intent: &Intent, input: &Value) -> Option<Decision> {
        let payload = self.payload(HookEvent::BeforeTool, Some(intent), input);
        self.stop.store(false, Ordering::Relaxed);
        // Every hook of this call shares one budget.
        let until = Instant::now() + BEFORE_BUDGET;
        let mut ask: Option<String> = None;
        for h in self
            .hooks
            .iter()
            .filter(|h| self.applies(h, HookEvent::BeforeTool, Some(intent)))
        {
            let left = until.saturating_duration_since(Instant::now());
            match self.run(h, HookEvent::BeforeTool, &payload, left).0 {
                HookAnswer::Continue => {}
                HookAnswer::Deny(r) => {
                    return Some(Decision {
                        verdict: VerdictKind::Deny,
                        reason: Some(format!("hook {}: {r}", h.def.name)),
                    });
                }
                HookAnswer::Ask(q) => {
                    ask.get_or_insert(format!("hook {}: {q}", h.def.name));
                }
                // Fail closed to a question, never to a silent allow.
                HookAnswer::Error(e) => {
                    ask.get_or_insert(format!("hook {} failed ({e})", h.def.name));
                }
            }
        }
        ask.map(|r| Decision {
            verdict: VerdictKind::Ask,
            reason: Some(r),
        })
    }

    fn after_output(&self, intent: &Intent, _outcome: &ToolOutcome) -> Option<String> {
        let payload = self.payload(HookEvent::AfterTool, Some(intent), &Value::Null);
        let mut out = String::new();
        for h in self
            .hooks
            .iter()
            .filter(|h| self.applies(h, HookEvent::AfterTool, Some(intent)))
        {
            let (a, stdout) = self.run(h, HookEvent::AfterTool, &payload, BEFORE_BUDGET);
            if a == HookAnswer::Continue && !stdout.trim().is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(stdout.trim_end());
            }
        }
        if out.is_empty() {
            return None;
        }
        let clipped: String = redact(&out).0.chars().take(AFTER_OUTPUT_MAX).collect();
        Some(clipped)
    }

    fn on_event(&self, event: HookEvent, intent: Option<&Intent>) {
        self.notify(event, intent);
    }

    fn interrupt(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn take_runs(&self) -> Vec<HookRun> {
        std::mem::take(&mut *lock(&self.runs))
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `def` once with a sample `before_tool` payload (for `govrun hook
/// test`): the answer, the time it took and its stdout.
pub fn test_run(def: &HookDef, cwd: &Path) -> (HookAnswer, u64, String) {
    let payload = json!({
        "event": def.event.name(),
        "task_id": Uuid::nil().to_string(),
        "cwd": cwd.display().to_string(),
        "tool": "bash",
        "input_summary": "bash · echo hello",
        "command": "echo hello",
    });
    let spec = BoxSpec {
        argv: &def.command,
        env: &def.env,
        cwd,
    };
    match run_once(
        &spec,
        payload.to_string().as_bytes(),
        Duration::from_millis(def.timeout_ms()),
    ) {
        Ok(r) => (answer(&r), r.elapsed.as_millis() as u64, r.stdout),
        Err(e) => (
            HookAnswer::Error(format!("cannot start: {}", e.kind())),
            0,
            String::new(),
        ),
    }
}
