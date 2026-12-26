//! `govrun bench`: the token benchmark (a hidden developer command).
//!
//! Runs the ten tasks under `bench/tasks/` against copies of their fixture
//! repositories with the harness's context features switched off
//! (`baseline`), on without guides (`ledger`), and fully on (`full`), and
//! records per task and configuration: pass, turns, tool calls, request
//! tokens, cache reads and writes, cost and wall time. It measures our own
//! harness against its own baseline; it makes no claim about any other tool.
//!
//! The benchmark calls a real model only when the user runs it with a key;
//! the tests drive it with a scripted provider.
//!
//! `--approach` picks the arm every attempt runs (see
//! [`govrun_agent::approach`]) and `--retry N` runs a task again, fresh, up
//! to N times while its check fails. Rows carry the model, approach,
//! attempt and retry count; the report groups them by model and approach.
//! A task marked `held_out` never enters the learning record or the
//! lessons history. Nothing here picks an approach on its own.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Proc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use govrun_agent::approach::Approach;
use govrun_agent::{Agent, NullObserver};
use govrun_context::EntryKind;
use govrun_native::wiring::{self, BuildInput, ProviderFactory};
use govrun_provider::{ModelInfo, Provider, ProviderError, Request, Response, StreamSink, Usage};
use govrun_tools::{Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolOutcome};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// The model the benchmark uses when `--model` is not given.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5";

// ---------------------------------------------------------------- tasks

/// One benchmark task (`bench/tasks/<name>.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    pub name: String,
    /// Folder under `bench/fixtures/`.
    pub fixture: String,
    /// The first message, the same text on every run.
    pub prompt: String,
    /// A shell command run in the workspace; exit 0 means done.
    pub check: String,
    pub max_turns: u32,
    pub expected_files: Vec<String>,
    /// Held out: measured, never learned from. Its runs never
    /// enter the learning record or the lessons history.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_out: bool,
}

/// A single path component with no separators and no `.`/`..`.
fn plain_component(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\', ':']) && !s.starts_with('.')
}

/// Every task under `dir`, sorted by name.
pub fn load_tasks(dir: &Path) -> Result<Vec<TaskSpec>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "toml") {
            let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            let t: TaskSpec = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
            for (field, v) in [("name", &t.name), ("fixture", &t.fixture)] {
                if !plain_component(v) {
                    return Err(format!(
                        "{}: {field} must be one plain name, not a path",
                        p.display()
                    ));
                }
            }
            if t.max_turns == 0 || t.prompt.trim().is_empty() || t.check.trim().is_empty() {
                return Err(format!(
                    "{}: prompt, check and max_turns are required",
                    p.display()
                ));
            }
            out.push(t);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The named tasks, in the order given; every name must exist.
pub fn select_tasks(all: &[TaskSpec], names: Option<&str>) -> Result<Vec<TaskSpec>, String> {
    let Some(names) = names else {
        return Ok(all.to_vec());
    };
    names
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| {
            all.iter()
                .find(|t| t.name == n)
                .cloned()
                .ok_or_else(|| format!("unknown task `{n}`"))
        })
        .collect()
}

// ---------------------------------------------------------------- configs

/// Which context features a run has on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BenchConfig {
    /// Everything off: no strategist, no demotion or compaction, no notes,
    /// no prompt caching, JSON tool results, no brief, repo map or sensors.
    Baseline,
    /// The context features on (strategist, demotion, compaction, notes,
    /// TOON results, prompt caching), without the brief, repo map or sensors.
    Ledger,
    /// `ledger` plus the brief, the repository map, guides and sensors.
    Full,
}

impl BenchConfig {
    pub const ALL: [BenchConfig; 3] = [Self::Baseline, Self::Ledger, Self::Full];

    pub fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Ledger => "ledger",
            Self::Full => "full",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "baseline" => Ok(Self::Baseline),
            "ledger" => Ok(Self::Ledger),
            "full" => Ok(Self::Full),
            other => Err(format!(
                "unknown config `{other}`: use baseline, ledger or full"
            )),
        }
    }

    /// `a,b` (or none: all three).
    pub fn parse_list(s: Option<&str>) -> Result<Vec<Self>, String> {
        let Some(s) = s else {
            return Ok(Self::ALL.to_vec());
        };
        let mut out = Vec::new();
        for part in s.split(',').filter(|p| !p.trim().is_empty()) {
            let c = Self::parse(part)?;
            if !out.contains(&c) {
                out.push(c);
            }
        }
        if out.is_empty() {
            return Err("no config named".into());
        }
        Ok(out)
    }

    fn features(self, provider: &str) -> Features {
        let on = self != Self::Baseline;
        Features {
            name: self.name().to_string(),
            provider: provider.to_string(),
            strategist: if on { "auto" } else { "off" }.to_string(),
            compaction: on,
            toon_results: on,
            prompt_caching: on,
            brief_and_guides: self == Self::Full,
            sensors_and_repo_map: self == Self::Full,
        }
    }
}

/// Refuses a configuration list the provider cannot honour: the baseline
/// turns prompt caching off by stripping cache marks, which only works where
/// caching is opt-in (Anthropic). OpenAI-style providers cache on their own,
/// so a baseline there would not be a baseline.
pub fn check_configs(configs: &[BenchConfig], provider: &str) -> Result<(), String> {
    if configs.contains(&BenchConfig::Baseline) && provider != "anthropic" {
        return Err(format!(
            "the baseline needs prompt caching off, which only an Anthropic model allows (`{provider}` caches on its own); use a claude-* model or --config ledger,full"
        ));
    }
    Ok(())
}

/// What a configuration switches, as recorded in the results file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Features {
    pub name: String,
    /// The provider id (`anthropic`, `openai`, `ollama`, ...).
    pub provider: String,
    /// `[context] strategy`.
    pub strategist: String,
    /// Demotion of seen results, soft-cap compaction and the note tool.
    pub compaction: bool,
    /// grep, glob and todo results as TOON (off: pretty JSON).
    pub toon_results: bool,
    pub prompt_caching: bool,
    pub brief_and_guides: bool,
    pub sensors_and_repo_map: bool,
}

// ---------------------------------------------------------------- metering

/// Every model call of a run, summed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Meter {
    requests: u32,
    usage: Usage,
    cost_micro: u64,
}

/// The row error of a run the spend or call cap ended, and of every run
/// skipped after it.
pub const BUDGET_ERROR: &str = "budget";

/// What the caps do not see: the call that crosses a cap still completes
/// (so the run can pass it by that one call), and provider retries and
/// calls that fail mid-stream are not counted.
pub const CAP_NOTE: &str = "the spend cap is checked before each call; retries and calls that fail mid-stream are not counted";

/// A cap on the whole bench run (`--max-cost`, `--max-calls`): the spend
/// and the provider requests of every task so far, against the caps.
#[derive(Debug, Default)]
pub struct SpendCap {
    pub max_cost_micro: Option<u64>,
    pub max_calls: Option<u32>,
    spent: Mutex<(u64, u32)>,
    /// Set when the agent stopped a turn because its next call could pass
    /// what is left: the cap is spent for every later run.
    exhausted: std::sync::atomic::AtomicBool,
}

impl SpendCap {
    /// `None` when neither cap is set.
    pub fn new(max_cost_micro: Option<u64>, max_calls: Option<u32>) -> Option<Arc<SpendCap>> {
        (max_cost_micro.is_some() || max_calls.is_some()).then(|| {
            Arc::new(SpendCap {
                max_cost_micro,
                max_calls,
                spent: Mutex::new((0, 0)),
                exhausted: std::sync::atomic::AtomicBool::new(false),
            })
        })
    }

    fn spent(&self) -> (u64, u32) {
        *self.spent.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, cost_micro: u64) {
        let mut s = self.spent.lock().unwrap_or_else(|e| e.into_inner());
        s.0 = s.0.saturating_add(cost_micro);
        s.1 = s.1.saturating_add(1);
    }

    /// True once the run's spend or its requests reached a cap.
    pub fn reached(&self) -> bool {
        let (cost, calls) = self.spent();
        self.exhausted.load(std::sync::atomic::Ordering::Relaxed)
            || self.max_cost_micro.is_some_and(|m| cost >= m)
            || self.max_calls.is_some_and(|m| calls >= m)
    }

    /// What is left of the spend cap, for the agent's own budget stop.
    /// The agent would not send its next call within what is left.
    fn exhaust(&self) {
        self.exhausted
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn cost_left(&self) -> Option<u64> {
        self.max_cost_micro
            .map(|m| m.saturating_sub(self.spent().0))
    }

    /// `stopped at the spend cap $0.05 after 3 runs` (or `the call cap
    /// 40`), for the report, with what the cap does not see.
    pub fn stop_line(&self, ran: usize) -> String {
        let (cost, _) = self.spent();
        let which = match self.max_cost_micro {
            Some(m) if cost >= m || self.exhausted.load(std::sync::atomic::Ordering::Relaxed) => {
                format!("the spend cap {}", govrun_core::money::usd_exact(m))
            }
            _ => format!("the call cap {}", self.max_calls.unwrap_or(0)),
        };
        let noun = if ran == 1 { "run" } else { "runs" };
        format!("stopped at {which} after {ran} {noun} ({CAP_NOTE})")
    }
}

/// Wraps the real provider: counts usage and cost, strips cache marks
/// when caching is off, and refuses a request once the run's cap is
/// reached.
struct Metered {
    inner: Arc<dyn Provider>,
    caching: bool,
    meter: Arc<Mutex<Meter>>,
    cap: Option<Arc<SpendCap>>,
}

#[async_trait]
impl Provider for Metered {
    fn model(&self) -> &ModelInfo {
        self.inner.model()
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        if self.cap.as_ref().is_some_and(|c| c.reached()) {
            return Err(ProviderError::BadRequest(format!(
                "{BUDGET_ERROR}: the bench cap was reached"
            )));
        }
        let resp = if self.caching {
            self.inner.complete(req, sink).await?
        } else {
            let mut plain = req.clone();
            for s in &mut plain.system {
                s.cache = false;
            }
            for t in &mut plain.tools {
                t.cache = false;
            }
            self.inner.complete(&plain, sink).await?
        };
        let cost = resp.usage.cost(self.inner.model()).total();
        let mut m = self.meter.lock().unwrap_or_else(|e| e.into_inner());
        m.requests += 1;
        m.usage.input += resp.usage.input;
        m.usage.output += resp.usage.output;
        m.usage.cache_read += resp.usage.cache_read;
        m.usage.cache_write += resp.usage.cache_write;
        m.cost_micro += cost;
        if let Some(cap) = &self.cap {
            cap.add(cost);
        }
        Ok(resp)
    }
}

/// A structured tool whose TOON result is re-emitted as pretty JSON, for
/// the baseline (what a JSON-emitting harness would send).
struct JsonResults(Arc<dyn Tool>);

/// `text` as pretty JSON when it is a TOON object or array; else unchanged.
pub fn toon_to_json(text: &str) -> String {
    match govrun_toon::decode(text.trim_end()) {
        Ok(v) if v.is_object() || v.is_array() => {
            let mut s = serde_json::to_string_pretty(&v).unwrap_or_else(|_| text.to_string());
            s.push('\n');
            s
        }
        _ => text.to_string(),
    }
}

#[async_trait]
impl Tool for JsonResults {
    fn spec(&self) -> govrun_provider::ToolSpec {
        self.0.spec()
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        self.0.intent(call, fence)
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let mut out = self.0.run(call, cx).await?;
        out.text = toon_to_json(&out.text);
        out.bytes = out.text.len();
        Ok(out)
    }
}

fn json_tools(limits: &Limits) -> Vec<Arc<dyn Tool>> {
    use govrun_tools::tools::{glob::GlobTool, grep::GrepTool, todo::TodoTool};
    let l = Arc::new(limits.clone());
    vec![
        Arc::new(JsonResults(Arc::new(GrepTool::new(l.clone())))),
        Arc::new(JsonResults(Arc::new(GlobTool::new(l.clone())))),
        Arc::new(JsonResults(Arc::new(TodoTool::new(
            l,
            Arc::new(Mutex::new(Vec::new())),
        )))),
    ]
}

// ---------------------------------------------------------------- results

/// One task × config × run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRow {
    pub task: String,
    pub config: BenchConfig,
    pub run: u32,
    pub passed: bool,
    pub turns: u32,
    pub tool_calls: u32,
    pub requests: u32,
    /// Prompt tokens the provider processed: uncached input plus cache
    /// reads and writes.
    pub request_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_micro_usd: u64,
    pub wall_ms: u64,
    pub compactions: u32,
    pub spills: u32,
    pub sensor_corrections: u32,
    /// Why the run stopped early, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The check itself could not run (no shell, or a command it needs is
    /// missing): the row measures nothing.
    #[serde(default)]
    pub check_unavailable: bool,
    /// Calls a verdict denied (would block, in the bench's observe mode),
    /// from the run's audit events. Absent in older results.
    #[serde(default)]
    pub blocked: u32,
    /// Calls that exited non-zero or returned an error.
    #[serde(default)]
    pub failed_calls: u32,
    /// Asks the user answered `deny`.
    #[serde(default)]
    pub denied_asks: u32,
    /// Lessons the run started with (its `LessonsApplied`), 0 when none.
    #[serde(default)]
    pub lessons: u32,
    /// The run shared history with the task's earlier runs (`--lessons
    /// on`, or the second half of `both`).
    #[serde(default)]
    pub lessons_on: bool,
    /// The model: a key of every row.
    #[serde(default)]
    pub model: String,
    /// The arm the attempt ran (`plain` in older results).
    #[serde(default = "plain_id")]
    pub approach: String,
    /// 1-based; `--retry` adds attempts while the check fails.
    #[serde(default = "one")]
    pub attempt: u32,
    /// The `--retry` the run allowed.
    #[serde(default)]
    pub retries: u32,
    /// Tool calls whose arguments did not validate as sent.
    #[serde(default)]
    pub format_failures: u32,
    /// Of those, the ones the repair saved.
    #[serde(default)]
    pub repairs: u32,
    /// Mid-task checks the arm ran.
    #[serde(default)]
    pub mid_checks: u32,
    /// The task is held out of the learning record.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_out: bool,
}

fn plain_id() -> String {
    Approach::Plain.id().to_string()
}

fn one() -> u32 {
    1
}

/// `--lessons off|on|both`: runs fresh as before, runs of a task sharing
/// their history so each starts with the lessons of the ones before, or
/// the matrix once each way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonsMode {
    #[default]
    Off,
    On,
    Both,
}

impl LessonsMode {
    pub fn parse(s: &str) -> Result<LessonsMode, String> {
        match s.trim() {
            "off" => Ok(LessonsMode::Off),
            "on" => Ok(LessonsMode::On),
            "both" => Ok(LessonsMode::Both),
            other => Err(format!("--lessons {other}: give off, on or both")),
        }
    }

    /// The passes to run, lessons off first: `[false]`, `[true]` or both.
    pub fn passes(self) -> &'static [bool] {
        match self {
            LessonsMode::Off => &[false],
            LessonsMode::On => &[true],
            LessonsMode::Both => &[false, true],
        }
    }
}

/// A results file (`bench/results/<date>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Results {
    pub model: String,
    pub date: String,
    pub runs: u32,
    pub configs: Vec<Features>,
    pub rows: Vec<RunRow>,
    pub summary: String,
}

/// `new` against `old` in words: `40% fewer`, `10% more`, or `n/a` when
/// there is nothing to compare with.
fn pct_change(new: u64, old: u64, less: &str, more: &str) -> String {
    if old == 0 {
        return "n/a".to_string();
    }
    let p = 100.0 * (1.0 - new as f64 / old as f64);
    if p >= 0.0 {
        format!("{p:.0}% {less}")
    } else {
        format!("{:.0}% {more}", -p)
    }
}

/// True for a run the cap ended or skipped: it measures nothing.
fn capped(r: &RunRow) -> bool {
    r.error.as_deref() == Some(BUDGET_ERROR)
}

impl Results {
    /// With `--lessons both`, the headline and the per-task table read the
    /// lessons-off rows only (the runs as before); the lessons-on rows are
    /// compared in their own section. Otherwise every row.
    fn primary(&self) -> Option<Results> {
        let mixed =
            self.rows.iter().any(|r| r.lessons_on) && self.rows.iter().any(|r| !r.lessons_on);
        mixed.then(|| Results {
            rows: self
                .rows
                .iter()
                .filter(|r| !r.lessons_on)
                .cloned()
                .collect(),
            ..self.clone()
        })
    }

    /// "Lessons on vs off": one row per run index, summed over the tasks
    /// and configurations, so a trend across runs shows. When both passes
    /// ran, only tasks measured in both are compared; a pass the cap
    /// stopped is said so. Empty when no run had lessons on.
    pub fn lessons_section(&self) -> String {
        if !self.rows.iter().any(|r| r.lessons_on) {
            return String::new();
        }
        let measured = |on: bool| -> Vec<String> {
            let mut t: Vec<String> = Vec::new();
            for r in self
                .rows
                .iter()
                .filter(|r| r.lessons_on == on && !capped(r))
            {
                if !t.contains(&r.task) {
                    t.push(r.task.clone());
                }
            }
            t
        };
        let both = self.rows.iter().any(|r| !r.lessons_on);
        let (off_tasks, on_tasks) = (measured(false), measured(true));
        let keep: Vec<String> = if both {
            off_tasks
                .iter()
                .filter(|t| on_tasks.contains(t))
                .cloned()
                .collect()
        } else {
            on_tasks
        };
        let mut s = String::from("\n## Lessons on vs off\n\n");
        s.push_str("Each run of a task with lessons on starts with the lessons its earlier runs left (blocked, failed, refused and stopped calls). Off runs start fresh. Sums over tasks and configurations per run index; `–` where that side did not run.\n\n");
        if self.stopped_at_cap() {
            let all = self.tasks().len();
            let _ = writeln!(
                s,
                "The cap stopped a pass: only tasks measured in {} are compared ({} of {all}).\n",
                if both { "both passes" } else { "full" },
                keep.len()
            );
        }
        s.push_str("| run | pass off | pass on | blocked off | blocked on | failed calls off | failed calls on | cost off | cost on | wall off | wall on | lessons on |\n");
        s.push_str("|---:|:---:|:---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        let max_run = self.rows.iter().map(|r| r.run).max().unwrap_or(0);
        for run in 1..=max_run {
            let side = |on: bool| -> Option<Vec<&RunRow>> {
                let rows: Vec<&RunRow> = self
                    .rows
                    .iter()
                    .filter(|r| {
                        r.run == run && r.lessons_on == on && !capped(r) && keep.contains(&r.task)
                    })
                    .collect();
                (!rows.is_empty()).then_some(rows)
            };
            let (off, on) = (side(false), side(true));
            let cell = |rows: &Option<Vec<&RunRow>>, f: &dyn Fn(&[&RunRow]) -> String| {
                rows.as_deref().map_or("–".to_string(), f)
            };
            let pass =
                |r: &[&RunRow]| format!("{}/{}", r.iter().filter(|x| x.passed).count(), r.len());
            let blocked = |r: &[&RunRow]| r.iter().map(|x| x.blocked).sum::<u32>().to_string();
            let failed = |r: &[&RunRow]| r.iter().map(|x| x.failed_calls).sum::<u32>().to_string();
            let cost = |r: &[&RunRow]| {
                format!(
                    "${:.4}",
                    r.iter().map(|x| x.cost_micro_usd).sum::<u64>() as f64 / 1e6
                )
            };
            let wall = |r: &[&RunRow]| {
                format!(
                    "{:.1}s",
                    r.iter().map(|x| x.wall_ms).sum::<u64>() as f64 / 1e3
                )
            };
            let lessons = |r: &[&RunRow]| r.iter().map(|x| x.lessons).sum::<u32>().to_string();
            let _ = writeln!(
                s,
                "| {run} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                cell(&off, &pass),
                cell(&on, &pass),
                cell(&off, &blocked),
                cell(&on, &blocked),
                cell(&off, &failed),
                cell(&on, &failed),
                cell(&off, &cost),
                cell(&on, &cost),
                cell(&off, &wall),
                cell(&on, &wall),
                cell(&on, &lessons),
            );
        }
        s
    }

    /// True when the spend or call cap stopped the run.
    pub fn stopped_at_cap(&self) -> bool {
        self.rows.iter().any(capped)
    }

    /// Passed runs and all runs of a configuration; runs the cap ended or
    /// skipped are left out.
    fn passes(&self, c: BenchConfig) -> (usize, usize) {
        let rows = self.rows.iter().filter(|r| r.config == c && !capped(r));
        let all: Vec<&RunRow> = rows.collect();
        (all.iter().filter(|r| r.passed).count(), all.len())
    }

    /// Token and cost totals of `c` over `tasks` only.
    fn totals_over(&self, c: BenchConfig, tasks: &[String]) -> (u64, u64) {
        let rows = self
            .rows
            .iter()
            .filter(|r| r.config == c && tasks.contains(&r.task));
        rows.fold((0, 0), |(t, k), r| {
            (t + r.request_tokens, k + r.cost_micro_usd)
        })
    }

    /// Tasks where every run of both configurations passed without an
    /// error: only these are comparable.
    fn comparable(&self, a: BenchConfig, b: BenchConfig) -> Vec<String> {
        self.tasks()
            .into_iter()
            .filter(|t| {
                let rows: Vec<&RunRow> = self
                    .rows
                    .iter()
                    .filter(|r| &r.task == t && (r.config == a || r.config == b))
                    .collect();
                rows.iter().any(|r| r.config == a)
                    && rows.iter().any(|r| r.config == b)
                    && rows.iter().all(|r| r.passed && r.error.is_none())
            })
            .collect()
    }

    fn tasks(&self) -> Vec<String> {
        let mut t: Vec<String> = Vec::new();
        for r in &self.rows {
            if !t.contains(&r.task) {
                t.push(r.task.clone());
            }
        }
        t
    }

    fn has(&self, c: BenchConfig) -> bool {
        self.rows.iter().any(|r| r.config == c && !capped(r))
    }

    /// True when any row, capped or not, is of `c`: the table's columns.
    fn listed(&self, c: BenchConfig) -> bool {
        self.rows.iter().any(|r| r.config == c)
    }

    /// The line the README can quote: the most-featured configuration run
    /// against the baseline.
    pub fn summary_line(&self) -> String {
        if let Some(p) = self.primary() {
            return p.summary_line();
        }
        // A run the cap stopped measured the configurations unevenly: no
        // saving is claimed from it.
        if self.stopped_at_cap() {
            return format!(
                "no comparison: stopped at the cap ({}, {})",
                self.model, self.date
            );
        }
        let best = [BenchConfig::Full, BenchConfig::Ledger]
            .into_iter()
            .find(|c| self.has(*c));
        let n = self.tasks().len();
        match best {
            Some(best) if self.has(BenchConfig::Baseline) => {
                let base = BenchConfig::Baseline;
                let kept = self.comparable(base, best);
                let (bt, bc) = self.totals_over(base, &kept);
                let (ft, fc) = self.totals_over(best, &kept);
                let (bp, brn) = self.passes(base);
                let (fp, frn) = self.passes(best);
                let excluded = n - kept.len();
                let note = if excluded > 0 {
                    format!(" ({excluded} tasks excluded: failed or errored runs)")
                } else {
                    String::new()
                };
                format!(
                    "{} request tokens across {} tasks ({} vs baseline, {}, {}; cost {}; passed {fp}/{frn} vs {bp}/{brn}){note}",
                    pct_change(ft, bt, "fewer", "more"),
                    kept.len(),
                    best.name(),
                    self.model,
                    self.date,
                    pct_change(fc, bc, "lower", "higher"),
                )
            }
            _ => format!(
                "{n} tasks on {} ({}): no baseline in this run, so no saving to report",
                self.model, self.date
            ),
        }
    }

    /// The Markdown report: per task the configurations side by side and
    /// the saving of the best one against the baseline.
    pub fn markdown(&self) -> String {
        let mut s = match self.primary() {
            Some(p) => p.markdown_table(),
            None => self.markdown_table(),
        };
        s.push_str(&self.lessons_section());
        s.push_str(&self.approach_section());
        s
    }

    /// "By model and approach": per model and arm, the
    /// attempts, how many passed, the tool-format failures and repairs,
    /// the mid-task checks, the cost and the cost per passing task. Counts
    /// only; runs the cap ended or skipped are left out.
    pub fn approach_section(&self) -> String {
        let mut keys: Vec<(String, String)> = Vec::new();
        for r in &self.rows {
            let model = if r.model.is_empty() {
                self.model.clone()
            } else {
                r.model.clone()
            };
            let k = (model, r.approach.clone());
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        let mut s = String::from("\n## By model and approach\n\n");
        s.push_str("One row per attempt; `--retry` adds attempts while the check fails. Format failures are tool calls whose arguments did not validate as sent; repairs are the ones the repair saved.\n\n");
        s.push_str("| model | approach | attempts | passed | retried tasks | format failures | repairs | mid-task checks | cost | cost per passing task |\n");
        s.push_str("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        for (model, approach) in keys {
            let rows: Vec<&RunRow> = self
                .rows
                .iter()
                .filter(|r| {
                    !capped(r)
                        && r.approach == approach
                        && (r.model == model || (r.model.is_empty() && self.model == model))
                })
                .collect();
            let passed = rows.iter().filter(|r| r.passed).count();
            let retried = rows.iter().filter(|r| r.attempt > 1).count();
            let cost: u64 = rows.iter().map(|r| r.cost_micro_usd).sum();
            let per = if passed == 0 {
                "–".to_string()
            } else {
                format!("${:.4}", cost as f64 / 1e6 / passed as f64)
            };
            let _ = writeln!(
                s,
                "| {model} | {approach} | {} | {passed} | {retried} | {} | {} | {} | ${:.4} | {per} |",
                rows.len(),
                rows.iter().map(|r| r.format_failures).sum::<u32>(),
                rows.iter().map(|r| r.repairs).sum::<u32>(),
                rows.iter().map(|r| r.mid_checks).sum::<u32>(),
                cost as f64 / 1e6,
            );
        }
        s
    }

    /// The per-task table and the configurations: [`Results::markdown`]
    /// without the lessons section.
    fn markdown_table(&self) -> String {
        let configs: Vec<BenchConfig> = BenchConfig::ALL
            .into_iter()
            .filter(|c| self.listed(*c))
            .collect();
        let mut s = String::new();
        let _ = writeln!(
            s,
            "# {} token benchmark, {}\n",
            govrun_tui::PRODUCT,
            self.date
        );
        let _ = writeln!(
            s,
            "Model `{}`, {} run(s) per task and configuration. Request tokens are the prompt tokens the provider processed (uncached input plus cache reads and writes), averaged over runs.\n",
            self.model, self.runs
        );
        let _ = writeln!(s, "**{}**\n", self.summary_line());
        // A run the cap stopped says so under the headline.
        for extra in self.summary.lines().skip(1) {
            let _ = writeln!(s, "{extra}\n");
        }
        let mut head = String::from("| task |");
        let mut rule = String::from("|---|");
        for c in &configs {
            let _ = write!(head, " {0} tokens | {0} cost | {0} pass |", c.name());
            rule.push_str("---:|---:|:---:|");
        }
        let baseline_and_best = self.listed(BenchConfig::Baseline) && configs.len() > 1;
        if baseline_and_best {
            head.push_str(" saving (tokens) | saving (cost) |");
            rule.push_str("---:|---:|");
        }
        let _ = writeln!(s, "{head}\n{rule}");
        let best = *configs.last().unwrap_or(&BenchConfig::Baseline);
        let comparable = self.comparable(BenchConfig::Baseline, best);
        for task in self.tasks() {
            let mut line = format!("| {task} |");
            let per = |c: BenchConfig| -> (u64, u64, usize, usize) {
                let rows: Vec<&RunRow> = self
                    .rows
                    .iter()
                    .filter(|r| r.task == task && r.config == c)
                    .collect();
                let n = rows.len().max(1) as u64;
                (
                    rows.iter().map(|r| r.request_tokens).sum::<u64>() / n,
                    rows.iter().map(|r| r.cost_micro_usd).sum::<u64>() / n,
                    rows.iter().filter(|r| r.passed).count(),
                    rows.len(),
                )
            };
            for c in &configs {
                let (t, cost, p, n) = per(*c);
                let _ = write!(line, " {t} | ${:.4} | {p}/{n} |", cost as f64 / 1e6);
            }
            if baseline_and_best && self.stopped_at_cap() {
                // The cap stopped the run: no saving is claimed anywhere.
                line.push_str(" – | – |");
            } else if baseline_and_best && !comparable.contains(&task) {
                // A failed or errored run: no saving to claim.
                line.push_str(" excluded | excluded |");
            } else if baseline_and_best {
                let (bt, bc, ..) = per(BenchConfig::Baseline);
                let (ft, fc, ..) = per(best);
                let _ = write!(
                    line,
                    " {} | {} |",
                    pct_change(ft, bt, "fewer", "more"),
                    pct_change(fc, bc, "lower", "higher")
                );
            }
            let _ = writeln!(s, "{line}");
        }
        s.push_str("\nConfigurations:\n\n");
        for f in &self.configs {
            let _ = writeln!(
                s,
                "- `{}` ({}): strategist {}, compaction {}, TOON results (grep/glob/todo) {}, prompt caching {}, brief and guides {}, sensors and repo map {}",
                f.name,
                f.provider,
                f.strategist,
                on(f.compaction),
                on(f.toon_results),
                on(f.prompt_caching),
                on(f.brief_and_guides),
                on(f.sensors_and_repo_map)
            );
        }
        s
    }
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

// ---------------------------------------------------------------- runner

/// Where a run happens: `<root>/ws` is the workspace, `<root>/target` the
/// cargo target dir (outside the workspace so no tool sees it).
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(task: &str, config: BenchConfig, run: u32) -> std::io::Result<Self> {
        Scratch::named(task, config, &run.to_string())
    }

    /// `tail` in place of the run number: runs sharing history use one
    /// path (`lessons`), so their audit records name the same workspace.
    fn named(task: &str, config: BenchConfig, tail: &str) -> std::io::Result<Self> {
        let root = std::env::temp_dir().join(format!(
            "govrun-bench-{}-{task}-{}-{tail}",
            std::process::id(),
            config.name()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ws"))?;
        Ok(Self { root })
    }

    fn ws(&self) -> PathBuf {
        self.root.join("ws")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Copies a fixture, leaving out the reference patch and build output.
fn copy_fixture(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let n = name.to_string_lossy();
        if matches!(
            n.as_ref(),
            "reference.patch" | "target" | "node_modules" | "__pycache__" | ".git"
        ) {
            continue;
        }
        let dst = to.join(&name);
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&dst)?;
            copy_fixture(&entry.path(), &dst)?;
        } else {
            std::fs::copy(entry.path(), &dst)?;
        }
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = Proc::new("git")
        .args([
            "-c",
            "user.email=bench@govrun.local",
            "-c",
            "user.name=bench",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Copies the fixture into a git repository, runs `govrun init`, drops the
/// brief unless the configuration uses it, and sets the window for a model
/// the catalog does not list.
fn prepare(
    fixture: &Path,
    ws: &Path,
    config: BenchConfig,
    window: Option<u32>,
) -> Result<(), String> {
    copy_fixture(fixture, ws).map_err(|e| format!("copy {}: {e}", fixture.display()))?;
    git(ws, &["init", "-q"])?;
    git(ws, &["add", "-A"])?;
    git(ws, &["commit", "-qm", "fixture"])?;
    super::init_in(ws).map_err(|e| format!("govrun init: {e}"))?;
    if config != BenchConfig::Full {
        let _ = std::fs::remove_file(ws.join(".govrun").join("brief.md"));
    }
    let policy = ws.join(".govrun").join("policy.toml");
    let text = std::fs::read_to_string(&policy).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("policy.toml: {e}"))?;
    if let Some(w) = window {
        doc["model"]["window"] = toml_edit::value(i64::from(w));
    }
    std::fs::write(&policy, doc.to_string()).map_err(|e| format!("policy.toml: {e}"))?;
    Ok(())
}

/// What running a check gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    Passed,
    /// Ran and failed; the last lines of its output.
    Failed(String),
    /// Could not run at all (no shell, or exit 126/127: a command the check
    /// needs is missing or not executable).
    Unavailable(String),
}

/// Runs a task's check in `ws` through `sh -c`.
pub fn check(ws: &Path, target: &Path, check: &str) -> CheckOutcome {
    let out = Proc::new("sh")
        .arg("-c")
        .arg(check)
        .current_dir(ws)
        .env("CARGO_TARGET_DIR", target)
        .output();
    match out {
        Ok(o) => {
            let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&o.stderr));
            let lines: Vec<&str> = text.lines().collect();
            let tail = lines[lines.len().saturating_sub(40)..].join("\n");
            match o.status.code() {
                Some(0) => CheckOutcome::Passed,
                Some(126 | 127) => CheckOutcome::Unavailable(tail),
                _ => CheckOutcome::Failed(tail),
            }
        }
        Err(e) => CheckOutcome::Unavailable(format!("could not start sh: {e}")),
    }
}

/// The message after a failed check: fixed wording, so runs compare.
fn follow_up(check: &str, tail: &str) -> String {
    format!("The check `{check}` still fails. The end of its output:\n\n{tail}\n\nFix it.")
}

/// A provider factory wrapping `inner` in the meter.
fn metered_factory(
    inner: ProviderFactory,
    caching: bool,
    meter: Arc<Mutex<Meter>>,
    cap: Option<Arc<SpendCap>>,
) -> ProviderFactory {
    Arc::new(move |info: &ModelInfo| {
        let p = inner(info)?;
        Ok(Arc::new(Metered {
            inner: p,
            caching,
            meter: meter.clone(),
            cap: cap.clone(),
        }) as Arc<dyn Provider>)
    })
}

/// What the runner needs besides the task.
#[derive(Clone)]
pub struct RunEnv {
    pub bench_dir: PathBuf,
    /// The provider id, recorded with each configuration.
    pub provider: String,
    pub model: String,
    /// The real (or scripted) provider for the model.
    pub providers: ProviderFactory,
    /// Context window to write into the policy (models not in the catalog,
    /// such as local Ollama models).
    pub window: Option<u32>,
    /// The whole run's spend and call cap, when one is set.
    pub cap: Option<Arc<SpendCap>>,
    /// The arm every attempt runs (`--approach`).
    pub approach: Approach,
    /// `--retry N`: more attempts while the check fails.
    pub retry: u32,
    /// The run's learning record (`<out>.record.jsonl`), when it keeps one.
    pub record: Option<PathBuf>,
    /// Held-out task names: asserted again before any record write.
    pub held_out: Vec<String>,
}

/// One task × config × run.
#[cfg(test)]
#[cfg_attr(windows, allow(dead_code))]
pub async fn run_one(env: &RunEnv, task: &TaskSpec, config: BenchConfig, run: u32) -> RunRow {
    run_attempt(env, task, config, run, None, 1).await
}

/// One task × config × run with `--retry`: attempt 1, then a fresh
/// attempt while the check fails, up to `env.retry` more, each its own
/// row. An error (the cap, a check that cannot run) ends the attempts.
pub async fn run_task(
    env: &RunEnv,
    task: &TaskSpec,
    config: BenchConfig,
    run: u32,
    history: Option<&Path>,
) -> Vec<RunRow> {
    let mut rows = Vec::new();
    for attempt in 1..=env.retry.saturating_add(1) {
        if attempt > 1 && env.cap.as_ref().is_some_and(|c| c.reached()) {
            break;
        }
        let row = run_attempt(env, task, config, run, history, attempt).await;
        let done = row.passed || row.error.is_some();
        if let Err(e) = record_row(env, task, &row) {
            eprintln!("learning record: {e}");
        }
        rows.push(row);
        if done {
            break;
        }
    }
    rows
}

/// Appends the attempt's row to the run's learning record, when it has
/// one. A held-out task never enters it: refused by task name.
pub fn record_row(env: &RunEnv, task: &TaskSpec, row: &RunRow) -> Result<(), String> {
    let Some(path) = &env.record else {
        return Ok(());
    };
    if task.held_out || env.held_out.contains(&task.name) || row.held_out {
        return Ok(());
    }
    let check = if row.passed {
        "passed"
    } else if row.check_unavailable || row.error.is_some() {
        "none"
    } else {
        "failed"
    };
    let r = govrun_learn::record::Row {
        at: chrono::Utc::now(),
        task_fingerprint: govrun_learn::record::fingerprint(&task.prompt),
        model: row.model.clone(),
        attempt: row.attempt,
        approach: row.approach.clone(),
        check: check.to_string(),
        exit: match check {
            "passed" => Some(0),
            "failed" => Some(1),
            _ => None,
        },
        rating: None,
        quiet: Vec::new(),
        cost_usd: row.cost_micro_usd as f64 / 1e6,
        turns: row.turns,
        stop: if row.passed {
            "met"
        } else if row.error.as_deref() == Some(BUDGET_ERROR) {
            "budget"
        } else if row.error.is_some() {
            "error"
        } else {
            "max-turns"
        }
        .to_string(),
        tools: row.tool_calls,
        source: "bench".to_string(),
        task: Some(task.name.clone()),
    };
    govrun_learn::record::append_file(path, &r).map_err(|e| format!("{}: {e}", path.display()))
}

/// One attempt of [`run_one`], with lessons on when `history` is given: the folder this
/// task and configuration's runs share (`sessions/` and `audit/`). The
/// scratch workspace's `.govrun/sessions` is seeded from it before the
/// run, the lessons hook reads it, and the run's session log and audit
/// events are added to it after.
async fn run_attempt(
    env: &RunEnv,
    task: &TaskSpec,
    config: BenchConfig,
    run: u32,
    history: Option<&Path>,
    attempt: u32,
) -> RunRow {
    let mut row = RunRow {
        task: task.name.clone(),
        config,
        run,
        passed: false,
        turns: 0,
        tool_calls: 0,
        requests: 0,
        request_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_micro_usd: 0,
        wall_ms: 0,
        compactions: 0,
        spills: 0,
        sensor_corrections: 0,
        error: None,
        check_unavailable: false,
        blocked: 0,
        failed_calls: 0,
        denied_asks: 0,
        lessons: 0,
        lessons_on: history.is_some(),
        model: env.model.clone(),
        approach: env.approach.id().to_string(),
        attempt,
        retries: env.retry,
        format_failures: 0,
        repairs: 0,
        mid_checks: 0,
        held_out: task.held_out,
    };
    let started = Instant::now();
    let meter = Arc::new(Mutex::new(Meter::default()));
    let sink = Arc::new(govrun_govern::VecSink::default());
    if let Err(e) = drive(env, task, config, &meter, &mut row, &sink, history).await {
        row.error = Some(e);
    }
    count_events(&sink.events(), &mut row);
    // The cap ended it before it passed: `errored: budget`.
    if !row.passed && env.cap.as_ref().is_some_and(|c| c.reached()) {
        row.error = Some(BUDGET_ERROR.to_string());
    }
    let m = *meter.lock().unwrap_or_else(|e| e.into_inner());
    row.requests = m.requests;
    row.input_tokens = u64::from(m.usage.input);
    row.output_tokens = u64::from(m.usage.output);
    row.cache_read_tokens = u64::from(m.usage.cache_read);
    row.cache_write_tokens = u64::from(m.usage.cache_write);
    row.request_tokens = row.input_tokens + row.cache_read_tokens + row.cache_write_tokens;
    row.cost_micro_usd = m.cost_micro;
    row.wall_ms = started.elapsed().as_millis() as u64;
    row
}

/// The row's governance counters from its audit events: denied calls
/// (not an interrupted ask), failed calls, refused asks, lessons applied.
fn count_events(events: &[govrun_core::Event], row: &mut RunRow) {
    use govrun_core::{EventKind, VerdictKind};
    for e in events {
        match &e.kind {
            EventKind::Verdict {
                verdict: VerdictKind::Deny,
                reason,
                rule,
                ..
            } if reason.as_deref() != Some(govrun_core::INTERRUPTED_REASON)
                && rule.as_deref() != Some("user") =>
            {
                row.blocked += 1;
            }
            EventKind::ToolCall {
                exit_code, error, ..
            } if exit_code.is_some_and(|c| c != 0)
                || error
                    .as_deref()
                    .is_some_and(|e| e != govrun_core::HELD_REVIEW) =>
            {
                // A call review held did not run: not a failure.
                row.failed_calls += 1;
            }
            EventKind::AskResolved { answer, .. } if answer == "deny" => row.denied_asks += 1,
            EventKind::LessonsApplied { count, .. } => row.lessons += count,
            EventKind::ToolCallRepair { repaired, .. } => {
                row.format_failures += 1;
                if *repaired {
                    row.repairs += 1;
                }
            }
            _ => {}
        }
    }
}

/// The largest session log the history copies.
const MAX_LOG_BYTES: u64 = 20 * 1024 * 1024;

/// Copies the session logs in `from` to `to`: regular files named
/// `*.jsonl` of at most [`MAX_LOG_BYTES`]; links and anything else are
/// skipped. A missing `from` copies nothing.
fn copy_logs(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let Ok(rd) = std::fs::read_dir(from) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if p.extension().is_some_and(|x| x == "jsonl")
            && meta.file_type().is_file()
            && meta.len() <= MAX_LOG_BYTES
            && let Some(name) = p.file_name()
        {
            std::fs::copy(&p, to.join(name)).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    Ok(())
}

/// The history's session logs, copied into the scratch workspace.
fn seed_history(history: &Path, ws: &Path) -> Result<(), String> {
    copy_logs(
        &history.join("sessions"),
        &ws.join(".govrun").join("sessions"),
    )
}

/// Adds this run to the history: its session log (and any other log the
/// workspace holds), and its audit events under a `TaskStarted` naming the
/// workspace, so the next run's lessons read it as this repository's.
fn save_history(
    history: &Path,
    ws: &Path,
    task_id: uuid::Uuid,
    model: &str,
    events: &[govrun_core::Event],
) -> Result<(), String> {
    copy_logs(
        &ws.join(".govrun").join("sessions"),
        &history.join("sessions"),
    )?;
    let audit = govrun_audit::LocalAudit::open(history.join("audit")).map_err(|e| e.to_string())?;
    let started = govrun_core::Event {
        prev: None,
        id: uuid::Uuid::new_v4(),
        task_id,
        at: events.first().map_or_else(chrono::Utc::now, |e| e.at),
        kind: govrun_core::EventKind::TaskStarted {
            engine: govrun_core::EngineId::Native,
            model: model.to_string(),
            cwd: ws.display().to_string(),
            pid: None,
            enforced: Some(false),
            rules: None,
            name: None,
            session: None,
            continues: None,
        },
    };
    for e in std::iter::once(&started).chain(events) {
        audit.append(e).map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn drive(
    env: &RunEnv,
    task: &TaskSpec,
    config: BenchConfig,
    meter: &Arc<Mutex<Meter>>,
    row: &mut RunRow,
    sink: &Arc<govrun_govern::VecSink>,
    history: Option<&Path>,
) -> Result<(), String> {
    let scratch = match history {
        Some(_) => Scratch::named(&task.name, config, "lessons"),
        None => Scratch::new(&task.name, config, row.run),
    }
    .map_err(|e| e.to_string())?;
    let task_id = uuid::Uuid::new_v4();
    let out = drive_in(
        env, task, config, meter, row, sink, history, &scratch, task_id,
    )
    .await;
    // A held-out task never enters the lessons history.
    if let Some(h) = history.filter(|_| !task.held_out && !env.held_out.contains(&task.name)) {
        let saved = save_history(h, &scratch.ws(), task_id, &env.model, &sink.events());
        if let (Ok(()), Err(e)) = (&out, saved) {
            return Err(format!("history: {e}"));
        }
    }
    out
}

/// The spend a bench agent's cap counts outside its own calls: the
/// summarizer's (and decision calls') this run. No team in the bench.
fn cap_outside_spend(
    summary_cost: Arc<std::sync::atomic::AtomicU64>,
) -> govrun_agent::OutsideSpend {
    govrun_agent::OutsideSpend {
        other: Arc::new(move || summary_cost.load(std::sync::atomic::Ordering::Relaxed)),
        children: Arc::new(|| 0),
        reserved: Arc::new(|| 0),
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive_in(
    env: &RunEnv,
    task: &TaskSpec,
    config: BenchConfig,
    meter: &Arc<Mutex<Meter>>,
    row: &mut RunRow,
    sink: &Arc<govrun_govern::VecSink>,
    history: Option<&Path>,
    scratch: &Scratch,
    task_id: uuid::Uuid,
) -> Result<(), String> {
    let ws = scratch.ws();
    let target = scratch.root.join("target");
    let fixture = env.bench_dir.join("fixtures").join(&task.fixture);
    prepare(&fixture, &ws, config, env.window)?;
    if let Some(h) = history {
        seed_history(h, &ws)?;
    }
    let features = config.features(&env.provider);

    let audit: Arc<dyn govrun_govern::AuditSink> = sink.clone();
    let input = BuildInput {
        workspace: ws.clone(),
        user_config: None,
        model: env.model.clone(),
        enforce: false,
        auto_approve: false,
        manual: false,
        user_auto: None,
        auto_fallback: false,
        child: false,
        task_id,
        audit,
        connection: govrun_app::Connection::NotConnected,
        link: None,
        observer: Arc::new(NullObserver),
        providers: metered_factory(
            env.providers.clone(),
            features.prompt_caching,
            meter.clone(),
            env.cap.clone(),
        ),
        cancel: Arc::new(Mutex::new(CancellationToken::new())),
        summary_timeout: wiring::SUMMARY_TIMEOUT,
        mode: Some(govrun_govern::Mode::Observe),
        summary_cost: None,
        team: wiring::TeamSetup::Off,
        permissions: Default::default(),
        // The bench measures; a usage limit fails its run as before.
        limit_wait: govrun_core::limits::LimitWait {
            enabled: false,
            ..Default::default()
        },
        // Observed: no ask pauses, so there is nothing for a decision
        // model to read.
        decision: govrun_govern::DecisionRouting::default(),
        goal: Default::default(),
        jobs: Default::default(),
        remember: None,
    };
    let built = wiring::build(input)?;
    let summary_cost = built.summary_cost.clone();
    let mut cfg = built.cfg;
    let mut deps = built.deps;
    cfg.max_turns = 0;
    // Observed and unattended: a behaviour rule's ask is noted, never a
    // pause nobody answers.
    cfg.behaviour_asks = false;
    // The run's spend cap through the agent's own budget stop: what is
    // left of it when this task starts.
    cfg.max_cost_micro_usd = env.cap.as_ref().and_then(|c| c.cost_left());
    cfg.context_strategies = features.compaction;
    cfg.sensors = features.sensors_and_repo_map;
    // The arm: repair, the enforced order and the mid-task
    // check, which is the task's own check.
    cfg.repair = env.approach.repair();
    cfg.approach = env.approach;
    cfg.approach_check = Some(task.check.clone());
    let policy_text =
        std::fs::read_to_string(ws.join(".govrun").join("policy.toml")).unwrap_or_default();
    // The strategist's `[context]` table: the workspace's for the on
    // configurations, `strategy = "off"` for the baseline.
    let context = if features.strategist == "off" {
        "[context]\nstrategy = \"off\"\n"
    } else {
        policy_text.as_str()
    };
    cfg.strategy = govrun_agent::strategy::strategy_policy_from_toml(context)?;
    if !features.toon_results {
        let limits = deps.toolbox.limits().clone();
        for t in json_tools(&limits) {
            deps.toolbox = deps.toolbox.with_tool(t);
        }
    }
    let mut agent = Agent::from_deps(cfg, deps).map_err(|e| e.to_string())?;
    // The summarizer's calls this run come off the cap's room too.
    agent.set_outside_spend(cap_outside_spend(summary_cost));
    if let Some(h) = history {
        let audit_dir = h.join("audit");
        agent.on_task_start_block(
            govrun_learn::LESSONS_SOURCE,
            Box::new(move |start: &govrun_agent::TaskStart| {
                govrun_native::lessons_block_from(
                    &start.workspace,
                    Some(&audit_dir),
                    chrono::Duration::days(govrun_learn::lessons::DEFAULT_SINCE_DAYS),
                    chrono::Utc::now(),
                )
            }),
        );
    }

    let mut prompt = task.prompt.clone();
    for _ in 0..task.max_turns {
        let report = agent
            .run_turn(&prompt, CancellationToken::new())
            .await
            .map_err(|e| e.to_string());
        row.turns += 1;
        let report = report?;
        row.tool_calls += report.tool_calls;
        // A budget stop is the cap: the agent's budget is what the cap
        // left, so its next call could have passed the cap.
        if let (govrun_agent::StopCause::Budget, Some(c)) = (report.stop, env.cap.as_ref()) {
            c.exhaust();
        }
        if env.cap.as_ref().is_some_and(|c| c.reached()) {
            // Checked once more below: a task that passed at the cap keeps
            // its pass.
            if check(&ws, &target, &task.check) == CheckOutcome::Passed {
                row.passed = true;
                break;
            }
            return Err(BUDGET_ERROR.to_string());
        }
        match check(&ws, &target, &task.check) {
            CheckOutcome::Passed => {
                row.passed = true;
                break;
            }
            CheckOutcome::Failed(tail) => prompt = follow_up(&task.check, &tail),
            CheckOutcome::Unavailable(why) => {
                row.check_unavailable = true;
                return Err(format!("check could not run: {why}"));
            }
        }
    }
    row.compactions = agent.compactions();
    row.mid_checks = agent.approach_counts().1;
    let ledger = agent.ledger();
    row.spills = ledger.spilled() as u32;
    row.sensor_corrections = ledger
        .entries()
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::SensorResult { .. }))
        .count() as u32;
    Ok(())
}

/// Runs every task × config × run, in that order.
#[cfg(test)]
#[cfg_attr(windows, allow(dead_code))]
pub async fn run_all(
    env: &RunEnv,
    tasks: &[TaskSpec],
    configs: &[BenchConfig],
    runs: u32,
    date: &str,
    progress: impl FnMut(&RunRow),
) -> Results {
    run_all_lessons(
        env,
        tasks,
        configs,
        runs,
        date,
        LessonsMode::Off,
        None,
        progress,
    )
    .await
}

/// [`run_all`] with `--lessons`: each pass of [`LessonsMode::passes`] runs
/// the whole matrix; in the lessons-on pass the runs of one task and
/// configuration share `<history>/<task>/<config>/`, emptied when the pass
/// starts, so run 1 starts fresh and each later run with what the earlier
/// ones left. `history` defaults to a folder under the system temp dir.
#[allow(clippy::too_many_arguments)]
pub async fn run_all_lessons(
    env: &RunEnv,
    tasks: &[TaskSpec],
    configs: &[BenchConfig],
    runs: u32,
    date: &str,
    lessons: LessonsMode,
    history: Option<&Path>,
    mut progress: impl FnMut(&RunRow),
) -> Results {
    let fallback =
        std::env::temp_dir().join(format!("govrun-bench-history-{}", std::process::id()));
    let history_root = history.unwrap_or(&fallback);
    let mut rows = Vec::new();
    let mut ran = 0usize;
    let mut stopped = false;
    for &on in lessons.passes() {
        for task in tasks {
            for &c in configs {
                let shared = history_root.join(&task.name).join(c.name());
                if on && under(&shared, history_root) {
                    let _ = std::fs::remove_dir_all(&shared);
                }
                for run in 1..=runs.max(1) {
                    // Past the cap: every remaining run is skipped with the
                    // same mark, and the report still gets written.
                    let got = if env.cap.as_ref().is_some_and(|cap| cap.reached()) {
                        stopped = true;
                        vec![RunRow {
                            lessons_on: on,
                            model: env.model.clone(),
                            approach: env.approach.id().to_string(),
                            retries: env.retry,
                            ..skipped_row(task, c, run)
                        }]
                    } else {
                        ran += 1;
                        run_task(env, task, c, run, on.then_some(shared.as_path())).await
                    };
                    for row in got {
                        stopped |= row.error.as_deref() == Some(BUDGET_ERROR);
                        progress(&row);
                        rows.push(row);
                    }
                }
            }
        }
    }
    let mut r = Results {
        model: env.model.clone(),
        date: date.to_string(),
        runs: runs.max(1),
        configs: configs.iter().map(|c| c.features(&env.provider)).collect(),
        rows,
        summary: String::new(),
    };
    r.summary = r.summary_line();
    if stopped && let Some(cap) = &env.cap {
        r.summary.push('\n');
        r.summary.push_str(&cap.stop_line(ran));
    }
    r
}

/// True when `path` lies strictly inside `root`, with no `..` in either:
/// the only folders the bench ever empties.
fn under(path: &Path, root: &Path) -> bool {
    use std::path::Component;
    let clean = |p: &Path| !p.components().any(|c| matches!(c, Component::ParentDir));
    clean(path) && clean(root) && path != root && path.starts_with(root)
}

/// A run the cap skipped: nothing ran, `errored: budget`.
fn skipped_row(task: &TaskSpec, config: BenchConfig, run: u32) -> RunRow {
    RunRow {
        task: task.name.clone(),
        config,
        run,
        passed: false,
        turns: 0,
        tool_calls: 0,
        requests: 0,
        request_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_micro_usd: 0,
        wall_ms: 0,
        compactions: 0,
        spills: 0,
        sensor_corrections: 0,
        error: Some(BUDGET_ERROR.to_string()),
        check_unavailable: false,
        blocked: 0,
        failed_calls: 0,
        denied_asks: 0,
        lessons: 0,
        lessons_on: false,
        model: String::new(),
        approach: plain_id(),
        attempt: 1,
        retries: 0,
        format_failures: 0,
        repairs: 0,
        mid_checks: 0,
        held_out: task.held_out,
    }
}

/// Model calls one task can make at most: per turn, one call per tool
/// call plus the final answer, the refit retry after a too-long prompt,
/// and the compaction summariser's call; over every turn.
pub fn worst_case_calls(task: &TaskSpec) -> u64 {
    let tools =
        u64::from(govrun_agent::AgentConfig::new(".", DEFAULT_MODEL).max_tool_calls_per_turn);
    let per_turn = tools + 1 + 1 + 1;
    u64::from(task.max_turns) * per_turn
}

/// `govrun bench --plan`: the task and configuration matrix with the worst
/// case of model calls, and the caps; no model is called. With
/// `--lessons`, `on` marks each row and `both` lists the matrix twice
/// (lessons off, then on) and doubles the worst case.
pub fn plan_lines(
    tasks: &[TaskSpec],
    configs: &[BenchConfig],
    runs: u32,
    model: &str,
    cap: Option<&SpendCap>,
    lessons: LessonsMode,
) -> Vec<String> {
    let runs = runs.max(1);
    let passes = lessons.passes();
    let mut out = vec![format!(
        "plan: {} tasks x {} configurations x {runs} runs on {model}{}",
        tasks.len(),
        configs.len(),
        match lessons {
            LessonsMode::Off => "",
            LessonsMode::On => ", lessons on",
            LessonsMode::Both => ", twice: lessons off, then on",
        }
    )];
    let mut total = 0u64;
    for &on in passes {
        for t in tasks {
            for c in configs {
                let worst = worst_case_calls(t) * u64::from(runs);
                total += worst;
                out.push(format!(
                    "  {:<18} {:<8} {runs} runs  at most {worst} calls ({} turns){}",
                    t.name,
                    c.name(),
                    t.max_turns,
                    match (lessons, on) {
                        (LessonsMode::Off, _) => "",
                        (_, false) => "  lessons off",
                        (_, true) => "  lessons on",
                    }
                ));
            }
        }
    }
    out.push(format!("worst case: {total} model calls"));
    match cap {
        Some(c) => {
            if let Some(m) = c.max_cost_micro {
                out.push(format!("spend cap: {}", govrun_core::money::usd_text(m)));
            }
            if let Some(n) = c.max_calls {
                out.push(format!("call cap: {n} calls"));
            }
        }
        None => out.push("no cap: set --max-cost or --max-calls".to_string()),
    }
    out.push(format!("note: {CAP_NOTE}"));
    out.push("nothing was run".to_string());
    out
}

// ---------------------------------------------------------------- command

/// The live provider for `model`, chosen as the harness would; keys come
/// from the environment only. Returns the factory and, for a local model,
/// the window it reports.
fn provider_id(model: &str) -> Result<&'static str, String> {
    let env = |k: &str| std::env::var(k).ok();
    govrun_provider::select(model, None, &env)
        .map(|e| e.id)
        .ok_or_else(|| {
            format!("no provider for `{model}`: use a claude-*, gpt-* or name:tag model")
        })
}

async fn live_providers(model: &str) -> Result<(ProviderFactory, Option<u32>), String> {
    match provider_id(model)? {
        "anthropic" => Ok((wiring::anthropic_factory(), None)),
        "openai" | "openai-compatible" => {
            let cfg = govrun_provider::OpenAiConfig::from_env()
                .map_err(|_| "OPENAI_API_KEY is not set".to_string())?;
            let f: ProviderFactory = Arc::new(move |info: &ModelInfo| {
                govrun_provider::OpenAiProvider::new(cfg.clone(), info.clone())
                    .map(|p| Arc::new(p) as Arc<dyn Provider>)
                    .map_err(|e| e.to_string())
            });
            Ok((f, None))
        }
        "ollama" => {
            let cfg = govrun_native::wiring::ollama_config()?;
            let p = govrun_provider::OllamaProvider::connect(
                cfg,
                &govrun_provider::Catalog::bundled(),
                model,
            )
            .await
            .map_err(|e| e.to_string())?;
            let window = p.model().context_window;
            let p: Arc<dyn Provider> = Arc::new(p);
            let f: ProviderFactory = Arc::new(move |_: &ModelInfo| Ok(p.clone()));
            Ok((f, Some(window)))
        }
        other => Err(format!(
            "provider `{other}` is not supported by the benchmark"
        )),
    }
}

/// Command-line options of `govrun bench`.
pub struct BenchArgs {
    pub tasks: Option<String>,
    pub model: Option<String>,
    pub config: Option<String>,
    pub runs: u32,
    pub out: Option<PathBuf>,
    pub dir: Option<PathBuf>,
    /// The whole run's spend cap, in dollars (`--max-cost`).
    pub max_cost: Option<f64>,
    /// The whole run's cap on provider requests (`--max-calls`).
    pub max_calls: Option<u32>,
    /// Print the matrix and the worst case, call no model (`--plan`).
    pub plan: bool,
    /// `--lessons off|on|both` (default off: runs as before).
    pub lessons: LessonsMode,
    /// `--approach` (default `plain`).
    pub approach: Approach,
    /// `--retry N` (default 0).
    pub retry: u32,
}

/// `--max-cost` in micro-dollars: a finite, positive dollar amount.
pub fn max_cost_micro(usd: Option<f64>) -> Result<Option<u64>, String> {
    match usd {
        None => Ok(None),
        Some(v) if v.is_finite() && v > 0.0 && (v * 1e6).round() >= 1.0 => {
            Ok(Some((v * 1e6).round() as u64))
        }
        Some(v) => Err(format!(
            "--max-cost {v}: give a positive dollar amount of at least $0.000001"
        )),
    }
}

/// The lessons mode a run uses: `--no-lessons` or `GOVRUN_NO_LESSONS`
/// (`off`) turns `on` and `both` into `off`, with the line that says so.
pub fn effective_lessons(mode: LessonsMode, off: bool) -> (LessonsMode, Option<String>) {
    if off && mode != LessonsMode::Off {
        (
            LessonsMode::Off,
            Some("lessons are switched off (--no-lessons or GOVRUN_NO_LESSONS): running with --lessons off".to_string()),
        )
    } else {
        (mode, None)
    }
}

/// `govrun bench`: runs, prints one line per row, writes `<out>.json` and
/// `<out>.md`.
pub fn cmd_bench(mut args: BenchArgs) -> Result<Vec<String>, String> {
    let env_get = |k: &str| std::env::var(k).ok();
    let lessons_off =
        govrun_core::switches::no_lessons() || govrun_learn::lessons::lessons_off_by_env(&env_get);
    let (mode, said) = effective_lessons(args.lessons, lessons_off);
    args.lessons = mode;
    if let Some(line) = said {
        println!("{line}");
    }
    // `lessons` and the enforced arms run with the lessons block.
    if args.approach.lessons() && args.lessons == LessonsMode::Off && !lessons_off {
        args.lessons = LessonsMode::On;
        println!(
            "approach {} runs with lessons on: --lessons on",
            args.approach.id()
        );
    }
    if args.retry > 10 {
        return Err(format!("--retry {}: give 0 to 10", args.retry));
    }
    if !cfg!(unix) {
        return Err(
            "govrun bench runs each task's check through `sh`; run it on macOS or Linux".into(),
        );
    }
    let configs = BenchConfig::parse_list(args.config.as_deref())?;
    let bench_dir = args.dir.unwrap_or_else(|| PathBuf::from("bench"));
    let all = load_tasks(&bench_dir.join("tasks"))?;
    let tasks = select_tasks(&all, args.tasks.as_deref())?;
    let model = args.model.unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let cap = SpendCap::new(max_cost_micro(args.max_cost)?, args.max_calls);
    if args.max_calls == Some(0) {
        return Err("--max-calls 0: give at least one call".into());
    }
    if args.plan {
        let mut lines = plan_lines(
            &tasks,
            &configs,
            args.runs,
            &model,
            cap.as_deref(),
            args.lessons,
        );
        let at = lines.len().saturating_sub(1);
        lines.insert(
            at,
            format!(
                "approach: {} ({}){}",
                args.approach.id(),
                args.approach.order(),
                if args.retry > 0 {
                    format!(
                        " · retry up to {} more attempts while the check fails: the worst case times {}",
                        args.retry,
                        args.retry + 1
                    )
                } else {
                    String::new()
                }
            ),
        );
        return Ok(lines);
    }
    let provider = provider_id(&model)?;
    check_configs(&configs, provider)?;
    let now = chrono::Local::now();
    let date = now.format("%Y-%m-%d").to_string();
    // A time suffix, so a second run the same day does not overwrite.
    let stamp = now.format("%Y-%m-%d-%H%M").to_string();
    let out = args
        .out
        .unwrap_or_else(|| bench_dir.join("results").join(format!("{stamp}.json")));
    // Runs with lessons on share `<out-dir>/history-<stamp>/<task>/<config>/`:
    // a folder of this run's own, never one the user named.
    let out_dir = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let history = out_dir.join(format!("history-{stamp}"));
    // The run's learning record, next to the results: training tasks
    // only.
    let record = out.with_extension("record.jsonl");
    let held_out: Vec<String> = tasks
        .iter()
        .filter(|t| t.held_out)
        .map(|t| t.name.clone())
        .collect();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let results = rt.block_on(async {
        let (providers, window) = live_providers(&model).await?;
        let env = RunEnv {
            bench_dir: bench_dir.clone(),
            provider: provider.to_string(),
            model: model.clone(),
            providers,
            window,
            cap,
            approach: args.approach,
            retry: args.retry,
            record: Some(record.clone()),
            held_out,
        };
        Ok::<_, String>(
            run_all_lessons(
                &env,
                &tasks,
                &configs,
                args.runs,
                &date,
                args.lessons,
                Some(&history),
                |r| {
                    println!(
                        "{:<18} {:<8} {} run {}{}{} {} turns {} tokens {} cost ${:.4}{}",
                        r.task,
                        r.config.name(),
                        r.approach,
                        r.run,
                        if r.attempt > 1 {
                            format!(" attempt {}", r.attempt)
                        } else {
                            String::new()
                        },
                        if r.lessons_on {
                            format!(" lessons {}", r.lessons)
                        } else {
                            String::new()
                        },
                        if r.passed { "pass" } else { "FAIL" },
                        r.turns,
                        r.request_tokens,
                        r.cost_micro_usd as f64 / 1e6,
                        r.error
                            .as_deref()
                            .map(|e| format!(" ({e})"))
                            .unwrap_or_default()
                    );
                },
            )
            .await,
        )
    })?;
    refuse_unmeasured(&results)?;
    write_results(&results, &out)
}

/// No results file when any check could not run: those rows measure
/// nothing and would skew the saving.
pub fn refuse_unmeasured(r: &Results) -> Result<(), String> {
    let bad: Vec<String> = r
        .rows
        .iter()
        .filter(|row| row.check_unavailable)
        .map(|row| format!("{} ({})", row.task, row.config.name()))
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "no results written: the check could not run for {}; install what it needs and run again",
            bad.join(", ")
        ))
    }
}

/// Writes the JSON and the Markdown next to it.
pub fn write_results(r: &Results, out: &Path) -> Result<Vec<String>, String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(r).map_err(|e| e.to_string())?;
    std::fs::write(out, json + "\n").map_err(|e| format!("{}: {e}", out.display()))?;
    let md = out.with_extension("md");
    std::fs::write(&md, r.markdown()).map_err(|e| format!("{}: {e}", md.display()))?;
    Ok(vec![
        r.summary.clone(),
        format!("wrote {}", out.display()),
        format!("wrote {}", md.display()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summarizers_spend_counts_against_the_cap_within_a_run() {
        let cost = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let o = cap_outside_spend(cost.clone());
        cost.store(1_234, std::sync::atomic::Ordering::Relaxed);
        assert_eq!((o.other)(), 1_234);
        assert_eq!(((o.children)(), (o.reserved)()), (0, 0));
    }
    #[cfg(unix)]
    use govrun_provider::{Block, StopReason, StreamEvent};
    #[cfg(unix)]
    use std::collections::VecDeque;

    fn bench_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench")
    }

    #[test]
    fn task_files_parse_and_have_fixtures() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        // The original ten plus the twenty the learning experiment added
        // (bench/learning-split.toml): thirty, sorted, each with a fixture.
        assert_eq!(names.len(), 30, "{names:?}");
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for original in [
            "add-test",
            "config-change",
            "fix-bug",
            "multi-step",
            "new-module",
            "py-fix",
            "read-heavy",
            "refactor-extract",
            "rename-fn",
            "ts-add-endpoint",
        ] {
            assert!(names.contains(&original), "{original}");
        }
        for t in &tasks {
            let fx = bench_dir().join("fixtures").join(&t.fixture);
            assert!(fx.is_dir(), "{}", t.name);
            assert!(fx.join("reference.patch").is_file(), "{}", t.name);
            assert!(!t.expected_files.is_empty(), "{}", t.name);
            assert!(t.max_turns >= 3, "{}", t.name);
        }
        assert!(select_tasks(&tasks, Some("fix-bug,nope")).is_err());
        assert_eq!(select_tasks(&tasks, Some("fix-bug")).unwrap().len(), 1);
    }

    #[test]
    fn config_names_are_validated() {
        assert_eq!(BenchConfig::parse_list(None).unwrap().len(), 3);
        assert_eq!(
            BenchConfig::parse_list(Some("full,baseline,full")).unwrap(),
            vec![BenchConfig::Full, BenchConfig::Baseline]
        );
        assert!(BenchConfig::parse_list(Some("turbo")).is_err());
        assert!(BenchConfig::parse_list(Some(",")).is_err());
        let off = BenchConfig::Baseline.features("anthropic");
        assert_eq!(off.strategist, "off");
        assert!(!off.compaction && !off.toon_results && !off.prompt_caching);
        assert!(!off.brief_and_guides && !off.sensors_and_repo_map);
        let full = BenchConfig::Full.features("anthropic");
        assert!(full.compaction && full.toon_results && full.prompt_caching);
    }

    #[test]
    fn toon_results_turn_into_json_for_the_baseline() {
        let t = "matches[1]{file,line,text}:\n  a.rs,3,fn main() {}\n";
        let j = toon_to_json(t);
        assert!(j.contains("\"file\": \"a.rs\""), "{j}");
        assert_eq!(toon_to_json("plain text\n"), "plain text\n");
    }

    #[test]
    fn a_call_review_held_is_not_a_failed_call() {
        let ev = |kind| govrun_core::Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind,
        };
        let call = |error: Option<&str>| {
            ev(govrun_core::EventKind::ToolCall {
                tool: "mcp__playwright__browser_click".into(),
                command: None,
                paths: vec![],
                exit_code: None,
                bytes_returned: 0,
                error: error.map(str::to_string),
            })
        };
        let mut r = row("t", BenchConfig::Full, 1, 1, true);
        count_events(&[call(Some(govrun_core::HELD_REVIEW))], &mut r);
        assert_eq!(r.failed_calls, 0, "held is not failed");
        count_events(&[call(Some("boom"))], &mut r);
        assert_eq!(r.failed_calls, 1);
    }

    fn row(task: &str, c: BenchConfig, tokens: u64, cost: u64, passed: bool) -> RunRow {
        RunRow {
            task: task.into(),
            config: c,
            run: 1,
            passed,
            turns: 1,
            tool_calls: 1,
            requests: 2,
            request_tokens: tokens,
            input_tokens: tokens,
            output_tokens: 10,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_micro_usd: cost,
            wall_ms: 5,
            compactions: 0,
            spills: 0,
            sensor_corrections: 0,
            error: None,
            check_unavailable: false,
            blocked: 0,
            failed_calls: 0,
            denied_asks: 0,
            lessons: 0,
            lessons_on: false,
            model: "m".into(),
            approach: plain_id(),
            attempt: 1,
            retries: 0,
            format_failures: 0,
            repairs: 0,
            mid_checks: 0,
            held_out: false,
        }
    }

    #[test]
    fn results_markdown_has_the_section() {
        let lesson_row = |run: u32, on: bool, blocked: u32, cost: u64| RunRow {
            run,
            blocked,
            failed_calls: blocked,
            lessons: if on && run > 1 { 2 } else { 0 },
            lessons_on: on,
            ..row("a", BenchConfig::Full, 1000, cost, true)
        };
        let mut off_only = Results {
            model: "m".into(),
            date: "2026-09-30".into(),
            runs: 2,
            configs: vec![BenchConfig::Full.features("anthropic")],
            rows: vec![lesson_row(1, false, 3, 4000), lesson_row(2, false, 3, 4000)],
            summary: String::new(),
        };
        off_only.summary = off_only.summary_line();
        assert!(!off_only.markdown().contains("Lessons on vs off"));
        let mut both = off_only.clone();
        both.rows
            .extend([lesson_row(1, true, 3, 4000), lesson_row(2, true, 0, 3000)]);
        both.summary = both.summary_line();
        // The headline reads the lessons-off runs, as before.
        assert_eq!(both.summary, off_only.summary);
        let md = both.markdown();
        assert!(md.contains("## Lessons on vs off"), "{md}");
        assert!(
            md.contains("| run | pass off | pass on | blocked off | blocked on | failed calls off | failed calls on | cost off | cost on | wall off | wall on | lessons on |"),
            "{md}"
        );
        assert!(
            md.contains("| 1 | 1/1 | 1/1 | 3 | 3 | 3 | 3 | $0.0040 | $0.0040 | 0.0s | 0.0s | 0 |"),
            "{md}"
        );
        assert!(
            md.contains("| 2 | 1/1 | 1/1 | 3 | 0 | 3 | 0 | $0.0040 | $0.0030 | 0.0s | 0.0s | 2 |"),
            "{md}"
        );
        // On alone: the off side is `–`.
        let mut on_only = both.clone();
        on_only.rows.retain(|r| r.lessons_on);
        assert!(on_only.markdown().contains("| 1 | – | 1/1 | – | 3 |"));
        assert_eq!(LessonsMode::parse("both"), Ok(LessonsMode::Both));
        assert!(LessonsMode::parse("sometimes").is_err());
    }

    #[test]
    fn the_lessons_switch_turns_the_bench_off_and_only_its_history_is_emptied() {
        assert_eq!(
            effective_lessons(LessonsMode::Both, false),
            (LessonsMode::Both, None)
        );
        let (mode, line) = effective_lessons(LessonsMode::On, true);
        assert_eq!(mode, LessonsMode::Off);
        assert!(line.unwrap().starts_with("lessons are switched off"));
        assert_eq!(
            effective_lessons(LessonsMode::Off, true),
            (LessonsMode::Off, None)
        );
        let root = Path::new("out/history-2026-09-30-1200");
        assert!(under(&root.join("fix-bug").join("full"), root));
        assert!(!under(root, root));
        assert!(!under(Path::new("out/other"), root));
        assert!(!under(&root.join("..").join("x"), root));
    }

    #[cfg(unix)]
    #[test]
    fn history_copies_skip_links_and_other_files() {
        let d = tempfile::tempdir().unwrap();
        let (from, to) = (d.path().join("from"), d.path().join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("a.jsonl"), "{}\n").unwrap();
        std::fs::write(from.join("b.txt"), "x").unwrap();
        std::fs::write(d.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(d.path().join("secret"), from.join("c.jsonl")).unwrap();
        std::fs::create_dir_all(from.join("d.jsonl")).unwrap();
        copy_logs(&from, &to).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&to)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["a.jsonl"]);
    }

    #[test]
    fn a_capped_pass_compares_only_tasks_in_both() {
        let r = |task: &str, on: bool, capped: bool| RunRow {
            lessons_on: on,
            error: capped.then(|| BUDGET_ERROR.to_string()),
            ..row(task, BenchConfig::Full, 1000, 1000, !capped)
        };
        let res = Results {
            model: "m".into(),
            date: "2026-09-30".into(),
            runs: 1,
            configs: vec![BenchConfig::Full.features("anthropic")],
            rows: vec![
                r("a", false, false),
                r("b", false, false),
                r("a", true, false),
                r("b", true, true),
            ],
            summary: String::new(),
        };
        let md = res.lessons_section();
        assert!(
            md.contains(
                "The cap stopped a pass: only tasks measured in both passes are compared (1 of 2)."
            ),
            "{md}"
        );
        assert!(md.contains("| 1 | 1/1 | 1/1 |"), "{md}");
    }

    #[test]
    fn plan_shows_both() {
        let args = |lessons| BenchArgs {
            tasks: Some("fix-bug".into()),
            model: Some("no-provider-needed".into()),
            config: Some("full".into()),
            runs: 3,
            out: None,
            dir: Some(bench_dir()),
            max_cost: None,
            max_calls: None,
            plan: true,
            lessons,
            approach: Approach::Plain,
            retry: 0,
        };
        let (Ok(off), Ok(both)) = (
            cmd_bench(args(LessonsMode::Off)),
            cmd_bench(args(LessonsMode::Both)),
        ) else {
            if cfg!(unix) {
                panic!("--plan failed on unix");
            }
            return;
        };
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let t = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        let per = worst_case_calls(&t) * 3;
        assert!(
            off.iter()
                .any(|l| *l == format!("worst case: {per} model calls"))
        );
        assert!(!off.iter().any(|l| l.contains("lessons")), "{off:?}");
        assert!(
            both[0].ends_with(", twice: lessons off, then on"),
            "{both:?}"
        );
        assert!(
            both.iter()
                .any(|l| l.contains("fix-bug") && l.ends_with("lessons off"))
        );
        assert!(
            both.iter()
                .any(|l| l.contains("fix-bug") && l.ends_with("lessons on"))
        );
        assert!(
            both.iter()
                .any(|l| *l == format!("worst case: {} model calls", per * 2)),
            "{both:?}"
        );
        assert_eq!(both.last().unwrap(), "nothing was run");
    }

    #[test]
    fn markdown_and_summary_render() {
        let mut r = Results {
            model: "claude-sonnet-5".into(),
            date: "2026-09-25".into(),
            runs: 1,
            configs: vec![
                BenchConfig::Baseline.features("anthropic"),
                BenchConfig::Full.features("anthropic"),
            ],
            rows: vec![
                row("a", BenchConfig::Baseline, 1000, 4000, true),
                row("a", BenchConfig::Full, 600, 2000, true),
                row("b", BenchConfig::Baseline, 1000, 4000, true),
                row("b", BenchConfig::Full, 400, 2000, true),
            ],
            summary: String::new(),
        };
        r.summary = r.summary_line();
        assert!(
            r.summary
                .starts_with("50% fewer request tokens across 2 tasks (full vs baseline"),
            "{}",
            r.summary
        );
        assert!(r.summary.contains("cost 50% lower"), "{}", r.summary);
        assert!(r.summary.contains("passed 2/2 vs 2/2"), "{}", r.summary);
        assert!(!r.summary.contains("excluded"), "{}", r.summary);
        let md = r.markdown();
        assert!(
            md.contains("| task | baseline tokens | baseline cost | baseline pass | full tokens |"),
            "{md}"
        );
        assert!(
            md.contains(
                "| a | 1000 | $0.0040 | 1/1 | 600 | $0.0020 | 1/1 | 40% fewer | 50% lower |"
            ),
            "{md}"
        );
        assert!(
            md.contains(
                "`baseline` (anthropic): strategist off, compaction off, TOON results (grep/glob/todo) off, prompt caching off"
            ),
            "{md}"
        );
        let only = Results {
            rows: vec![row("a", BenchConfig::Full, 1, 1, true)],
            ..r.clone()
        };
        assert!(only.summary_line().contains("no baseline"));
    }

    #[test]
    fn failed_or_errored_tasks_leave_the_headline() {
        let mut errored = row("c", BenchConfig::Full, 10, 10, false);
        errored.error = Some("rate limited".into());
        let r = Results {
            model: "m".into(),
            date: "d".into(),
            runs: 1,
            configs: Vec::new(),
            rows: vec![
                row("a", BenchConfig::Baseline, 1000, 1000, true),
                row("a", BenchConfig::Full, 500, 500, true),
                // A failed baseline run: not comparable.
                row("b", BenchConfig::Baseline, 9000, 9000, false),
                row("b", BenchConfig::Full, 100, 100, true),
                // An errored full run (a 429 on turn 1): cheap, not a saving.
                row("c", BenchConfig::Baseline, 1000, 1000, true),
                errored,
            ],
            summary: String::new(),
        };
        let s = r.summary_line();
        assert!(
            s.starts_with("50% fewer request tokens across 1 tasks"),
            "{s}"
        );
        assert!(
            s.ends_with("(2 tasks excluded: failed or errored runs)"),
            "{s}"
        );
        assert!(s.contains("passed 2/3 vs 2/3"), "{s}");
        let md = r.markdown();
        assert!(md.contains("| b | 9000 |"), "{md}");
        assert!(md.contains("| 1/1 | excluded | excluded |"), "{md}");
        assert!(md.contains("| 50% fewer | 50% lower |"), "{md}");
    }

    #[test]
    fn percentages_read_both_ways() {
        assert_eq!(pct_change(60, 100, "fewer", "more"), "40% fewer");
        assert_eq!(pct_change(110, 100, "fewer", "more"), "10% more");
        assert_eq!(pct_change(5, 0, "fewer", "more"), "n/a");
    }

    #[test]
    fn baseline_needs_an_anthropic_model() {
        assert!(check_configs(&BenchConfig::ALL, "anthropic").is_ok());
        let e = check_configs(&BenchConfig::ALL, "openai").unwrap_err();
        assert!(e.contains("caches on its own"), "{e}");
        assert!(check_configs(&[BenchConfig::Baseline], "ollama").is_err());
        assert!(check_configs(&[BenchConfig::Ledger, BenchConfig::Full], "openai").is_ok());
        assert_eq!(BenchConfig::Full.features("openai").provider, "openai");
    }

    #[test]
    fn unmeasured_rows_block_the_results_file() {
        let mut bad = row("a", BenchConfig::Full, 1, 1, false);
        bad.check_unavailable = true;
        let r = Results {
            model: "m".into(),
            date: "d".into(),
            runs: 1,
            configs: Vec::new(),
            rows: vec![row("a", BenchConfig::Baseline, 1, 1, true), bad],
            summary: String::new(),
        };
        let e = refuse_unmeasured(&r).unwrap_err();
        assert!(
            e.contains("no results written") && e.contains("a (full)"),
            "{e}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_check_that_cannot_run_is_not_a_failure() {
        let dir = std::env::temp_dir();
        assert_eq!(check(&dir, &dir, "true"), CheckOutcome::Passed);
        assert!(matches!(
            check(&dir, &dir, "exit 1"),
            CheckOutcome::Failed(_)
        ));
        assert!(matches!(
            check(&dir, &dir, "govrun-bench-no-such-command-xyz"),
            CheckOutcome::Unavailable(_)
        ));
    }

    #[test]
    fn task_names_and_fixtures_are_plain_names() {
        let dir = std::env::temp_dir().join(format!("govrun-bench-tasks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |fixture: &str| {
            std::fs::write(
                dir.join("t.toml"),
                format!(
                    "name = \"t\"\nfixture = \"{fixture}\"\nprompt = \"p\"\ncheck = \"true\"\nmax_turns = 1\nexpected_files = []\n"
                ),
            )
            .unwrap();
        };
        write("ok-name");
        assert!(load_tasks(&dir).is_ok());
        for bad in ["../escape", "a/b", "..", ".hidden", ""] {
            write(bad);
            assert!(load_tasks(&dir).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------ scripted provider

    #[cfg(unix)]
    struct Scripted {
        model: ModelInfo,
        script: Mutex<VecDeque<Response>>,
        requests: Mutex<Vec<Request>>,
    }

    #[cfg(unix)]
    #[async_trait]
    impl Provider for Scripted {
        fn model(&self) -> &ModelInfo {
            &self.model
        }

        async fn complete(
            &self,
            req: &Request,
            sink: &mut dyn StreamSink,
        ) -> Result<Response, ProviderError> {
            self.requests.lock().unwrap().push(req.clone());
            let r = self.script.lock().unwrap().pop_front().unwrap_or(Response {
                usage_reported: true,
                blocks: vec![Block::Text("done".into())],
                stop: StopReason::EndTurn,
                usage: Usage::default(),
                model: self.model.id.clone(),
            });
            sink.event(StreamEvent::Done(r.usage));
            Ok(r)
        }
    }

    #[cfg(unix)]
    fn scripted_fix_bug() -> Arc<Scripted> {
        let model = govrun_provider::Catalog::bundled()
            .get(DEFAULT_MODEL)
            .unwrap()
            .clone();
        let usage = |input, output| Usage {
            input,
            output,
            cache_read: 0,
            cache_write: 0,
        };
        Arc::new(Scripted {
            script: Mutex::new(VecDeque::from([
                Response {
                    usage_reported: true,
                    blocks: vec![Block::ToolUse {
                        id: "t1".into(),
                        name: "edit".into(),
                        input: serde_json::json!({
                            "path": "src/lib.rs",
                            "old": "saturating_sub(n + 1)",
                            "new": "saturating_sub(n)",
                        }),
                    }],
                    stop: StopReason::ToolUse,
                    usage: usage(1_000, 40),
                    model: model.id.clone(),
                },
                Response {
                    usage_reported: true,
                    blocks: vec![Block::Text("Fixed the off-by-one.".into())],
                    stop: StopReason::EndTurn,
                    usage: usage(1_200, 10),
                    model: model.id.clone(),
                },
            ])),
            model,
            requests: Mutex::new(Vec::new()),
        })
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn scripted_run_records_the_counters() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let task = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        for config in [BenchConfig::Baseline, BenchConfig::Full] {
            let fake = scripted_fix_bug();
            let f = fake.clone();
            let env = RunEnv {
                bench_dir: bench_dir(),
                model: DEFAULT_MODEL.into(),
                provider: "anthropic".into(),
                providers: Arc::new(move |_: &ModelInfo| Ok(f.clone() as Arc<dyn Provider>)),
                window: None,
                cap: None,
                approach: Approach::Plain,
                retry: 0,
                record: None,
                held_out: Vec::new(),
            };
            let row = run_one(&env, &task, config, 1).await;
            assert_eq!(row.error, None, "{config:?}");
            assert!(row.passed, "{config:?}");
            assert_eq!((row.turns, row.tool_calls, row.requests), (1, 1, 2));
            assert_eq!(row.input_tokens, 2_200);
            assert_eq!(row.output_tokens, 50);
            assert_eq!(row.request_tokens, 2_200);
            // 2200 * $2 + 50 * $10 per million tokens, in micro-dollars.
            assert_eq!(row.cost_micro_usd, 4_400 + 500);
            let reqs = fake.requests.lock().unwrap().clone();
            let cached =
                reqs[0].system.iter().any(|s| s.cache) || reqs[0].tools.iter().any(|t| t.cache);
            assert_eq!(cached, config != BenchConfig::Baseline, "{config:?}");
        }
    }

    /// The fix-bug script with a history rewrite first: the default
    /// policy denies it (recorded as would block, in observe mode), and it
    /// fails locally (no such ref, nothing is rewritten).
    #[cfg(unix)]
    fn scripted_with_a_block() -> Arc<Scripted> {
        let s = scripted_fix_bug();
        let model = s.model.id.clone();
        s.script.lock().unwrap().push_front(Response {
            usage_reported: true,
            blocks: vec![Block::ToolUse {
                id: "t0".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "git filter-branch ./no-such-ref"}),
            }],
            stop: StopReason::ToolUse,
            usage: Usage {
                input: 900,
                output: 20,
                cache_read: 0,
                cache_write: 0,
            },
            model,
        });
        s
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn lessons_on_seeds_history_between_runs() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let mut task = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        // Its own scratch folders: other scripted tests run `fix-bug`.
        task.name = "fix-bug-lessons".into();
        let made: Arc<Mutex<Vec<Arc<Scripted>>>> = Arc::default();
        let m = made.clone();
        let env = RunEnv {
            bench_dir: bench_dir(),
            model: DEFAULT_MODEL.into(),
            provider: "anthropic".into(),
            providers: Arc::new(move |_: &ModelInfo| {
                let s = scripted_with_a_block();
                m.lock().unwrap().push(s.clone());
                Ok(s as Arc<dyn Provider>)
            }),
            window: None,
            cap: None,
            approach: Approach::Plain,
            retry: 0,
            record: None,
            held_out: Vec::new(),
        };
        let history = tempfile::tempdir().unwrap();
        let r = run_all_lessons(
            &env,
            &[task],
            &[BenchConfig::Full],
            2,
            "2026-09-30",
            LessonsMode::On,
            Some(history.path()),
            |_| {},
        )
        .await;
        assert_eq!(r.rows.len(), 2);
        assert!(
            r.rows.iter().all(|x| x.lessons_on && x.error.is_none()),
            "{:?}",
            r.rows
        );
        assert!(
            r.rows
                .iter()
                .all(|x| x.passed && x.blocked == 1 && x.failed_calls >= 1)
        );
        // Run 1 starts fresh; run 2 starts with run 1's lessons.
        assert_eq!(r.rows[0].lessons, 0);
        assert!(r.rows[1].lessons >= 1, "{:?}", r.rows[1]);
        let shared = history.path().join("fix-bug-lessons").join("full");
        // Logs only: the audit folder also keeps each task's append lock.
        let count = |d: &str| {
            std::fs::read_dir(shared.join(d))
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|x| x == "jsonl")
                })
                .count()
        };
        assert_eq!((count("sessions"), count("audit")), (2, 2));
        let providers = made.lock().unwrap().clone();
        let first = providers[0].requests.lock().unwrap()[0].clone();
        let second = providers.last().unwrap().requests.lock().unwrap()[0].clone();
        let carries = |req: &Request| {
            req.system
                .iter()
                .any(|b| b.text.contains("do not run git <arg> <path>"))
        };
        assert!(!carries(&first));
        assert!(carries(&second), "{:?}", second.system);
        let md = r.markdown();
        assert!(md.contains("## Lessons on vs off"), "{md}");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn lessons_off_is_unchanged() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let mut task = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        task.name = "fix-bug-no-lessons".into();
        let env = RunEnv {
            bench_dir: bench_dir(),
            model: DEFAULT_MODEL.into(),
            provider: "anthropic".into(),
            providers: Arc::new(|_: &ModelInfo| Ok(scripted_with_a_block() as Arc<dyn Provider>)),
            window: None,
            cap: None,
            approach: Approach::Plain,
            retry: 0,
            record: None,
            held_out: Vec::new(),
        };
        let history = tempfile::tempdir().unwrap();
        let r = run_all_lessons(
            &env,
            &[task],
            &[BenchConfig::Full],
            2,
            "2026-09-30",
            LessonsMode::Off,
            Some(history.path()),
            |_| {},
        )
        .await;
        assert_eq!(r.rows.len(), 2);
        for row in &r.rows {
            assert!(row.passed && !row.lessons_on && row.lessons == 0, "{row:?}");
            // The counters still fill.
            assert_eq!(row.blocked, 1);
        }
        assert_eq!(std::fs::read_dir(history.path()).unwrap().count(), 0);
        assert!(!r.markdown().contains("Lessons on vs off"));
        // Rows written before these columns still parse.
        let mut old = serde_json::to_value(&r.rows[0]).unwrap();
        for k in [
            "blocked",
            "failed_calls",
            "denied_asks",
            "lessons",
            "lessons_on",
        ] {
            old.as_object_mut().unwrap().remove(k);
        }
        let back: RunRow = serde_json::from_value(old).unwrap();
        assert_eq!((back.blocked, back.lessons_on), (0, false));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_cap_stops_the_run_mid_way_and_the_partial_report_is_written() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let mut task = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        // Its own scratch folders: the other scripted test runs `fix-bug`
        // at the same time in this process.
        task.name = "fix-bug-cap".into();
        let configs = [BenchConfig::Baseline, BenchConfig::Full];
        // The first call costs 2 400 micro-dollars. A spend cap of $0.014
        // covers the first call's worst case but not the second's after
        // it (the agent stops before sending it); a call cap of 1 is
        // reached by the first call.
        for (cost, calls, line) in [
            (
                Some(14_000u64),
                None,
                "stopped at the spend cap $0.014 after 1 run",
            ),
            (None, Some(1u32), "stopped at the call cap 1 after 1 run"),
        ] {
            let fake = scripted_fix_bug();
            let f = fake.clone();
            let env = RunEnv {
                bench_dir: bench_dir(),
                model: DEFAULT_MODEL.into(),
                provider: "anthropic".into(),
                providers: Arc::new(move |_: &ModelInfo| Ok(f.clone() as Arc<dyn Provider>)),
                window: None,
                cap: SpendCap::new(cost, calls),
                approach: Approach::Plain,
                retry: 0,
                record: None,
                held_out: Vec::new(),
            };
            let r = run_all(&env, &[task.clone()], &configs, 2, "2026-09-29", |_| {}).await;
            assert_eq!(r.rows.len(), 4, "every row is reported");
            // The first run ends at the cap, the rest never ran.
            assert_eq!(r.rows[0].requests, 1, "{:?}", r.rows[0]);
            // The run at the cap: its fix may already be in (a pass is
            // kept), else it is `budget`. Every later run: `budget`.
            let first = &r.rows[0];
            assert!(
                first.passed || first.error.as_deref() == Some(BUDGET_ERROR),
                "{first:?}"
            );
            assert!(
                r.rows[1..]
                    .iter()
                    .all(|row| !row.passed && row.error.as_deref() == Some(BUDGET_ERROR)),
                "{:?}",
                r.rows
            );
            assert!(
                r.rows[1..]
                    .iter()
                    .all(|row| row.requests == 0 && row.turns == 0)
            );
            assert_eq!(
                fake.requests.lock().unwrap().len(),
                1,
                "no call past the cap"
            );
            assert!(r.summary.contains(line), "{}", r.summary);
            assert!(
                r.summary.starts_with("no comparison: stopped at the cap"),
                "{}",
                r.summary
            );
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("partial.json");
            write_results(&r, &out).unwrap();
            let md = std::fs::read_to_string(out.with_extension("md")).unwrap();
            assert!(md.contains(line), "{md}");
            let json = std::fs::read_to_string(&out).unwrap();
            assert!(json.contains("\"error\": \"budget\""), "{json}");
        }
        assert_eq!(max_cost_micro(Some(0.05)).unwrap(), Some(50_000));
        assert!(max_cost_micro(Some(-1.0)).is_err() && max_cost_micro(Some(f64::NAN)).is_err());
        // Rounds to no micro-dollar at all: refused.
        assert!(max_cost_micro(Some(0.000_000_4)).is_err());
        assert_eq!(max_cost_micro(Some(0.000_001)).unwrap(), Some(1));
    }

    #[test]
    fn plan_prints_the_matrix_and_the_worst_case_and_runs_nothing() {
        let lines = cmd_bench(BenchArgs {
            tasks: Some("fix-bug".into()),
            model: Some("no-provider-needed".into()),
            config: Some("baseline,full".into()),
            runs: 2,
            out: None,
            dir: Some(bench_dir()),
            max_cost: Some(0.5),
            max_calls: Some(100),
            plan: true,
            lessons: LessonsMode::Off,
            approach: Approach::Plain,
            retry: 0,
        });
        if !cfg!(unix) {
            assert!(lines.is_err());
            return;
        }
        let lines = lines.unwrap();
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let t = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        let per = worst_case_calls(&t) * 2;
        assert_eq!(
            lines[0],
            "plan: 1 tasks x 2 configurations x 2 runs on no-provider-needed"
        );
        assert!(lines[1].contains("fix-bug") && lines[1].contains(&format!("at most {per} calls")));
        assert!(
            lines
                .iter()
                .any(|l| *l == format!("worst case: {} model calls", per * 2))
        );
        assert!(lines.iter().any(|l| l == "spend cap: $0.50"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "call cap: 100 calls"));
        assert!(lines.iter().any(|l| *l == format!("note: {CAP_NOTE}")));
        assert_eq!(lines.last().unwrap(), "nothing was run");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cap_in_a_later_tasks_baseline_claims_no_saving() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let base = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        let named = |n: &str| TaskSpec {
            name: n.into(),
            ..base.clone()
        };
        let three = [named("cap-a"), named("cap-b"), named("cap-c")];
        let configs = [BenchConfig::Baseline, BenchConfig::Full];
        // Each run makes two calls: A baseline and A full take four, B's
        // baseline trips a call cap of 5 on its first call.
        let env = RunEnv {
            bench_dir: bench_dir(),
            model: DEFAULT_MODEL.into(),
            provider: "anthropic".into(),
            providers: Arc::new(|_: &ModelInfo| Ok(scripted_fix_bug() as Arc<dyn Provider>)),
            window: None,
            cap: SpendCap::new(None, Some(5)),
            approach: Approach::Plain,
            retry: 0,
            record: None,
            held_out: Vec::new(),
        };
        let r = run_all(&env, &three, &configs, 1, "2026-09-29", |_| {}).await;
        assert_eq!(r.rows.len(), 6);
        assert!(r.rows[0].passed && r.rows[1].passed, "{:?}", &r.rows[..2]);
        assert!(r.rows[3..].iter().all(capped), "{:?}", r.rows);
        // The cap left B and C half measured: no saving is claimed, and the
        // capped runs count neither as passes nor as failures.
        assert!(r.stopped_at_cap());
        assert!(
            r.summary.starts_with("no comparison: stopped at the cap"),
            "{}",
            r.summary
        );
        assert!(
            r.summary.contains("stopped at the call cap 5 after 3 runs"),
            "{}",
            r.summary
        );
        assert_eq!(r.passes(BenchConfig::Full), (1, 1), "only A's full run");
        // A configuration whose every row the cap took keeps its column.
        let mut only_capped = r.clone();
        for row in &mut only_capped.rows {
            if row.config == BenchConfig::Full {
                row.error = Some(BUDGET_ERROR.to_string());
            }
        }
        assert!(!only_capped.has(BenchConfig::Full));
        assert!(
            only_capped.markdown().contains("| full tokens |"),
            "{}",
            only_capped.markdown()
        );
        // Neither the headline nor any row claims a saving.
        let md = r.markdown();
        assert!(md.contains("**no comparison: stopped at the cap"), "{md}");
        assert!(!md.contains("% fewer") && !md.contains("% more"), "{md}");
        assert!(md.contains("| – | – |"), "{md}");
        assert!(
            md.contains("stopped at the call cap 5 after 3 runs"),
            "{md}"
        );
    }

    /// Every fixture's check fails as shipped and passes with its reference
    /// patch. Needs cargo, python3, node and git and compiles eight crates,
    /// so it is ignored by default: `cargo test -p govrun -- --ignored`. A
    /// missing tool skips its task locally and fails the test under CI.
    #[cfg(unix)]
    #[test]
    #[ignore = "compiles every fixture; run with --ignored"]
    fn fixture_checks_fail_before_and_pass_after_the_reference_patch() {
        let have = |cmd: &str| {
            Proc::new(cmd)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        for t in tasks {
            let needs = if t.check.starts_with("python3") {
                "python3"
            } else if t.check.starts_with("node") {
                "node"
            } else {
                "cargo"
            };
            if !have(needs) {
                assert!(
                    std::env::var_os("CI").is_none(),
                    "{}: {needs} not found (required under CI)",
                    t.name
                );
                eprintln!("skip {}: {needs} not found", t.name);
                continue;
            }
            let scratch = Scratch::new(&t.name, BenchConfig::Baseline, 99).unwrap();
            let ws = scratch.ws();
            let target = scratch.root.join("target");
            let fx = bench_dir().join("fixtures").join(&t.fixture);
            copy_fixture(&fx, &ws).unwrap();
            git(&ws, &["init", "-q"]).unwrap();
            git(&ws, &["add", "-A"]).unwrap();
            git(&ws, &["commit", "-qm", "fixture"]).unwrap();
            let before = check(&ws, &target, &t.check);
            assert!(
                matches!(before, CheckOutcome::Failed(_)),
                "{}: check does not fail cleanly before the task: {before:?}",
                t.name
            );
            let patch = fx.join("reference.patch");
            git(&ws, &["apply", &patch.to_string_lossy()]).unwrap();
            let after = check(&ws, &target, &t.check);
            assert_eq!(after, CheckOutcome::Passed, "{}: after the patch", t.name);
        }
    }

    #[cfg(unix)]
    fn scripted_from(responses: Vec<(Vec<Block>, StopReason)>) -> Arc<Scripted> {
        let model = govrun_provider::Catalog::bundled()
            .get(DEFAULT_MODEL)
            .unwrap()
            .clone();
        let script = responses
            .into_iter()
            .map(|(blocks, stop)| Response {
                usage_reported: true,
                blocks,
                stop,
                usage: Usage {
                    input: 500,
                    output: 20,
                    cache_read: 0,
                    cache_write: 0,
                },
                model: model.id.clone(),
            })
            .collect();
        Arc::new(Scripted {
            script: Mutex::new(script),
            model,
            requests: Mutex::new(Vec::new()),
        })
    }

    #[cfg(unix)]
    fn said(t: &str) -> (Vec<Block>, StopReason) {
        (vec![Block::Text(t.into())], StopReason::EndTurn)
    }

    #[cfg(unix)]
    fn call(id: &str, name: &str, input: serde_json::Value) -> (Vec<Block>, StopReason) {
        (
            vec![Block::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
            StopReason::ToolUse,
        )
    }

    #[cfg(unix)]
    fn env_with(
        fake: Arc<Scripted>,
        approach: Approach,
        retry: u32,
        record: Option<PathBuf>,
    ) -> RunEnv {
        RunEnv {
            bench_dir: bench_dir(),
            model: DEFAULT_MODEL.into(),
            provider: "anthropic".into(),
            providers: Arc::new(move |_: &ModelInfo| Ok(fake.clone() as Arc<dyn Provider>)),
            window: None,
            cap: None,
            approach,
            retry,
            record,
            held_out: Vec::new(),
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn bench_approach_and_retry_arms_are_recorded_and_grouped_by_model() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let mut task = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        task.name = "fix-bug-approach".into();
        let fix = serde_json::json!({
            "path": "src/lib.rs",
            "old": "saturating_sub(n + 1)",
            "new": "saturating_sub(n)",
        });
        // Attempt 1: the source edit comes before any test, so test-first
        // answers it and never runs it; five turns end with the check
        // failing. Attempt 2 (fresh): the test run (its arguments sent as
        // text, repaired), then the fix.
        let mut script = vec![call("a1", "edit", fix.clone()), said("done")];
        script.extend((0..4).map(|_| said("done")));
        script.extend([
            call(
                "b1",
                "bash",
                serde_json::Value::String(r#"{"command": "cargo test -q"}"#.into()),
            ),
            call("b2", "edit", fix.clone()),
            said("Fixed."),
        ]);
        let fake = scripted_from(script);
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("run.record.jsonl");
        let env = env_with(fake.clone(), Approach::TestFirst, 1, Some(record.clone()));
        let r = run_all(
            &env,
            &[task.clone()],
            &[BenchConfig::Baseline],
            1,
            "2026-10-21",
            |_| {},
        )
        .await;
        assert_eq!(r.rows.len(), 2, "{:#?}", r.rows);
        let (a, b) = (&r.rows[0], &r.rows[1]);
        assert!(!a.passed && a.error.is_none(), "{a:?}");
        assert!(b.passed, "{b:?}");
        for (row, n) in [(a, 1), (b, 2)] {
            assert_eq!(
                (
                    row.model.as_str(),
                    row.approach.as_str(),
                    row.attempt,
                    row.retries
                ),
                (DEFAULT_MODEL, "test-first", n, 1)
            );
        }
        // The check ran first both times, and after the edit batch.
        assert_eq!((a.mid_checks, b.mid_checks), (1, 2));
        assert_eq!((a.format_failures, a.repairs), (0, 0));
        assert_eq!((b.format_failures, b.repairs), (1, 1));
        // The refused edit never ran: it is a failed call of attempt 1.
        assert!(a.failed_calls >= 1);
        // The run's record: one row per attempt.
        let rows = govrun_learn::record::load_file(&record);
        let got: Vec<(u32, &str, &str, Option<&str>)> = rows
            .iter()
            .map(|x| {
                (
                    x.attempt,
                    x.approach.as_str(),
                    x.check.as_str(),
                    x.task.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (1, "test-first", "failed", Some("fix-bug-approach")),
                (2, "test-first", "passed", Some("fix-bug-approach")),
            ]
        );
        assert!(
            rows.iter()
                .all(|x| x.source == "bench" && x.model == DEFAULT_MODEL)
        );

        // `plain`: repair off. The same text arguments are a format failure,
        // answered with the schema and never run.
        let mut one = task.clone();
        one.name = "fix-bug-plain".into();
        one.max_turns = 1;
        let fake = scripted_from(vec![
            call(
                "c1",
                "bash",
                serde_json::Value::String(r#"{"command": "touch ran.txt"}"#.into()),
            ),
            said("done"),
        ]);
        let env = env_with(fake, Approach::Plain, 0, None);
        let p = run_all(
            &env,
            &[one],
            &[BenchConfig::Baseline],
            1,
            "2026-10-21",
            |_| {},
        )
        .await;
        assert_eq!(p.rows.len(), 1);
        let row = &p.rows[0];
        assert_eq!((row.approach.as_str(), row.attempt), ("plain", 1));
        assert_eq!(
            (row.format_failures, row.repairs, row.mid_checks),
            (1, 0, 0)
        );

        // The report groups the attempts by model and approach.
        let mut all = r.clone();
        all.rows.extend(p.rows.clone());
        all.rows.push(RunRow {
            model: "gpt-oss:20b".into(),
            ..p.rows[0].clone()
        });
        let md = all.markdown();
        assert!(md.contains("## By model and approach"), "{md}");
        let line = |m: &str, a: &str| {
            md.lines()
                .find(|l| l.starts_with(&format!("| {m} | {a} |")))
                .unwrap_or_else(|| panic!("no row {m} {a}: {md}"))
                .to_string()
        };
        let tf = line(DEFAULT_MODEL, "test-first");
        assert!(
            tf.starts_with(&format!(
                "| {DEFAULT_MODEL} | test-first | 2 | 1 | 1 | 1 | 1 | 3 |"
            )),
            "{tf}"
        );
        assert!(line(DEFAULT_MODEL, "plain").contains("| 1 | 0 | 0 | 1 | 0 | 0 |"));
        assert!(line("gpt-oss:20b", "plain").ends_with("| – |"));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn held_out_tasks_never_enter_the_record() {
        let tasks = load_tasks(&bench_dir().join("tasks")).unwrap();
        let base = select_tasks(&tasks, Some("fix-bug")).unwrap().remove(0);
        let train = TaskSpec {
            name: "fix-bug-train".into(),
            ..base.clone()
        };
        let held = TaskSpec {
            name: "fix-bug-held".into(),
            held_out: true,
            ..base.clone()
        };
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("run.record.jsonl");
        let history = dir.path().join("history");
        let env = RunEnv {
            providers: Arc::new(|_: &ModelInfo| Ok(scripted_fix_bug() as Arc<dyn Provider>)),
            held_out: vec![held.name.clone()],
            ..env_with(
                scripted_fix_bug(),
                Approach::Lessons,
                0,
                Some(record.clone()),
            )
        };
        let r = run_all_lessons(
            &env,
            &[train.clone(), held.clone()],
            &[BenchConfig::Baseline],
            1,
            "2026-10-21",
            LessonsMode::On,
            Some(&history),
            |_| {},
        )
        .await;
        assert_eq!(r.rows.len(), 2);
        assert!(r.rows.iter().all(|x| x.passed), "{:#?}", r.rows);
        assert!(r.rows[1].held_out && !r.rows[0].held_out);
        // Only the training task's attempt is in the record.
        let rows = govrun_learn::record::load_file(&record);
        let names: Vec<Option<&str>> = rows.iter().map(|x| x.task.as_deref()).collect();
        assert_eq!(names, [Some("fix-bug-train")]);
        // Nor in the lessons history the next runs read.
        let logs = |t: &str| {
            std::fs::read_dir(history.join(t).join("baseline").join("sessions"))
                .map(|d| d.count())
                .unwrap_or(0)
        };
        assert_eq!((logs("fix-bug-train"), logs("fix-bug-held")), (1, 0));
        // Asserted by task name too: a row of a held-out name is refused
        // whatever the task says about itself.
        let not_flagged = TaskSpec {
            held_out: false,
            ..held.clone()
        };
        record_row(&env, &not_flagged, &r.rows[0]).unwrap();
        assert_eq!(govrun_learn::record::load_file(&record).len(), 1);
    }
}
