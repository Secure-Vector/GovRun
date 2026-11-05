//! The view's tasks: what the rail lists, fed from each task's audit file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use govrun_core::{EngineId, Event, EventKind, FinishReason, Severity, VerdictKind, Visibility};
use uuid::Uuid;

use crate::owned::OwnedPty;

/// A task file with no `TaskFinished` modified this recently belongs to a
/// govrun process that is still running it.
pub const ELSEWHERE_FRESH: Duration = Duration::from_secs(10 * 60);
/// No PTY output for this long marks an owned task idle.
pub const IDLE_AFTER: Duration = Duration::from_secs(2);
/// The most tasks the rail lists.
pub const RAIL_CAP: usize = 50;

/// Where a task is in its life, as far as this view can tell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaskState {
    /// Launched by this view and producing output.
    Running { since: Instant },
    /// Launched by this view, no output for [`IDLE_AFTER`].
    Idle { since: Instant },
    /// Exited. `exit_code` is `None` when no code was recorded.
    Finished {
        exit_code: Option<i32>,
        at: DateTime<Utc>,
    },
    /// Running under another govrun process.
    Elsewhere,
}

/// One detection flag raised during a task.
#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    pub severity: Severity,
    pub rule: String,
    pub what: String,
}

/// The `rule` of a safety floor hit's `Flag` row (its `what` reads
/// `block · <category>: <reason>` or `ask · <category>: <reason>`); the
/// gate's `govrun_govern::FLOOR_RULE`.
pub const FLOOR_RULE: &str = "floor";

/// The `rule` of the `Flag` row saying auto-approve is `on` or `off`; the
/// gate's `govrun_govern::AUTO_APPROVE_RULE`. It is a setting, not a
/// flag: the view keeps it out of the flag counts.
pub const AUTO_APPROVE_RULE: &str = "auto_approve";

/// The `answer` of the `AskResolved` row (and the `rule` of the `allow`
/// verdict after it) for an ask auto-approve answered; the gate's
/// `govrun_govern::AUTO_RULE`. No `Ask` row came before it.
pub const AUTO_RULE: &str = "auto";

/// One floor hit as the governance column rows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloorRow {
    /// The category's name (`secret-exfiltration`).
    pub category: String,
    /// `blocked` (Block tier), `asked` (Ask tier), or `flagged` (an Ask
    /// tier hit on a command the user ran: nobody was asked).
    pub word: &'static str,
}

impl FloorRow {
    /// `floor · <category> · blocked`, `… · asked` or `… · flagged`.
    pub fn text(&self) -> String {
        format!("floor · {} · {}", self.category, self.word)
    }

    /// The Block tier: the call was refused.
    pub fn blocked(&self) -> bool {
        self.word == "blocked"
    }
}

/// A floor `Flag` row's `what` (`block · <category>: <reason>`, `ask ·
/// …`, or `flag · …` for a command the user ran) as a
/// [`FloorRow`]; `None` for any other shape.
pub fn floor_row(what: &str) -> Option<FloorRow> {
    let (tier, rest) = what.split_once(" · ")?;
    let category = rest.split_once(": ").map_or(rest, |(c, _)| c).trim();
    let word = match tier {
        "block" => "blocked",
        "ask" => "asked",
        "flag" => "flagged",
        _ => return None,
    };
    let kebab =
        !category.is_empty() && category.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    kebab.then(|| FloorRow {
        category: category.to_string(),
        word,
    })
}

/// A task in the rail.
pub struct ViewTask {
    pub id: Uuid,
    /// The agent's name (see [`govrun_core::default_agent_name`]).
    pub name: String,
    /// The workspace the agent runs in, from its `TaskStarted`.
    pub cwd: PathBuf,
    /// The workspace's checked-out branch, read from `.git/HEAD` when the
    /// record was loaded (the live git state comes from [`crate::git`]).
    pub branch: Option<String>,
    pub engine: EngineId,
    pub model: String,
    /// The decision model beside the LLM, learned from the task's
    /// `Decision` rows: the column and footer show `<llm> + <decision>`.
    pub decision: Option<String>,
    /// The harness's decision slot from its `DecisionSlot` rows (the pick,
    /// before any call): `Some(None)` is no decision model. Wins over
    /// [`ViewTask::decision`].
    pub decision_slot: Option<Option<String>>,
    pub state: TaskState,
    /// Only for tasks this process launched.
    pub owned: Option<OwnedPty>,
    pub screen: Option<Arc<Mutex<vt100::Parser>>>,
    /// Every event read from the audit file so far, in order.
    pub events: Vec<Event>,
    pub spend_usd: f64,
    /// `allow` verdicts recorded. A tool call with no verdict is not an
    /// allow: nothing decided it.
    pub allow: u32,
    /// Tool calls recorded.
    pub tool_calls: u32,
    pub deny: u32,
    pub ask: u32,
    pub flags: Vec<Flag>,
    pub audit_path: PathBuf,
    pub audit_offset: u64,
    pub visibility: Visibility,
    pub started_at: Option<DateTime<Utc>>,
    /// A `TaskFinished` was read from the audit file.
    pub finish_recorded: bool,
    /// The `TaskFinished` exit code, when recorded.
    pub recorded_exit: Option<i32>,
    /// Launch order, for owned tasks.
    pub seq: u64,
    /// When another process last wrote the audit file (tasks not owned).
    pub last_write: Option<SystemTime>,
    /// A SecureVector Guard plugin is wired into the engine, so govrun
    /// only observes (the app's plugin enforces).
    pub guard_plugin: bool,
    /// App verdicts were active when this view launched the task. `None`
    /// for tasks known only from their audit file.
    pub enforced: Option<bool>,
    /// `enforced` came from how this launcher took the session in (an
    /// adopted harness, before its own `TaskStarted`): the session's own
    /// record replaces it.
    pub enforced_preset: bool,
    /// Model calls recorded; spend is unknown while this is zero.
    pub model_calls: u32,
    /// The govrun process that launched the task (from `TaskStarted`).
    pub owner_pid: Option<u32>,
    /// `x` or quit stopped this agent.
    pub stopped_by_user: bool,
    /// The launching govrun is gone and no finish was recorded.
    pub orphaned: bool,
    /// The first line of a harness prompt the engine is waiting on.
    pub waiting: Option<String>,
    /// Tools whose `ToolCallStarted` has no `ToolCall` yet, oldest first,
    /// with their summaries: calls still running, or cut off.
    pub running: Vec<(String, String)>,
    /// Why the task ended, from its recorded `TaskFinished`.
    pub finish_reason: Option<FinishReason>,
    /// When the recorded `TaskFinished` was written.
    pub finished_at: Option<DateTime<Utc>>,
    /// How many app tool-permission rules applied when this view launched
    /// the task; `None` when unknown (not launched here, or standalone).
    pub app_rules: Option<usize>,
    /// The effort the view launched a native harness with (`--effort=`),
    /// for the footer's `model · effort · mode`; `None` when not set.
    pub effort: Option<String>,
    /// Started calls a deny verdict closed (they never ran).
    pub blocked_starts: u32,
    /// Launched as the harness's own screen so its setup card could open
    /// (see [`crate::LaunchSpec::setup`]): no start of its own recorded.
    pub setup: bool,
    /// Set once the view forwarded its quit (Ctrl-C twice, or `q`
    /// confirmed) to this native harness as Ctrl-C twice, so the harness
    /// ends itself: `completed` and exit 0 while no turn runs, `stopped by
    /// you` and 130 when one was cut. The finish row then names that
    /// reason (see [`crate::App::launch`]).
    pub quit_keys_sent: Arc<std::sync::atomic::AtomicBool>,
    /// When `x` handed this native harness Ctrl-C twice: after
    /// [`crate::app::QUIT_KEYS_WAIT`] still running, it is stopped with
    /// signals (see [`crate::App::escalate_stops`]).
    pub keys_sent_at: Option<std::time::Instant>,
    /// What [`crate::render::flights`] last read from the audit, keyed by
    /// the event count, the last event's id and liveness, so a frame does
    /// not rescan the whole audit.
    pub flights_cache: std::sync::Mutex<Option<FlightsCache>>,
    /// A harness running in another window, pulled into a tile here
    /// (`a`, or a drag onto the tiles): the tile runs `govrun attach` in
    /// this PTY, one more screen on that harness. Closing it detaches.
    pub attach: Option<crate::owned::OwnedPty>,
    /// Screens showing this harness, as it last answered; 0 unknown.
    pub screens: usize,
    /// The launcher closed with this harness kept running on its other
    /// screens: its finish is the harness's own to record.
    pub kept: bool,
    /// The session of the harness this launcher grew from, in the same
    /// terminal (see [`crate::App::adopt`]): the tile is that session's
    /// first screen, and its start, finish and exit lines are the
    /// harness's own, never this view's.
    pub adopted: bool,
}

/// The key and value [`ViewTask::flights_cache`] holds.
pub type FlightsCache = (
    (usize, Option<Uuid>, bool),
    (
        Option<chrono::DateTime<chrono::Utc>>,
        Vec<crate::render::Flight>,
    ),
);

/// Lines a harness prints when it needs the user: folder trust, tool
/// permission and approval prompts. A live pane that goes quiet with one of
/// these on its last lines is "waiting for you".
pub const PROMPT_PATTERNS: &[&str] = &[
    // Claude Code: folder trust and tool permission.
    "Yes, I trust this folder",
    "Enter to confirm",
    "Do you want to",
    // Codex: directory trust, then approvals.
    "Do you trust the contents of this directory",
    "Yes, continue",
    "Would you like to run",
    "Would you like to make",
    "Yes, proceed",
    // OpenCode permission.
    "Permission required",
    "Allow once",
    "Allow always",
    // Gemini CLI.
    "Allow execution",
    "Apply this change?",
    "Allow for this session",
    // Generic yes/no prompts.
    "(y/n)",
    "[y/N]",
    "[Y/n]",
    "Press Enter to continue",
];

/// The prompt line, if the tail of a screen ends in a harness prompt.
pub fn prompt_line(screen_text: &str) -> Option<String> {
    let tail: Vec<&str> = screen_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let n = tail.len();
    let last = &tail[n.saturating_sub(6)..];
    let hit = last.iter().find(|l| {
        let l = l.to_lowercase();
        PROMPT_PATTERNS
            .iter()
            .any(|p| l.contains(&p.to_lowercase()))
    })?;
    Some(hit.chars().take(80).collect())
}

/// Every state word a task can show, in the rail, the stage tab and
/// foot, CONTEXT & COST, history, the exit lines and `govrun tasks`.
#[cfg_attr(not(test), allow(dead_code))]
pub const STATE_WORDS: &[&str] = &[
    "active",
    "idle",
    "waiting for you",
    "stopped by you",
    "completed",
    "failed",
    "interrupted",
    "orphaned",
];

/// The one state word for a task, from [`STATE_WORDS`]. A task running in
/// another govrun window is active, or idle once quiet; where it runs is a
/// separate tag, not a state.
pub fn state_word(t: &ViewTask) -> String {
    if t.is_live() {
        if t.waiting.is_some() {
            return "waiting for you".to_string();
        }
        return match t.state {
            TaskState::Idle { .. } => "idle".to_string(),
            _ => "active".to_string(),
        };
    }
    match t.state {
        TaskState::Elsewhere => match t.quiet_for(SystemTime::now()) {
            Some(_) => "idle".to_string(),
            None => "active".to_string(),
        },
        TaskState::Finished { exit_code, .. } => {
            if t.orphaned {
                "orphaned".to_string()
            } else if t.stopped_by_user {
                "stopped by you".to_string()
            } else {
                t.finish_reason
                    .unwrap_or_else(|| FinishReason::from_exit_code(exit_code))
                    .as_str()
                    .to_string()
            }
        }
        _ => "active".to_string(),
    }
}

/// The enforcement word: `enforced` when app verdicts decide, `observed`
/// when a Guard plugin or standalone mode leaves govrun watching only.
pub fn enforcement_word(t: &ViewTask) -> &'static str {
    let enforced = match t.enforced {
        Some(e) => e && !t.guard_plugin,
        None => {
            !t.guard_plugin
                && t.events
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::Verdict { .. }))
        }
    };
    if enforced { "enforced" } else { "observed" }
}

/// The enforcement word with what it rests on: `enforced · unchecked (app
/// error)` when the app's rules did not load for a call, `enforced · N
/// rules` when the app's rules apply (`0 rules` when it had none for the
/// task), `enforced · .govrun/policy.toml` for the native harness, whose
/// gate enforces its policy file when the app has no say, and `enforced
/// · rules unknown` only when nothing says where the rules come from.
/// The live chip, the finished card and `govrun summary` all say the same.
pub fn governance_text(t: &ViewTask) -> String {
    let word = enforcement_word(t);
    if word != "enforced" {
        return govrun_tui::mode_display(word).to_string();
    }
    let unchecked = t
        .events
        .iter()
        .any(|e| matches!(e.kind, EventKind::VerdictUnavailable { .. }));
    if unchecked {
        "enforced · unchecked (app error)".to_string()
    } else if t.app_rules.is_none() && t.engine == EngineId::Native {
        format!("enforced · {POLICY_FILE}")
    } else {
        govrun_tui::rules_text(t.app_rules)
    }
}

/// The native harness's policy file, the rules an enforced native agent
/// runs under when the app has none for it.
pub const POLICY_FILE: &str = ".govrun/policy.toml";

/// `$0.02`, or `spend n/a` while no model call was recorded by an engine
/// that may never report one; the native harness records every model
/// call, so its zero is a real `$0.00`.
pub fn spend_text(t: &ViewTask) -> String {
    if !t.spend_usd.is_finite() || (t.model_calls == 0 && t.engine != EngineId::Native) {
        "spend n/a".to_string()
    } else {
        govrun_core::money::usd_text_f64(t.spend_usd)
    }
}

impl ViewTask {
    /// The model as the column names it: `<llm> + <decision>` once the
    /// task asked a decision model (`claude-haiku-4-5 + jev`).
    pub fn model_pair(&self) -> String {
        let decision = match &self.decision_slot {
            Some(slot) => slot,
            None => &self.decision,
        };
        match decision {
            Some(d) if !self.model.is_empty() => {
                format!("{} + {}", self.model, govrun_core::decision_short(d))
            }
            _ => self.model.clone(),
        }
    }

    /// A task known only from its audit file; `apply` fills it in.
    pub fn from_audit(id: Uuid, audit_path: PathBuf) -> ViewTask {
        ViewTask {
            id,
            name: String::new(),
            cwd: PathBuf::new(),
            branch: None,
            engine: EngineId::ClaudeCode,
            model: String::new(),
            decision: None,
            decision_slot: None,
            state: TaskState::Elsewhere,
            owned: None,
            screen: None,
            events: Vec::new(),
            spend_usd: 0.0,
            allow: 0,
            tool_calls: 0,
            deny: 0,
            ask: 0,
            flags: Vec::new(),
            audit_path,
            audit_offset: 0,
            visibility: Visibility::Hooks,
            started_at: None,
            finish_recorded: false,
            recorded_exit: None,
            seq: 0,
            last_write: None,
            guard_plugin: false,
            enforced: None,
            enforced_preset: false,
            model_calls: 0,
            owner_pid: None,
            stopped_by_user: false,
            orphaned: false,
            waiting: None,
            running: Vec::new(),
            finish_reason: None,
            finished_at: None,
            app_rules: None,
            effort: None,
            blocked_starts: 0,
            setup: false,
            quit_keys_sent: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            keys_sent_at: None,
            flights_cache: std::sync::Mutex::new(None),
            attach: None,
            screens: 0,
            kept: false,
            adopted: false,
        }
    }

    /// Folds one audit event into the rail counters and keeps it.
    pub fn apply(&mut self, ev: Event) {
        // A line for another task (a copied or corrupted file) is ignored.
        if ev.task_id != self.id {
            return;
        }
        // A tool call the relay wrote after the task's finish (the engine
        // was killed mid-call) never ran as far as this task goes: it is
        // dropped, and its start stays `not finished`.
        if self.finish_recorded
            && matches!(
                ev.kind,
                EventKind::ToolCall { .. } | EventKind::ToolCallStarted { .. }
            )
        {
            return;
        }
        match &ev.kind {
            EventKind::TaskStarted {
                engine,
                model,
                pid,
                enforced,
                rules,
                name,
                cwd,
                ..
            } => {
                if self.name.is_empty() {
                    self.name = govrun_core::given_agent_name(name.as_deref())
                        .unwrap_or_else(|| govrun_core::default_agent_name(None, cwd));
                }
                if self.cwd.as_os_str().is_empty() {
                    self.cwd = PathBuf::from(cwd);
                }
                if self.app_rules.is_none() {
                    self.app_rules = rules.map(|n| n as usize);
                }
                self.engine = *engine;
                self.model = model.clone();
                self.started_at = Some(ev.at);
                self.owner_pid = *pid;
                if self.enforced.is_none() || (self.enforced_preset && enforced.is_some()) {
                    self.enforced = *enforced;
                    self.enforced_preset = false;
                }
                if self.owned.is_none() {
                    self.visibility = engine.visibility();
                }
            }
            EventKind::ModelCall { cost_usd, .. } => {
                self.model_calls += 1;
                if cost_usd.is_finite() && *cost_usd > 0.0 {
                    self.spend_usd += cost_usd;
                }
            }
            // A decision call: its cost is spend, and the column names the
            // decision model beside the LLM.
            EventKind::Decision {
                model, cost_usd, ..
            } => {
                if cost_usd.is_finite() && *cost_usd > 0.0 {
                    self.spend_usd += cost_usd;
                }
                self.decision = Some(model.clone());
            }
            // The pick itself, before any call.
            EventKind::DecisionSlot { model } => self.decision_slot = Some(model.clone()),
            EventKind::ToolCallStarted { tool, summary, .. } => {
                self.running.push((tool.clone(), summary.clone()));
            }
            EventKind::ToolCall { tool, .. } => {
                self.tool_calls += 1;
                // The oldest started call of this tool is the one done.
                if let Some(i) = self.running.iter().position(|(t, _)| t == tool) {
                    self.running.remove(i);
                }
            }
            EventKind::Verdict {
                verdict,
                rule,
                reason,
                ..
            } => match verdict {
                // An observed call's explicit `recorded` row is no rule's
                // allow: the ✓ counts decided calls only.
                VerdictKind::Allow
                    if govrun_core::is_recorded_verdict(*verdict, rule.as_deref()) => {}
                VerdictKind::Allow => self.allow += 1,
                VerdictKind::Deny => {
                    // The deny that closes an ask because the turn was
                    // stopped (`reason: interrupted`) is no block: the
                    // call was not run, and nothing decided against it.
                    let interrupted = reason.as_deref() == Some(govrun_core::INTERRUPTED_REASON);
                    if !interrupted {
                        self.deny += 1;
                    }
                    // A blocked call never runs, so its start will get no
                    // finish: it is done, and still counts as checked. An
                    // observed `would block` still runs, and finishes.
                    let observed = rule.as_deref().is_some_and(|r| r.starts_with("would "));
                    if let EventKind::Verdict { tool, .. } = &ev.kind
                        && !observed
                        && let Some(i) = self.running.iter().rposition(|(t, _)| t == tool)
                    {
                        self.running.remove(i);
                        self.blocked_starts += 1;
                    }
                }
                VerdictKind::Ask => self.ask += 1,
            },
            // The native harness's asks are answered in its pane: an
            // answered one no longer waits.
            EventKind::AskResolved { .. } => self.ask = self.ask.saturating_sub(1),
            EventKind::Flag {
                severity,
                rule,
                what,
                ..
            } if rule != AUTO_APPROVE_RULE => self.flags.push(Flag {
                severity: *severity,
                rule: rule.clone(),
                what: what.clone(),
            }),
            EventKind::TaskFinished {
                exit_code, reason, ..
            } => {
                self.finish_recorded = true;
                self.recorded_exit = *exit_code;
                self.finish_reason =
                    Some(reason.unwrap_or_else(|| FinishReason::from_exit_code(*exit_code)));
                self.finished_at = Some(ev.at);
                if self.owned.is_none() {
                    self.state = TaskState::Finished {
                        exit_code: *exit_code,
                        at: ev.at,
                    };
                }
            }
            _ => {}
        }
        self.events.push(ev);
    }

    /// Forgets everything read from the audit file, before it is read
    /// again from the start.
    fn reset_counters(&mut self) {
        self.events.clear();
        self.spend_usd = 0.0;
        self.model_calls = 0;
        self.allow = 0;
        self.tool_calls = 0;
        self.deny = 0;
        self.ask = 0;
        self.flags.clear();
        self.finish_recorded = false;
        self.recorded_exit = None;
        self.running.clear();
        self.blocked_starts = 0;
        self.finish_reason = None;
        self.finished_at = None;
    }

    /// Tool calls checked (enforced) or recorded (observed): one per call
    /// whose verdict is settled (allowed, blocked, recorded, or run with
    /// none), among the calls the TOOL CALLS rows list (see
    /// [`govrun_core::calls`]). A call still waiting on an ask, or started
    /// with no verdict yet, is not checked until it is decided: while an
    /// ask is open the counts read `0 checked · 0 blocked` and `1 waiting
    /// for you`, as the harness's own status line does.
    pub fn checked(&self) -> u32 {
        let settled = govrun_core::calls(&self.events)
            .iter()
            .filter(|c| c.word != "ask" && !c.is_running())
            .count() as u32;
        // Never fewer than the finished calls and the closed blocks
        // counted (a record read before its rows fold).
        settled.max(self.tool_calls + self.blocked_starts)
    }

    /// Every tool call the TOOL CALLS rows list, settled or not; never
    /// fewer than [`ViewTask::checked`].
    pub fn call_rows(&self) -> u32 {
        (govrun_core::calls(&self.events).len() as u32).max(self.checked())
    }

    /// True for a task running under another govrun window.
    pub fn is_elsewhere(&self) -> bool {
        self.state == TaskState::Elsewhere
    }

    /// True while a terminal of this task shows in its tile: its own
    /// (launched here), or an attached screen of a harness running in
    /// another window.
    pub fn shows_screen(&self) -> bool {
        self.screen.is_some() && (self.is_live() || self.attach.is_some())
    }

    /// The PTY typed into: the task's own, or the attached screen's.
    pub fn input_pty(&self) -> Option<&crate::owned::OwnedPty> {
        self.owned.as_ref().or(self.attach.as_ref())
    }

    /// The native session this task ran in, as its `TaskStarted` recorded
    /// it; `None` in older records and for other engines.
    pub fn recorded_session(&self) -> Option<String> {
        self.events.iter().find_map(|e| match &e.kind {
            EventKind::TaskStarted { session, .. } => session.clone(),
            _ => None,
        })
    }

    /// `/clear` ended this task (its finish reads `cleared`) while a tile
    /// here shows its harness: the grown launcher's own session, or one
    /// pulled in from another window. That harness goes on under a new
    /// task the tile follows (see [`ViewTask::follow`]).
    pub fn awaits_follow(&self) -> bool {
        self.finish_reason == Some(FinishReason::Cleared)
            && ((self.adopted && self.owned.is_some()) || self.attach.is_some())
    }

    /// Follows `/clear`: the harness on screen here now runs task `id`,
    /// recorded in `audit_path`. The tile keeps its screen, place, name
    /// and process; what was read from the old record starts again from
    /// the new one.
    pub fn follow(&mut self, id: Uuid, audit_path: PathBuf) {
        self.id = id;
        self.audit_path = audit_path;
        self.audit_offset = 0;
        self.reset_counters();
        self.started_at = None;
        self.waiting = None;
        self.flights_cache = Mutex::new(None);
        // A pulled-in screen's task reads as running elsewhere again.
        if self.owned.is_none() {
            self.state = TaskState::Elsewhere;
        }
    }

    /// Reads events appended since the last poll. True when any arrived.
    pub fn poll_audit(&mut self) -> bool {
        let Ok(tail) = govrun_audit::tail_task(&self.audit_path, self.audit_offset) else {
            return false;
        };
        if tail.rewound {
            self.reset_counters();
        }
        self.audit_offset = tail.offset;
        let any = tail.rewound || !tail.events.is_empty();
        for ev in tail.events {
            self.apply(ev);
        }
        any
    }

    /// True while the task runs under this view.
    pub fn is_live(&self) -> bool {
        matches!(
            self.state,
            TaskState::Running { .. } | TaskState::Idle { .. }
        )
    }

    /// The safety floor's hits, oldest first.
    pub fn floor_rows(&self) -> Vec<FloorRow> {
        self.flags
            .iter()
            .filter(|f| f.rule == FLOOR_RULE)
            .filter_map(|f| floor_row(&f.what))
            .collect()
    }

    /// The safety floor's blocks (its Block tier hits).
    pub fn floor_blocks(&self) -> u32 {
        self.floor_rows().iter().filter(|r| r.blocked()).count() as u32
    }

    /// Auto-approve is on: the last `auto_approve` row the task recorded
    /// reads `on`.
    pub fn auto_approve(&self) -> bool {
        self.events
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EventKind::Flag { rule, what, .. } if rule == AUTO_APPROVE_RULE => {
                    Some(what == "on")
                }
                _ => None,
            })
            .unwrap_or(false)
    }

    /// The highest flag severity, if any flag was raised.
    pub fn max_severity(&self) -> Option<Severity> {
        self.flags
            .iter()
            .map(|f| f.severity)
            .max_by_key(|s| severity_rank(*s))
    }

    /// When the task last did something: its finish time, else its last
    /// event, else its start.
    pub fn last_at(&self) -> Option<DateTime<Utc>> {
        match self.state {
            TaskState::Finished { at, .. } => Some(at),
            _ => self.events.last().map(|e| e.at).or(self.started_at),
        }
    }

    /// Settles the state of a task another process ran, from its audit
    /// file's modification time. Without a recorded finish it stays
    /// elsewhere however long the file is quiet (the process may still be
    /// waiting on its user); [`ViewTask::quiet_for`] reports how long.
    /// Owned tasks are left alone.
    pub fn classify(&mut self, mtime: SystemTime) {
        self.classify_with(mtime, govrun_engines::process_alive);
    }

    /// [`classify`](Self::classify) with the liveness check supplied: a
    /// task whose launching govrun is gone, with no finish recorded, is
    /// orphaned history; otherwise it runs elsewhere.
    pub fn classify_with(&mut self, mtime: SystemTime, alive: impl Fn(u32) -> Option<bool>) {
        if self.owned.is_some() || self.finish_recorded {
            return;
        }
        self.last_write = Some(mtime);
        let dead = match self.owner_pid {
            Some(pid) => alive(pid) == Some(false),
            // No launcher pid (an older record): quiet past the fresh
            // window means nothing is running it any more.
            None => SystemTime::now()
                .duration_since(mtime)
                .is_ok_and(|age| age >= ELSEWHERE_FRESH),
        };
        if dead {
            self.orphaned = true;
            self.state = TaskState::Finished {
                exit_code: None,
                at: self.last_at().unwrap_or_else(Utc::now),
            };
            return;
        }
        self.orphaned = false;
        self.state = TaskState::Elsewhere;
    }

    /// How long a task running elsewhere has written nothing, once that is
    /// at least [`ELSEWHERE_FRESH`].
    pub fn quiet_for(&self, now: SystemTime) -> Option<Duration> {
        if self.state != TaskState::Elsewhere {
            return None;
        }
        let age = now.duration_since(self.last_write?).ok()?;
        (age >= ELSEWHERE_FRESH).then_some(age)
    }

    /// Updates an owned task's state from its PTY: finished once the child
    /// exited, idle after [`IDLE_AFTER`] without output. True on a change.
    pub fn refresh_owned(&mut self) -> bool {
        let Some(owned) = &self.owned else {
            return false;
        };
        let before = self.state;
        if owned.failed() && owned.exit_code().is_none() {
            if !matches!(self.state, TaskState::Finished { .. }) {
                self.state = TaskState::Finished {
                    exit_code: None,
                    at: Utc::now(),
                };
            }
        } else if let Some(code) = owned.exit_code() {
            if !matches!(self.state, TaskState::Finished { .. }) {
                self.state = TaskState::Finished {
                    exit_code: Some(code),
                    at: Utc::now(),
                };
            }
        } else {
            let quiet = owned.quiet_for();
            match self.state {
                TaskState::Running { .. } if quiet >= IDLE_AFTER => {
                    self.state = TaskState::Idle {
                        since: Instant::now(),
                    };
                }
                TaskState::Idle { .. } if quiet < IDLE_AFTER => {
                    self.state = TaskState::Running {
                        since: Instant::now(),
                    };
                }
                _ => {}
            }
        }
        before != self.state
    }
}

/// Orders severities low to critical.
pub fn severity_rank(s: Severity) -> u8 {
    match s {
        Severity::Low => 0,
        Severity::Medium => 1,
        Severity::High => 2,
        Severity::Critical => 3,
    }
}

/// Subagent rows the rail lists under their parent's card; the rest are
/// one `+n more` row (the harness's Agents drawer keeps the full list).
pub const RAIL_SUBAGENTS: usize = 4;

/// The subagents task `t` started, from its `SubagentSpawned` records, in
/// spawn order, each once.
pub fn subagent_ids(t: &ViewTask) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = Vec::new();
    for e in &t.events {
        if let EventKind::SubagentSpawned { child_task_id, .. } = &e.kind
            && !ids.contains(child_task_id)
        {
            ids.push(*child_task_id);
        }
    }
    ids
}

/// The rail order, as indexes into `tasks`: this view's running tasks in
/// launch order, then tasks running elsewhere (newest first), then history
/// newest first; at most [`RAIL_CAP`]. Subagents are hidden afterwards
/// by [`hide_listed_subagents`].
pub fn rail_order(tasks: &[ViewTask]) -> Vec<usize> {
    let mut live: Vec<usize> = Vec::new();
    let mut elsewhere: Vec<usize> = Vec::new();
    let mut history: Vec<usize> = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        match t.state {
            TaskState::Running { .. } | TaskState::Idle { .. } => live.push(i),
            TaskState::Elsewhere => elsewhere.push(i),
            TaskState::Finished { .. } => history.push(i),
        }
    }
    live.sort_by_key(|&i| tasks[i].seq);
    elsewhere.sort_by_key(|&i| std::cmp::Reverse(tasks[i].started_at));
    history.sort_by_key(|&i| std::cmp::Reverse(tasks[i].last_at()));
    live.into_iter()
        .chain(elsewhere)
        .chain(history)
        .take(RAIL_CAP)
        .collect()
}

/// Drops from `order` each subagent whose parent's card is drawn: the
/// parent is in `order` (the capped rail) and is live, or finished with
/// DONE expanded (`done_drawn`). There the subagent is a row under its
/// parent; anywhere else (parent capped off, or in a collapsed DONE) it
/// keeps its own card, so no running agent drops off the rail.
pub fn hide_listed_subagents(tasks: &[ViewTask], order: &mut Vec<usize>, done_drawn: bool) {
    let listed: std::collections::HashSet<Uuid> = order
        .iter()
        .copied()
        .filter(|&i| done_drawn || !matches!(tasks[i].state, TaskState::Finished { .. }))
        .flat_map(|i| subagent_ids(&tasks[i]))
        .collect();
    order.retain(|&i| !listed.contains(&tasks[i].id));
}

/// The rail's AGENTS section, as indexes into `tasks`: the live tasks of
/// `order` (this window's, then other windows'). With more than one
/// workspace among them, they are grouped by workspace in order of first
/// appearance (stable within a group), and `true` says headings are due.
pub fn group_by_workspace(tasks: &[ViewTask], order: &mut [usize]) -> bool {
    let n = order
        .iter()
        .take_while(|&&i| !matches!(tasks[i].state, TaskState::Finished { .. }))
        .count();
    let live = &mut order[..n];
    let mut seen: Vec<&Path> = Vec::new();
    for &i in live.iter() {
        let cwd = tasks[i].cwd.as_path();
        if !seen.contains(&cwd) {
            seen.push(cwd);
        }
    }
    if seen.len() < 2 {
        return false;
    }
    let rank = |i: usize| seen.iter().position(|c| *c == tasks[i].cwd.as_path());
    live.sort_by_key(|&i| rank(i));
    true
}

/// The engine a repository already uses, from what it keeps at its root:
/// a `.claude/` folder or `CLAUDE.md` (Claude Code), a `.codex/` folder
/// or `AGENTS.md` (Codex); Claude Code first when both are there. A pure
/// function of the workspace path: nothing is run.
#[cfg_attr(not(test), allow(dead_code))]
pub fn repo_engine(workspace: &Path) -> Option<govrun_core::EngineId> {
    repo_marker(workspace).map(|(id, _)| id)
}

/// [`repo_engine`] with what was found (`.claude`, `CLAUDE.md`,
/// `.codex`, `AGENTS.md`), for the form's `found .claude` chip. It is a
/// hint only: the form always starts on the harness.
pub fn repo_marker(workspace: &Path) -> Option<(govrun_core::EngineId, &'static str)> {
    use govrun_core::EngineId;
    let has_dir = |n: &str| workspace.join(n).is_dir();
    let has_file = |n: &str| workspace.join(n).is_file();
    [
        (EngineId::ClaudeCode, ".claude", true),
        (EngineId::ClaudeCode, "CLAUDE.md", false),
        (EngineId::Codex, ".codex", true),
        (EngineId::Codex, "AGENTS.md", false),
    ]
    .into_iter()
    .find(|(_, n, dir)| if *dir { has_dir(n) } else { has_file(n) })
    .map(|(id, n, _)| (id, n))
}

/// The last component of a workspace path, for headings and the pane
/// foot; the whole path when it has none.
pub fn basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

/// A task audit file found in the audit directory.
#[derive(Debug, Clone)]
pub struct Found {
    pub id: Uuid,
    pub path: PathBuf,
    pub mtime: SystemTime,
    pub size: u64,
}

/// Every `<uuid>.jsonl` file in `dir`, most recently modified first.
pub fn list_audit_files(dir: &Path) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Found> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                return None;
            }
            let id = Uuid::parse_str(path.file_stem()?.to_str()?).ok()?;
            // Regular files only: never follow a symlink out of the dir.
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime = meta.modified().ok()?;
            Some(Found {
                id,
                path,
                mtime,
                size: meta.len(),
            })
        })
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.mtime));
    found
}

/// How long after a `cleared` finish the task that continues it is looked
/// for: `/clear` records it at once.
pub const FOLLOW_WINDOW: Duration = Duration::from_secs(30);

/// The task in `dir` that continues task `old` (its `TaskStarted` names it
/// in `continues`), started by process `pid` when that is known: what
/// `/clear` began in the same harness. Only files written since `since`
/// (less a second) are read.
pub fn continued_by(dir: &Path, old: Uuid, pid: Option<u32>, since: SystemTime) -> Option<Found> {
    let since = since
        .checked_sub(Duration::from_secs(1))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    list_audit_files(dir)
        .into_iter()
        .take_while(|f| f.mtime >= since)
        .filter(|f| f.id != old)
        .find(|f| {
            let Ok(tail) = govrun_audit::tail_task(&f.path, 0) else {
                return false;
            };
            tail.events.iter().any(|e| match &e.kind {
                EventKind::TaskStarted {
                    continues: Some(c),
                    pid: started_by,
                    ..
                } => *c == old && e.task_id == f.id && (pid.is_none() || *started_by == pid),
                _ => false,
            })
        })
}

/// Loads a task another process ran (or is running) from its audit file.
/// `None` when the file has no `TaskStarted` yet.
pub fn load_task(found: &Found) -> Option<ViewTask> {
    let mut task = ViewTask::from_audit(found.id, found.path.clone());
    task.poll_audit();
    task.started_at?;
    // Only an absolute workspace: a relative one would resolve against
    // this process's directory.
    if task.cwd.is_absolute() {
        task.branch = crate::app::git_branch(&task.cwd);
    }
    task.classify(found.mtime);
    Some(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_audit::LocalAudit;

    fn ev(task: Uuid, kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: task,
            at: Utc::now(),
            kind,
        }
    }

    fn started(task: Uuid) -> Event {
        ev(
            task,
            EventKind::TaskStarted {
                engine: EngineId::Codex,
                model: "gpt-5".to_string(),
                cwd: "/w".to_string(),
                pid: None,
                enforced: None,
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
        )
    }

    fn tool_call(task: Uuid) -> Event {
        ev(
            task,
            EventKind::ToolCall {
                tool: "Bash".to_string(),
                command: Some("ls".to_string()),
                paths: vec![],
                exit_code: None,
                bytes_returned: 0,
                error: None,
            },
        )
    }

    #[test]
    fn tool_calls_without_verdicts_are_not_allows() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::new());
        t.apply(started(id));
        t.apply(tool_call(id));
        t.apply(tool_call(id));
        assert_eq!((t.allow, t.deny, t.ask), (0, 0, 0));
        assert_eq!(t.tool_calls, 2);
        t.apply(ev(
            id,
            EventKind::Verdict {
                tool: "Bash".into(),
                verdict: VerdictKind::Allow,
                rule: None,
                reason: None,
            },
        ));
        assert_eq!(t.allow, 1, "only a recorded verdict counts");
    }

    #[test]
    fn events_for_another_task_are_ignored() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::new());
        t.apply(started(id));
        t.apply(tool_call(Uuid::new_v4()));
        assert_eq!(t.tool_calls, 0);
        assert_eq!(t.events.len(), 1);
    }

    #[test]
    fn a_rewound_file_resets_the_counters() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let id = Uuid::new_v4();
        audit.append(&started(id)).expect("append");
        audit.append(&tool_call(id)).expect("append");
        audit.append(&tool_call(id)).expect("append");
        let mut t = ViewTask::from_audit(id, audit.task_file(id));
        t.poll_audit();
        assert_eq!(t.tool_calls, 2);
        // Replaced by a shorter file: read again from the start.
        std::fs::remove_file(audit.task_file(id)).expect("rm");
        audit.append(&started(id)).expect("append");
        assert!(t.poll_audit());
        assert_eq!(t.tool_calls, 0);
        assert_eq!(t.events.len(), 1);
    }

    fn finished(task: Uuid, code: Option<i32>) -> Event {
        ev(
            task,
            EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: code,
                reason: None,
                error: None,
            },
        )
    }

    fn task_in(state: TaskState, seq: u64, at_secs: i64) -> ViewTask {
        let mut t = ViewTask::from_audit(Uuid::new_v4(), PathBuf::new());
        t.state = state;
        t.seq = seq;
        t.started_at = DateTime::from_timestamp(at_secs, 0);
        if let TaskState::Finished { .. } = state {
            t.state = TaskState::Finished {
                exit_code: Some(0),
                at: DateTime::from_timestamp(at_secs, 0).unwrap(),
            };
        }
        t
    }

    #[test]
    fn rail_orders_live_then_elsewhere_then_history_newest_first() {
        let now = Instant::now();
        let fin = TaskState::Finished {
            exit_code: Some(0),
            at: Utc::now(),
        };
        let tasks = vec![
            task_in(fin, 0, 100),
            task_in(TaskState::Elsewhere, 0, 50),
            task_in(TaskState::Running { since: now }, 2, 0),
            task_in(fin, 0, 300),
            task_in(TaskState::Idle { since: now }, 1, 0),
            task_in(TaskState::Elsewhere, 0, 60),
        ];
        assert_eq!(rail_order(&tasks), vec![4, 2, 5, 1, 3, 0]);
    }

    #[test]
    fn rail_is_capped() {
        let fin = TaskState::Finished {
            exit_code: Some(0),
            at: Utc::now(),
        };
        let tasks: Vec<ViewTask> = (0..70).map(|i| task_in(fin, 0, i)).collect();
        let order = rail_order(&tasks);
        assert_eq!(order.len(), RAIL_CAP);
        assert_eq!(order[0], 69);
    }

    #[test]
    fn an_answered_native_ask_no_longer_waits() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        t.apply(ev(
            id,
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: None,
                reason: None,
            },
        ));
        assert_eq!(t.ask, 1);
        t.apply(ev(
            id,
            EventKind::AskResolved {
                ask_id: "c1".into(),
                answer: "allow".into(),
                via: None,
            },
        ));
        assert_eq!(t.ask, 0);
    }

    #[test]
    fn the_column_shows_the_decision_pick_before_any_call() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::new());
        t.apply(started(id));
        let llm = t.model.clone();
        assert!(!llm.is_empty());
        assert_eq!(t.model_pair(), llm);
        // The pick: the pair at once, no call made.
        t.apply(ev(
            id,
            EventKind::DecisionSlot {
                model: Some("jev-latest".into()),
            },
        ));
        assert_eq!(t.model_pair(), format!("{llm} + jev"));
        // A call's cost is spend; the slot still names the model.
        t.apply(ev(
            id,
            EventKind::Decision {
                model: "jev-latest".into(),
                route: "typesafe systemone".into(),
                question_ids: vec!["is_ok".into()],
                answers: vec![],
                input_tokens: 100,
                output_tokens: 0,
                cost_usd: 0.25,
                cost_unknown: false,
                latency_ms: 5,
                purpose: "decision test".into(),
            },
        ));
        assert!((t.spend_usd - 0.25).abs() < 1e-9);
        // `/decide off`: the LLM alone again, the past call notwithstanding.
        t.apply(ev(id, EventKind::DecisionSlot { model: None }));
        assert_eq!(t.model_pair(), llm);
    }

    #[test]
    fn apply_counts_verdicts_spend_and_flags() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::new());
        t.apply(started(id));
        for _ in 0..4 {
            t.apply(tool_call(id));
        }
        for v in [VerdictKind::Allow, VerdictKind::Deny, VerdictKind::Ask] {
            t.apply(ev(
                id,
                EventKind::Verdict {
                    tool: "Bash".to_string(),
                    verdict: v,
                    rule: None,
                    reason: None,
                },
            ));
        }
        t.apply(ev(
            id,
            EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "openai".to_string(),
                route: None,
                model: "gpt-5".to_string(),
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: 0.25,
                latency_ms: 1,
                context_files: vec![],
            },
        ));
        t.apply(ev(
            id,
            EventKind::Flag {
                severity: Severity::Medium,
                rule: "r".to_string(),
                what: "w".to_string(),
                where_to: None,
            },
        ));
        t.apply(ev(
            id,
            EventKind::Flag {
                severity: Severity::High,
                rule: "r".to_string(),
                what: "w".to_string(),
                where_to: None,
            },
        ));
        // Only verdicts count: one allow, one deny, one ask; the tool
        // calls themselves are not allows.
        assert_eq!((t.allow, t.deny, t.ask), (1, 1, 1));
        assert_eq!(t.spend_usd, 0.25);
        assert_eq!(t.max_severity(), Some(Severity::High));
        assert_eq!(t.engine, EngineId::Codex);
        assert_eq!(t.model, "gpt-5");
    }

    #[test]
    fn discovery_classifies_elsewhere_and_history() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let running = Uuid::new_v4();
        audit.append(&started(running)).expect("append");
        let done = Uuid::new_v4();
        audit.append(&started(done)).expect("append");
        audit.append(&finished(done, Some(3))).expect("append");

        let found = list_audit_files(dir.path());
        assert_eq!(found.len(), 2);
        let get = |id: Uuid| {
            let f = found.iter().find(|f| f.id == id).expect("found");
            load_task(f).expect("task")
        };
        assert_eq!(get(running).state, TaskState::Elsewhere);
        assert!(matches!(
            get(done).state,
            TaskState::Finished {
                exit_code: Some(3),
                ..
            }
        ));

        // Unfinished and quiet for long stays elsewhere, reported quiet;
        // only a recorded finish moves a task to history.
        let f = found.iter().find(|f| f.id == running).unwrap();
        let t = load_task(f).expect("task");
        assert_eq!(t.quiet_for(f.mtime + Duration::from_secs(60)), None);
        let later = f.mtime + ELSEWHERE_FRESH + Duration::from_secs(1);
        assert_eq!(t.state, TaskState::Elsewhere);
        assert!(t.quiet_for(later).is_some());
    }

    #[test]
    fn a_task_whose_govrun_is_gone_is_orphaned_history() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        let mut st = started(id);
        if let EventKind::TaskStarted { pid, .. } = &mut st.kind {
            *pid = Some(4242);
        }
        t.apply(st);
        t.classify_with(SystemTime::now(), |_| Some(false));
        assert!(t.orphaned);
        assert!(matches!(
            t.state,
            TaskState::Finished {
                exit_code: None,
                ..
            }
        ));
        assert_eq!(state_word(&t), "orphaned");
        // Alive, or unknown, keeps it elsewhere.
        let mut u = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        u.apply(started(id));
        u.classify_with(SystemTime::now(), |_| Some(false));
        assert_eq!(u.state, TaskState::Elsewhere, "no pid recorded: elsewhere");
        t.classify_with(SystemTime::now(), |_| Some(true));
        assert!(!t.orphaned || t.finish_recorded);
    }

    #[test]
    fn state_words_cover_the_whole_vocabulary() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        let fin = |code| TaskState::Finished {
            exit_code: code,
            at: Utc::now(),
        };
        t.state = fin(Some(0));
        assert_eq!(state_word(&t), "completed");
        t.state = fin(Some(2));
        assert_eq!(state_word(&t), "failed");
        t.state = fin(Some(129));
        assert_eq!(state_word(&t), "interrupted");
        t.stopped_by_user = true;
        assert_eq!(state_word(&t), "stopped by you");
        t.stopped_by_user = false;
        t.state = fin(None);
        assert_eq!(state_word(&t), "interrupted");
        t.orphaned = true;
        assert_eq!(state_word(&t), "orphaned");
        t.orphaned = false;
        t.state = TaskState::Running {
            since: Instant::now(),
        };
        assert_eq!(state_word(&t), "active");
        t.state = TaskState::Idle {
            since: Instant::now(),
        };
        assert_eq!(state_word(&t), "idle");
        t.waiting = Some("Do you want to proceed?".into());
        assert_eq!(state_word(&t), "waiting for you");
    }

    #[test]
    fn harness_prompts_are_recognised_on_the_last_lines() {
        let screen = "some output\n\n  Do you want to proceed?\n  ❯ 1. Yes\n    2. No\n";
        assert_eq!(
            prompt_line(screen).as_deref(),
            Some("Do you want to proceed?")
        );
        let trust =
            "Quick safety check\n  Yes, I trust this folder\n  Enter to confirm · Esc to cancel";
        assert!(prompt_line(trust).is_some());
        assert_eq!(prompt_line("just output\nmore output\n"), None);
        // A prompt that scrolled far up is not a live prompt.
        let old = format!("Do you want to?\n{}", "line\n".repeat(12));
        assert_eq!(prompt_line(&old), None);
        // Every pattern is recognised on its own last line.
        for p in PROMPT_PATTERNS {
            let screen = format!("output\n  {p}  \n");
            assert!(prompt_line(&screen).is_some(), "{p}");
        }
        // Status lines that only mention permissions are not prompts.
        assert_eq!(
            prompt_line("> \n  ⏵⏵ bypass permissions on (shift+tab)\n"),
            None
        );
        assert_eq!(prompt_line("needs approval from the app\n"), None);
        // Codex's directory trust prompt, with its lower-case "enter".
        let codex = "> You are in /w\n\n  Do you trust the contents of this directory? Working with\n  untrusted contents comes with higher risk of prompt injection.\n\n› 1. Yes, continue\n  2. No, quit\n\n  Press enter to continue\n";
        assert_eq!(
            prompt_line(codex).as_deref(),
            Some("Do you trust the contents of this directory? Working with")
        );
        let claude = "Accessing workspace:\n\n /w\n\n Quick safety check: Is this a project you created or one you trust?\n\n ❯ 1. Yes, I trust this folder\n   2. No, exit\n\n Enter to confirm · Esc to cancel\n";
        assert!(prompt_line(claude).is_some());
    }

    #[test]
    fn spend_and_enforcement_words() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        assert_eq!(spend_text(&t), "spend n/a");
        t.apply(ev(
            id,
            EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "a".into(),
                route: None,
                model: "m".into(),
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: 0.0123,
                latency_ms: 1,
                context_files: vec![],
            },
        ));
        assert_eq!(spend_text(&t), "$0.01");
        assert_eq!(enforcement_word(&t), "observed", "no verdicts recorded");
        t.enforced = Some(true);
        assert_eq!(enforcement_word(&t), "enforced");
        t.guard_plugin = true;
        assert_eq!(enforcement_word(&t), "observed");
    }

    #[test]
    fn tailing_appends_only_new_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let id = Uuid::new_v4();
        audit.append(&started(id)).expect("append");
        let mut t = ViewTask::from_audit(id, audit.task_file(id));
        assert!(t.poll_audit());
        let off = t.audit_offset;
        assert!(!t.poll_audit());
        audit
            .append(&ev(
                id,
                EventKind::Verdict {
                    tool: "Bash".to_string(),
                    verdict: VerdictKind::Deny,
                    rule: Some("Guard".to_string()),
                    reason: None,
                },
            ))
            .expect("append");
        audit.append(&finished(id, Some(0))).expect("append");
        assert!(t.poll_audit());
        assert!(t.audit_offset > off);
        assert_eq!(t.events.len(), 3);
        assert_eq!(t.deny, 1);
        assert!(matches!(
            t.state,
            TaskState::Finished {
                exit_code: Some(0),
                ..
            }
        ));
    }

    #[test]
    fn every_state_word_is_in_the_vocabulary_and_elsewhere_is_a_tag() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        t.state = TaskState::Elsewhere;
        t.last_write = Some(SystemTime::now());
        assert_eq!(state_word(&t), "active");
        t.last_write = Some(SystemTime::now() - Duration::from_secs(3600));
        assert_eq!(
            state_word(&t),
            "idle",
            "quiet elsewhere is idle, not quiet 1h"
        );
        assert!(t.is_elsewhere());
        t.state = TaskState::Finished {
            exit_code: None,
            at: Utc::now(),
        };
        for reason in [
            FinishReason::Completed,
            FinishReason::Failed,
            FinishReason::StoppedByYou,
            FinishReason::Interrupted,
        ] {
            t.finish_reason = Some(reason);
            let w = state_word(&t);
            assert_eq!(w, reason.as_str());
            assert!(STATE_WORDS.contains(&w.as_str()), "{w}");
        }
    }

    #[test]
    fn started_calls_are_rows_but_checked_only_once_settled() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        let start = |tool: &str| EventKind::ToolCallStarted {
            tool: tool.into(),
            summary: "ls".into(),
            subject: String::new(),
        };
        let done = |tool: &str| EventKind::ToolCall {
            tool: tool.into(),
            command: None,
            paths: vec![],
            exit_code: None,
            bytes_returned: 0,
            error: None,
        };
        t.apply(ev(id, start("Bash")));
        t.apply(ev(id, start("Read")));
        assert_eq!(t.call_rows(), 2);
        assert_eq!(t.checked(), 0, "running calls are not settled");
        assert_eq!(t.tool_calls, 0);
        t.apply(ev(id, done("Bash")));
        assert_eq!(t.checked(), 1);
        assert_eq!(t.running, vec![("Read".to_string(), "ls".to_string())]);
        t.apply(ev(id, done("Read")));
        assert!(t.running.is_empty());
        assert_eq!((t.checked(), t.call_rows()), (2, 2));
    }

    #[test]
    fn a_call_waiting_on_an_ask_is_not_checked_until_decided() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        let mut st = started(id);
        if let EventKind::TaskStarted { enforced, .. } = &mut st.kind {
            *enforced = Some(true);
        }
        t.apply(st);
        t.apply(ev(
            id,
            EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "ls".into(),
                subject: String::new(),
            },
        ));
        t.apply(ev(
            id,
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: Some("policy rule 2".into()),
                reason: None,
            },
        ));
        assert_eq!((t.checked(), t.deny, t.ask), (0, 0, 1));
        assert_eq!(t.call_rows(), 1, "the asking call is still a row");
        // Denied by the user: settled, checked and blocked.
        t.apply(ev(
            id,
            EventKind::AskResolved {
                ask_id: "c1".into(),
                answer: "deny".into(),
                via: None,
            },
        ));
        t.apply(ev(
            id,
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Deny,
                rule: Some("user".into()),
                reason: None,
            },
        ));
        assert_eq!((t.checked(), t.deny, t.ask), (1, 1, 0));
    }

    #[test]
    fn a_quiet_record_without_a_pid_is_orphaned() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        t.apply(started(id));
        t.classify_with(SystemTime::now() - Duration::from_secs(11 * 60), |_| None);
        assert!(t.orphaned);
        assert_eq!(state_word(&t), "orphaned");
        let mut fresh = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        fresh.apply(started(id));
        fresh.classify_with(SystemTime::now() - Duration::from_secs(60), |_| None);
        assert_eq!(fresh.state, TaskState::Elsewhere);
    }

    #[test]
    fn the_recorded_zone_and_finish_reason_are_read() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        let mut st = started(id);
        if let EventKind::TaskStarted { enforced, .. } = &mut st.kind {
            *enforced = Some(true);
        }
        t.apply(st);
        assert_eq!(enforcement_word(&t), "enforced");
        t.apply(ev(
            id,
            EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: None,
                reason: Some(FinishReason::StoppedByYou),
                error: None,
            },
        ));
        assert_eq!(state_word(&t), "stopped by you");
        assert!(t.finished_at.is_some());
    }

    #[test]
    fn a_tool_call_after_the_finish_never_ran() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        t.apply(started(id));
        t.apply(ev(
            id,
            EventKind::ToolCallStarted {
                tool: "Bash".into(),
                summary: "sleep 60".into(),
                subject: String::new(),
            },
        ));
        t.apply(ev(
            id,
            EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: Some(143),
                reason: None,
                error: None,
            },
        ));
        t.apply(tool_call(id));
        assert_eq!(t.tool_calls, 0, "not counted as run");
        assert_eq!(t.running.len(), 1, "its start stays unfinished");
        assert!(
            !t.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ToolCall { .. }))
        );
    }

    #[test]
    fn a_blocked_call_is_checked_and_not_running() {
        let id = Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        t.apply(started(id));
        t.apply(ev(
            id,
            EventKind::ToolCallStarted {
                tool: "Bash".into(),
                summary: "ls".into(),
                subject: String::new(),
            },
        ));
        t.apply(ev(
            id,
            EventKind::Verdict {
                tool: "Bash".into(),
                verdict: VerdictKind::Deny,
                rule: Some("no shell".into()),
                reason: None,
            },
        ));
        assert!(t.running.is_empty(), "a blocked call never runs");
        assert_eq!((t.checked(), t.deny), (1, 1));
    }
}
