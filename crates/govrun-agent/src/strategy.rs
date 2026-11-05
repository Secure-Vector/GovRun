//! The context strategist wired into the tool loop: before each call the
//! harness builds a [`Situation`] from what it knows, asks
//! [`govrun_strategy::decide`], and applies the decision (select, write,
//! compress, isolate); before each model call it asks
//! [`govrun_strategy::decide_before_model_call`]. Every applied decision is
//! a muted transcript row, a `strategy` session-log line, a `ContextUsage`
//! row when tokens changed, and a counter for the drawer and `/context`.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use govrun_context::{EntryKind, Layer, SPILL_DIR, reserve_for};
use govrun_strategy::{
    BashRecord, Decision, LedgerStats, LineRange, Mode, ReadRecord, Reason, Residence,
    SessionStats, Shape, Situation, Strategy, StrategyPolicy, ToolCallView, decide,
    decide_before_model_call, estimate_tokens, finish_search_line, is_read_only, take_override,
};
use govrun_tools::{ToolCall, ToolOutcome};
use serde_json::{Value, json};

use crate::observer::NoteKind;
use crate::session::SessionLine;
use crate::{Agent, DEFAULT_MAX_OUTPUT};

/// Decisions kept for `/context`.
const LAST_KEPT: usize = 10;
/// Tokens of a spilled result kept in context as a preview.
const SPILL_PREVIEW_CHARS: usize = 4_000;
/// The verdict a result served from context carries through the gate.
pub const SERVED: &str = "served from context";

/// Parses `[context]` from `.govrun/policy.toml` text: `strategy = "auto" |
/// "advise" | "off"` plus the thresholds (`outline_over_tokens`,
/// `reread_stub`, `spill_over_tokens`, `grep_cap`, `isolate_after_calls`,
/// `isolate_after_tokens`, `note_on_pressure_pct`). Missing keys keep their
/// defaults; the result is validated.
pub fn strategy_policy_from_toml(text: &str) -> Result<StrategyPolicy, String> {
    let doc: toml::Table = text
        .parse()
        .map_err(|e| format!("context strategy: policy.toml does not parse: {e}"))?;
    let mut p = StrategyPolicy::default();
    let Some(ctx) = doc.get("context").and_then(|v| v.as_table()) else {
        return Ok(p);
    };
    let int = |k: &str| -> Result<Option<u64>, String> {
        match ctx.get(k) {
            None => Ok(None),
            Some(v) => v
                .as_integer()
                .and_then(|n| u64::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| format!("context strategy: {k} must be a positive integer")),
        }
    };
    if let Some(m) = ctx.get("strategy") {
        p.mode = match m.as_str() {
            Some("auto") => Mode::Auto,
            Some("advise") => Mode::Advise,
            Some("off") => Mode::Off,
            _ => return Err("context strategy: strategy is auto, advise or off".into()),
        };
    }
    if let Some(v) = int("outline_over_tokens")? {
        p.outline_over_tokens = v;
    }
    if let Some(v) = ctx.get("reread_stub") {
        p.reread_stub = v
            .as_bool()
            .ok_or("context strategy: reread_stub is true or false")?;
    }
    if let Some(v) = int("spill_over_tokens")? {
        p.spill_over_tokens = v;
    }
    if let Some(v) = int("grep_cap")? {
        p.grep_cap = v as usize;
    }
    if let Some(v) = int("isolate_after_calls")? {
        p.isolate_after_calls = u32::try_from(v).unwrap_or(u32::MAX);
    }
    if let Some(v) = int("isolate_after_tokens")? {
        p.isolate_after_tokens = v;
    }
    if let Some(v) = int("note_on_pressure_pct")? {
        p.note_on_pressure_pct = u8::try_from(v.min(100)).unwrap_or(100);
    }
    p.validate()?;
    Ok(p)
}

/// `[context]` from `<workspace>/.govrun/policy.toml`: `Ok(None)` when
/// the file or the section is missing.
pub fn load_strategy_policy(workspace: &Path) -> Result<Option<StrategyPolicy>, String> {
    let path = workspace.join(".govrun").join("policy.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("context strategy: {}: {e}", path.display())),
    };
    let has = text
        .parse::<toml::Table>()
        .map(|t| t.contains_key("context"))
        .unwrap_or(true);
    if !has {
        return Ok(None);
    }
    strategy_policy_from_toml(&text).map(Some)
}

/// One applied decision, for `/context`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyEvent {
    pub turn: u32,
    pub strategy: Strategy,
    pub line: String,
    pub saved: u64,
}

/// Per-strategy counters over the session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StrategyStats {
    counts: [u32; 4],
    saved: u64,
    last: VecDeque<StrategyEvent>,
}

impl StrategyStats {
    fn add(&mut self, e: StrategyEvent) {
        let c = &mut self.counts[e.strategy.index()];
        *c = c.saturating_add(1);
        self.saved = self.saved.saturating_add(e.saved);
        if self.last.len() == LAST_KEPT {
            self.last.pop_front();
        }
        self.last.push_back(e);
    }

    pub fn count(&self, s: Strategy) -> u32 {
        self.counts[s.index()]
    }

    /// Estimated tokens saved over the session.
    pub fn saved(&self) -> u64 {
        self.saved
    }

    /// `select 4 · write 1 · compress 6 · isolate 1 · ≈ 61k saved`
    pub fn drawer(&self) -> String {
        let parts: Vec<String> = Strategy::ALL
            .iter()
            .map(|s| format!("{} {}", s.as_str(), self.count(*s)))
            .collect();
        format!(
            "{} · ≈ {} saved",
            parts.join(" · "),
            govrun_core::tokens_text(self.saved)
        )
    }

    /// The last `n` decisions, oldest first (at most ten are kept).
    pub fn last(&self, n: usize) -> Vec<StrategyEvent> {
        let skip = self.last.len().saturating_sub(n);
        self.last.iter().skip(skip).cloned().collect()
    }
}

/// What the loop does with one call.
#[derive(Debug, Clone)]
pub(crate) enum Plan {
    Pass,
    /// Do not run; the gate still sees the call.
    Serve {
        text: String,
        why: Reason,
    },
    /// Run the call's gate, answer with the file's outline.
    Outline {
        why: Reason,
    },
    /// A different call runs under the original id.
    Rewritten {
        why: Reason,
    },
    /// Run, then shape the result.
    Shape {
        shapes: Vec<Shape>,
        why: Reason,
    },
    /// Run, then append the note.
    Advise {
        note: String,
        why: Reason,
    },
    /// The call became an `agent` call.
    Isolated {
        why: Reason,
    },
    /// Advise mode: the result runs unshaped; the shape's line is a note.
    AdviseShape {
        why: Reason,
    },
}

impl Plan {
    pub(crate) fn why(&self) -> Option<&Reason> {
        match self {
            Plan::Pass => None,
            Plan::Serve { why, .. }
            | Plan::Outline { why }
            | Plan::Rewritten { why }
            | Plan::Shape { why, .. }
            | Plan::Advise { why, .. }
            | Plan::Isolated { why }
            | Plan::AdviseShape { why } => Some(why),
        }
    }
}

/// Whether one more child agent fits under the team's depth limit.
pub type DepthCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// The strategist's state for one session.
#[derive(Default)]
pub(crate) struct StrategyState {
    /// The team's depth check, when the team installed one.
    pub(crate) depth_check: Option<DepthCheck>,
    pub(crate) session: SessionStats,
    /// Call id of each record in `session.reads`, same order.
    read_ids: Vec<String>,
    pub(crate) stats: StrategyStats,
}

/// Length and modification time folded together.
fn stamp_of(path: &Path) -> Option<u64> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some(m.len().rotate_left(32) ^ mtime)
}

fn one_line(call: &ToolCall) -> String {
    let arg = ["path", "pattern", "command"]
        .iter()
        .find_map(|k| call.input.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    format!("{} {}", call.name, arg.chars().take(80).collect::<String>())
}

/// The lines a read result actually shows, from its header (`file: p,
/// lines: a-b, total: n`): `None` for the whole file, else the range;
/// plus the file's line count. `None` when there is no header (an error).
/// An outline, a window or a byte cap shows only `a-b`, never more.
fn shown_range(text: &str) -> Option<(Option<LineRange>, Option<u32>)> {
    let first = text.lines().next()?;
    let pairs = govrun_toon::decode_inline(first).ok()?;
    let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| v);
    let lines = get("lines")?;
    let lines = match lines {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let total = get("total")
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    let (a, b) = lines.split_once('-')?;
    let (a, b): (u32, u32) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    if b == 0 {
        return None;
    }
    let range = if a <= 1 && Some(b) == total {
        None
    } else {
        Some(LineRange::new(a, Some(b))?)
    };
    Some((range, total))
}

/// A grep or glob result, decoded from its TOON form.
struct SearchCount {
    /// Rows shown.
    shown: usize,
    /// Rows the tool itself left out and counted (`more`).
    tool_more: usize,
}

impl SearchCount {
    fn total(&self) -> usize {
        self.shown + self.tool_more
    }
}

/// Rows in a grep (`matches` + `wide`) or glob (`paths`, or the files of
/// `dirs`) result, and what the tool counted past its own cap.
fn search_rows(tool: &str, text: &str) -> Option<SearchCount> {
    let v = govrun_toon::decode(text.trim_end()).ok()?;
    let len = |k: &str| v.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    let more = v.get("more").and_then(Value::as_u64).unwrap_or(0) as usize;
    match tool {
        "grep" => Some(SearchCount {
            shown: len("matches") + len("wide"),
            tool_more: 0,
        }),
        "glob" if v.get("dirs").is_some() => Some(SearchCount {
            shown: v["dirs"]
                .as_array()?
                .iter()
                .map(|d| d.get("files").and_then(Value::as_array).map_or(0, Vec::len))
                .sum(),
            tool_more: more,
        }),
        "glob" => Some(SearchCount {
            shown: len("paths"),
            tool_more: more,
        }),
        _ => None,
    }
}

/// Keeps the first `cap` rows of a grep or glob result, re-encoded so the
/// header counts are the kept rows and the tool's own trailers (`capped`,
/// `stopped`, `more`) stay. A `… N more` line counts everything left out,
/// what the tool dropped included; there is none when nothing was cut.
/// Returns the text and the total row count.
fn cap_search(tool: &str, text: &str, cap: usize) -> Option<(String, usize)> {
    let count = search_rows(tool, text)?;
    let total = count.total();
    if count.shown <= cap {
        return Some((text.to_string(), total));
    }
    let mut v = govrun_toon::decode(text.trim_end()).ok()?;
    let mut left = cap;
    let mut take = |arr: &mut Vec<Value>| {
        let keep = arr.len().min(left);
        arr.truncate(keep);
        left -= keep;
    };
    match tool {
        "grep" => {
            for k in ["matches", "wide"] {
                if let Some(a) = v.get_mut(k).and_then(Value::as_array_mut) {
                    take(a);
                }
            }
            if v.get("wide")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
                && let Some(m) = v.as_object_mut()
            {
                m.remove("wide");
            }
        }
        _ => {
            if let Some(dirs) = v.get_mut("dirs").and_then(Value::as_array_mut) {
                for d in dirs.iter_mut() {
                    if let Some(f) = d.get_mut("files").and_then(Value::as_array_mut) {
                        take(f);
                    }
                }
                dirs.retain(|d| {
                    d.get("files")
                        .and_then(Value::as_array)
                        .is_some_and(|f| !f.is_empty())
                });
            } else if let Some(p) = v.get_mut("paths").and_then(Value::as_array_mut) {
                take(p);
            }
        }
    }
    let removed = count.shown - cap;
    let rest = removed + count.tool_more;
    if tool == "glob"
        && let Some(m) = v.as_object_mut()
    {
        m.insert("more".into(), Value::from(rest));
    }
    let tool_capped = v.get("capped").is_some();
    let mut out = govrun_toon::to_toon(&v);
    out.push_str(&format!(
        "\n… {rest}{} more; narrow the pattern or the path",
        if tool_capped { "+" } else { "" }
    ));
    Some((out, total))
}

impl Agent {
    /// The strategist runs: context strategies on and the policy not off.
    pub(crate) fn strategy_on(&self) -> bool {
        self.cfg.context_strategies && self.cfg.strategy.mode != Mode::Off
    }

    /// The team installs its depth check here, so the strategist only
    /// isolates when a child would fit under `max_depth`.
    pub fn set_isolate_depth_check(&mut self, check: DepthCheck) {
        self.strategy.depth_check = Some(check);
    }

    /// Per-strategy counters and the last ten decisions (`/context`, the
    /// drawer's CONTEXT STRATEGY section).
    pub fn strategy_stats(&self) -> StrategyStats {
        self.strategy.stats.clone()
    }

    fn workspace_root(&self) -> PathBuf {
        govrun_sense::brief::canonical(&self.cfg.workspace)
    }

    pub(crate) fn strategy_turn_start(&mut self, turn: u32) {
        let notes = self.notes().len() as u32;
        let agent_tool = self.toolbox.get("agent").is_some();
        let depth = self.strategy.depth_check.as_ref().is_none_or(|f| f());
        let s = &mut self.strategy.session;
        s.turn = turn;
        s.calls_this_turn = 0;
        s.read_only_streak = 0;
        s.read_only_streak_tokens = 0;
        s.streak_calls.clear();
        s.isolated_this_turn = false;
        s.notes = notes;
        s.notes_at_turn_start = notes;
        s.agent_tool = agent_tool;
        // Without the team's check, a failed spawn falls back to the call.
        s.depth_allows = depth;
    }

    pub(crate) fn ledger_stats(&self) -> LedgerStats {
        let b = *self.ledger.budget();
        let l4 = self
            .ledger
            .entries()
            .iter()
            .filter(|e| e.layer == Layer::LiveToolResults)
            .map(|e| u64::from(e.tokens))
            .sum();
        LedgerStats {
            used: u64::from(self.ledger.request_tokens()),
            window: u64::from(b.window),
            soft_cap_pct: b.soft_cap_pct,
            reserve: u64::from(reserve_for(
                b.window,
                self.model.clamp_output(DEFAULT_MAX_OUTPUT),
            )),
            l4_tokens: l4,
            last_compaction_turn: None,
            compactions: self.compactions_run,
        }
    }

    /// Where each earlier read's result lives now, from the ledger.
    fn refresh_residence(&mut self) {
        for (rec, id) in self
            .strategy
            .session
            .reads
            .iter_mut()
            .zip(&self.strategy.read_ids)
        {
            let entry = self.ledger.entries().iter().find(|e| match &e.kind {
                EntryKind::ToolResult { call_id, .. } | EntryKind::Stub { call_id, .. } => {
                    call_id == id
                }
                _ => false,
            });
            rec.residence = match entry.map(|e| (&e.kind, e.source.as_deref())) {
                // Trimmed to head and tail on the way in: the middle was
                // never shown, so nothing is served from it and a re-read
                // runs as asked, with the model's own range.
                Some((EntryKind::ToolResult { .. }, Some(src))) if src.starts_with("spill ") => {
                    Residence::Dropped
                }
                Some((EntryKind::ToolResult { .. }, _)) => Residence::Live,
                Some((EntryKind::Stub { handle, .. }, _)) => Residence::Spilled {
                    path: PathBuf::from(self.ledger.spill_path(&handle.key)),
                    range: None,
                    tokens: handle.bytes.div_ceil(4),
                },
                _ => Residence::Dropped,
            };
        }
    }

    /// The brief Command entry a bash command is, when it is one.
    fn command_match(&self, cmd: &str) -> Option<String> {
        let c = self.harness.as_ref()?.commands.clone();
        let cmd = cmd.trim();
        [
            ("fmt", c.fmt),
            ("lint", c.lint),
            ("typecheck", c.typecheck),
            ("test", c.test),
        ]
        .into_iter()
        .find(|(_, v)| v.as_deref().map(str::trim) == Some(cmd))
        .map(|(k, _)| k.to_string())
    }

    /// Decides every call of one response. Override keys are stripped from
    /// the input the tool sees; the decision of each call sees the streak
    /// the calls before it make.
    pub(crate) fn plan_calls(
        &mut self,
        calls: Vec<ToolCall>,
        last_text: &str,
    ) -> Vec<(ToolCall, ToolCall, Plan)> {
        let ws = self.workspace_root();
        self.refresh_residence();
        if self.strategy.session.read_only_streak == 0 {
            self.strategy.session.last_model_text = last_text.to_string();
        }
        let ledger = self.ledger_stats();
        let policy = self.cfg.strategy.clone();
        let mut out = Vec::with_capacity(calls.len());
        for call in calls {
            let mut input = call.input.clone();
            let over = take_override(&mut input);
            let stripped = ToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                input,
            };
            let mut view = ToolCallView {
                id: call.id.clone(),
                tool: call.name.clone(),
                input: stripped.input.clone(),
                size_tokens: None,
                command_match: None,
                stamp: None,
            };
            if call.name == "read"
                && let Some(p) = stripped.input.get("path").and_then(Value::as_str)
            {
                let abs = ws.join(p);
                view.size_tokens = std::fs::metadata(&abs).ok().map(|m| m.len().div_ceil(4));
                view.stamp = stamp_of(&abs);
            }
            if call.name == "bash"
                && let Some(cmd) = stripped.input.get("command").and_then(Value::as_str)
            {
                view.command_match = self.command_match(cmd);
            }
            let decision = decide(&Situation {
                call: &view,
                session: &self.strategy.session,
                ledger: &ledger,
                precedent: None,
                policy: &policy,
                workspace: &ws,
                override_flag: over,
            });
            let (run, plan) = self.map_decision(stripped.clone(), decision);
            let s = &mut self.strategy.session;
            s.calls_this_turn = s.calls_this_turn.saturating_add(1);
            if is_read_only(&run.name) {
                s.read_only_streak = s.read_only_streak.saturating_add(1);
                s.streak_calls.push(one_line(&run));
            } else {
                s.read_only_streak = 0;
                s.read_only_streak_tokens = 0;
                s.streak_calls.clear();
            }
            out.push((stripped, run, plan));
        }
        out
    }

    /// A decision onto real tools; anything the toolbox cannot do passes.
    fn map_decision(&mut self, call: ToolCall, d: Decision) -> (ToolCall, Plan) {
        match d {
            Decision::Pass | Decision::Compact { .. } => (call, Plan::Pass),
            Decision::ServeStub { text, why } => (call, Plan::Serve { text, why }),
            // Advise mode never modifies a result: the shape becomes a note.
            Decision::RunThenShape { why, .. } if self.cfg.strategy.mode == Mode::Advise => {
                (call, Plan::AdviseShape { why })
            }
            Decision::RunThenShape { shapes, why } => (call, Plan::Shape { shapes, why }),
            Decision::Advise { note, why } => (call, Plan::Advise { note, why }),
            Decision::Rewrite { call: to, why } => match to.tool.as_str() {
                govrun_strategy::OUTLINE_TOOL if call.name == "read" => {
                    (call, Plan::Outline { why })
                }
                name if self.toolbox.get(name).is_some() => (
                    ToolCall {
                        id: call.id,
                        name: to.tool,
                        input: to.input,
                    },
                    Plan::Rewritten { why },
                ),
                // `sense` and any tool not installed: run as asked.
                _ => (call, Plan::Pass),
            },
            Decision::Isolate { task, tools, why } => {
                if self.toolbox.get("agent").is_none() {
                    return (call, Plan::Pass);
                }
                self.strategy.session.isolated_this_turn = true;
                (
                    ToolCall {
                        id: call.id,
                        name: "agent".to_string(),
                        input: json!({ "task": task, "tools": tools, "name": "explore" }),
                    },
                    Plan::Isolated { why },
                )
            }
        }
    }

    /// The outcome a plan answers with instead of running the tool: the
    /// served text, or the outline of the file the gate allowed.
    pub(crate) async fn preset(&self, plan: &Plan, path: Option<&Path>) -> Option<ToolOutcome> {
        let text = match plan {
            Plan::Serve { text, why } => format!("{}\n{text}", why.line),
            Plan::Outline { why } => {
                let path = path?.to_path_buf();
                let max = self.toolbox.limits().read_max_bytes as u64;
                let body = tokio::task::spawn_blocking(move || {
                    // The read tool's own size limit applies here too.
                    if std::fs::metadata(&path).ok()?.len() > max {
                        return None;
                    }
                    let text = std::fs::read_to_string(&path).ok()?;
                    let ext = path
                        .extension()
                        .map(|e| e.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let syms = govrun_tools::outline::symbols(&ext, &text);
                    (!syms.is_empty()).then(|| govrun_tools::outline::toon(&ext, &text))
                })
                .await
                .ok()??;
                let hint = why.hint.as_deref().unwrap_or("");
                format!("{}\n{}\n{hint}", why.line, body.trim_end())
            }
            _ => return None,
        };
        let (text, redactions) = govrun_tools::secrets::redact(&text);
        Some(ToolOutcome {
            summary: plan.why().map(|w| w.line.clone()).unwrap_or_default(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: std::time::Duration::ZERO,
            redactions,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }

    /// Shapes a result that ran under a plan; returns the tokens it saved
    /// (for a shape) or the decision's estimate.
    pub(crate) fn shape(
        &self,
        call: &ToolCall,
        plan: &mut Plan,
        out: &mut ToolOutcome,
        spill: &dyn govrun_context::SpillStore,
    ) -> u64 {
        let before = estimate_tokens(&out.text);
        match plan {
            Plan::Pass | Plan::Serve { .. } | Plan::Outline { .. } => {}
            Plan::Rewritten { why } | Plan::Isolated { why } => {
                out.text = format!("{}\n{}", why.line, out.text);
            }
            Plan::Advise { note, .. } => {
                out.text = format!("{}\n{note}", out.text);
            }
            Plan::AdviseShape { why } => {
                if let Some(c) = search_rows(&call.name, &out.text) {
                    let cap = self.cfg.strategy.grep_cap;
                    finish_search_line(why, &call.name, c.total(), cap);
                }
                out.text = format!("{}\n{}", out.text.trim_end(), why.line);
                return 0;
            }
            Plan::Shape { shapes, why } => {
                for s in shapes.iter() {
                    match s {
                        Shape::Cap(n) => {
                            if let Some((text, rows)) = cap_search(&call.name, &out.text, *n) {
                                finish_search_line(why, &call.name, rows, *n);
                                out.text = text;
                            } else {
                                finish_search_line(why, &call.name, 0, *n);
                            }
                        }
                        Shape::Spill => {
                            if out.text.chars().count() > SPILL_PREVIEW_CHARS {
                                let h = spill.put(&call.id, &out.text);
                                let preview: String =
                                    out.text.chars().take(SPILL_PREVIEW_CHARS).collect();
                                out.text = format!(
                                    "{preview}\n… full output: read {}",
                                    self.ledger.spill_path(&h.key)
                                );
                            }
                        }
                        // Results are TOON already; summaries are the sensors' job.
                        Shape::Encode(_) | Shape::Summarise(_) => {}
                    }
                }
                out.text = format!("{}\n{}", why.line, out.text);
                return before.saturating_sub(estimate_tokens(&out.text));
            }
        }
        plan.why().map_or(0, |w| w.saved_estimate)
    }

    /// Updates what the strategist knows after a call finished.
    pub(crate) fn strategy_after_call(
        &mut self,
        original: &ToolCall,
        ran: &ToolCall,
        plan: &Plan,
        ok: bool,
        out: Option<&ToolOutcome>,
    ) {
        let ws = self.workspace_root();
        let tokens = self
            .ledger
            .entries()
            .iter()
            .rev()
            .find(|e| {
                matches!(&e.kind, EntryKind::ToolResult { call_id, .. } | EntryKind::Stub { call_id, .. } if *call_id == ran.id)
            })
            .map_or(0, |e| u64::from(e.tokens));
        let s = &mut self.strategy.session;
        if is_read_only(&ran.name) {
            s.read_only_streak_tokens = s.read_only_streak_tokens.saturating_add(tokens);
        }
        if !ok {
            return;
        }
        // A real read of the file (not an outline, not served, not a spill).
        if original.name == "read"
            && ran.name == "read"
            && matches!(plan, Plan::Pass | Plan::Advise { .. })
            && let Some(p) = ran.input.get("path").and_then(Value::as_str)
            && let Some((range, lines)) = out.and_then(|o| shown_range(&o.text))
        {
            let abs = ws.join(p);
            s.reads.push(ReadRecord {
                path: PathBuf::from(p),
                range,
                turn: s.turn,
                tokens,
                edited_since: false,
                residence: Residence::Live,
                stamp: stamp_of(&abs),
                lines,
            });
            self.strategy.read_ids.push(ran.id.clone());
        }
        if let Some(o) = out {
            for f in &o.files_touched {
                for r in s.reads.iter_mut() {
                    if govrun_strategy::same_path(&ws, &r.path, f) {
                        r.edited_since = true;
                    }
                }
            }
            if ran.name == "bash"
                && let Some(cmd) = ran.input.get("command").and_then(Value::as_str)
            {
                s.bash_runs.push(BashRecord {
                    cmd: cmd.to_string(),
                    cwd: ran
                        .input
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    tokens: estimate_tokens(&o.text),
                    spilled: o.text.contains(SPILL_DIR),
                });
            }
        }
        if ran.name == crate::note_tool::NOTE_TOOL {
            s.notes = s.notes.saturating_add(1);
        }
    }

    /// One applied decision: the muted row, the session-log line, the
    /// `ContextUsage` row when tokens changed, the counters.
    /// `count` is false when another source (a compaction) already
    /// counted the saving in the session's savings ledger.
    pub(crate) async fn record_strategy(
        &mut self,
        turn: u32,
        why: &Reason,
        saved: u64,
        count: bool,
    ) {
        // Select, compress and isolate decisions keep tokens out of the
        // request; a write (a note to the model) saves nothing itself.
        if count && saved > 0 && why.strategy != Strategy::Write {
            self.count_saving(govrun_core::savings::SavingSource::Strategist, saved, None);
        }
        self.observer.note(NoteKind::Compaction, &why.line);
        self.log(SessionLine::Strategy {
            turn,
            strategy: why.strategy.as_str().to_string(),
            line: why.line.clone(),
            saved,
        })
        .await;
        if saved > 0 {
            self.audit_context_usage().await;
        }
        self.strategy.stats.add(StrategyEvent {
            turn,
            strategy: why.strategy,
            line: why.line.clone(),
            saved,
        });
    }

    /// The write strategy under pressure: a note to the model, in the
    /// tail of the conversation, once per compaction cycle.
    pub(crate) fn pressure_note(&mut self, note: &str) {
        self.ledger.push(
            Layer::RecentWindow,
            EntryKind::Sensor {
                tool: "strategy".to_string(),
            },
            note,
            None,
        );
        self.strategy.session.pressure_noted_at = Some(self.compactions_run);
    }

    /// The decisions before a model call.
    pub(crate) fn before_call_decisions(&self) -> Vec<Decision> {
        decide_before_model_call(
            &self.ledger_stats(),
            &self.strategy.session,
            &self.cfg.strategy,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drawer_line_and_the_last_ten() {
        let mut s = StrategyStats::default();
        for (i, st) in [
            Strategy::Select,
            Strategy::Select,
            Strategy::Compress,
            Strategy::Write,
            Strategy::Isolate,
        ]
        .into_iter()
        .enumerate()
        {
            s.add(StrategyEvent {
                turn: i as u32,
                strategy: st,
                line: format!("line {i}"),
                saved: 12_000,
            });
        }
        assert_eq!(
            s.drawer(),
            "select 2 · write 1 · compress 1 · isolate 1 · ≈ 60k saved"
        );
        for i in 0..20 {
            s.add(StrategyEvent {
                turn: 9,
                strategy: Strategy::Compress,
                line: format!("more {i}"),
                saved: 0,
            });
        }
        let last = s.last(10);
        assert_eq!(last.len(), 10);
        assert_eq!(last[9].line, "more 19");
        assert_eq!(s.last(3)[0].line, "more 17");
    }

    #[test]
    fn policy_parses_validates_and_defaults() {
        let p = strategy_policy_from_toml("[model]\nwindow = 1\n").unwrap();
        assert_eq!(p, StrategyPolicy::default());
        let p = strategy_policy_from_toml(
            "[context]\nstrategy = \"advise\"\ngrep_cap = 50\noutline_over_tokens = 4000\nreread_stub = false\n",
        )
        .unwrap();
        assert_eq!(p.mode, Mode::Advise);
        assert_eq!(p.grep_cap, 50);
        assert_eq!(p.outline_over_tokens, 4_000);
        assert!(!p.reread_stub);
        assert!(strategy_policy_from_toml("[context]\ngrep_cap = 0\n").is_err());
        assert!(strategy_policy_from_toml("[context]\nstrategy = \"maybe\"\n").is_err());
        assert!(strategy_policy_from_toml("[context]\ngrep_cap = -3\n").is_err());
    }

    #[test]
    fn capping_keeps_trailers_and_counts_everything_left_out() {
        let grep = govrun_toon::to_toon(&json!({
            "matches": [
                {"file": "a", "line": 1, "text": "x"},
                {"file": "a", "line": 2, "text": "y"},
                {"file": "b", "line": 3, "text": "z"}
            ],
            "capped": 3,
            "stopped": "time cap 5 s"
        }));
        let (text, rows) = cap_search("grep", &grep, 2).unwrap();
        assert_eq!(rows, 3);
        assert!(text.contains("matches[2]{file,line,text}:"), "{text}");
        assert!(text.contains("capped: 3") && text.contains("stopped: time cap 5 s"));
        assert!(text.ends_with("… 1+ more; narrow the pattern or the path"));
        // Under the cap nothing changes and no "more" line appears.
        let glob = govrun_toon::to_toon(&json!({"paths": ["a", "b"]}));
        assert_eq!(cap_search("glob", &glob, 5).unwrap(), (glob.clone(), 2));
        // The tool's own `more` counts toward the remainder.
        let glob = govrun_toon::to_toon(&json!({"paths": ["a", "b", "c"], "more": 10}));
        let (text, rows) = cap_search("glob", &glob, 1).unwrap();
        assert_eq!(rows, 13);
        assert!(text.contains("more: 12"), "{text}");
        assert!(text.ends_with("… 12 more; narrow the pattern or the path"));
    }
}
