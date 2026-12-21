//! `/goal`: a stated outcome with proof. While a goal is set the harness
//! keeps taking turns until the proof holds or a stop condition hits.
//!
//! The proof is the goal's check command exiting 0 (run through the
//! agent's own `bash` path, gated and audited), or, with no check, the
//! agent's `goal_done` call. With a decision model picked the checkpoint
//! ends it only at its top level and at or above
//! [`decided::CHECKPOINT_MIN_CONFIDENCE`] (`met · judged by <model>`);
//! below that you are asked `goal met?` with its reading on the question,
//! as without one (`met · confirmed by you`). With nobody at the keys
//! (`govrun run`, a queue run) a claim below the bar goes on and two in a
//! row stop the goal; without a decision model such a run takes the
//! agent's word.
//! After a turn that did not meet it the harness sends the next turn
//! itself, as an ordinary turn: asks wait for the user (or go to the
//! phone), the idle limit, the budget and every policy apply unchanged.
//! Nothing is ever approved on the goal's behalf.
//!
//! The goal lives in the session (`.govrun/sessions/<id>.goal.json`, so
//! `/resume` keeps it), never in the repository policy.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use govrun_agent::goal_tool::GoalCheck;
use govrun_agent::user_run::{OUTPUT_CLOSE, OUTPUT_OPEN, RunEnd};
use govrun_core::{Event, EventKind};
use govrun_govern::decided;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::observer::{GoalProof, PaneEvent};
use crate::{Cmd, Harness};

/// The `goal met?` question's ask id (the harness's own; never a gate
/// ask, so auto-approve and the phone never answer it).
pub const GOAL_ASK: &str = "govrun:goal";
/// The ask id of `what is missing?`, the one line after your `no`.
pub const MISSING_ASK: &str = "govrun:goal-missing";
/// The question `what is missing?` shows (the row adds `Enter skips`).
pub const MISSING_QUESTION: &str = "what is missing?";
/// The longest line `what is missing?` keeps, in characters.
pub const MISSING_MAX: usize = 300;
/// How your words reach the agent in the next continue message.
pub const MISSING_PREFIX: &str = "The user says what is missing:";
/// Why a goal goes on after you answered no.
pub const YOU_SAID_NO: &str = "you said it is not met yet";
/// Why a claim with nothing shown goes on (a goal whose turn changed no
/// file: not steered to a test run).
pub const NOT_SHOWN: &str = "not shown yet: say what you observed that proves it";
/// A goal with no check: the agent may wait for what it waits on.
pub const WAIT_HINT: &str = "If you are waiting for something outside (the other player's move, a build elsewhere), call wait and look again instead of calling goal_done; one cheap look per wait, not a screenshot plus a snapshot plus a file read.";
/// Why a goal with no check goes on after a turn that ended while it
/// waited (or at its tool-call limit): not a failure, and never counted
/// as the same failure again.
pub const STILL_WAITING: &str = "still waiting · that is fine: keep waiting and looking";

/// Whether a goal turn with no check ended still waiting: it made a
/// wait call (a turn at its tool-call limit only when it also waited).
pub fn still_waiting(waited: bool, _stop: &str) -> bool {
    waited
}

/// Why a goal paused after [`WAITING_TURNS_MAX`] waiting turns, and how
/// to go on.
pub const PAUSED_WAITING: &str =
    "paused after 30 turns in a row of only waiting · /goal <text> starts it again";

/// Why a goal with no check stopped with nobody at the keys: the agent
/// claimed it [`UNCONFIRMED_CLAIMS`] times in a row and the checkpoint
/// would not confirm it; and how to go on.
pub const UNCONFIRMED: &str = "the decision model would not confirm it: 2 claims in a row below the bar · /goal <text> starts it again, with you to confirm";

/// Claims in a row below the checkpoint's bar that stop a goal with
/// nobody at the keys.
pub const UNCONFIRMED_CLAIMS: u32 = 2;

/// Goal turns in a row that only waited before the goal pauses for you.
pub const WAITING_TURNS_MAX: u32 = 30;

/// Turns a goal may take when `--max-turns` is not given.
pub const DEFAULT_MAX_TURNS: u32 = 20;
/// The most turns `--max-turns` takes.
pub const MAX_TURNS_CAP: u32 = 1_000;
/// The same failure this many times running, with no file changed in
/// between, stops the loop as stuck.
pub const STUCK_REPEATS: u32 = 3;
/// The lines of a check's output the next turn quotes.
pub const TAIL_LINES: usize = govrun_agent::turn::GOAL_TAIL_LINES;
/// The most characters of one quoted line.
pub const LINE_CHARS: usize = 300;
/// The most characters of a goal's text.
pub const TEXT_MAX: usize = 1_000;
/// Columns of the goal's text on one-line rows.
pub const TEXT_COLS: usize = 60;
/// What `/goal` answers a bad argument with.
pub const USAGE: &str =
    "/goal <text> [--check \"<command>\"] [--max-turns N] [--max-usd X], /goal, /goal off";
/// `/goal` with no goal set.
pub const NONE_LINE: &str = "goal: none · /goal <text> --check \"<command>\" sets one";
/// The state word while the pane runs the check.
pub const CHECKING: &str = "checking the goal";

/// What the user set: the goal, its check and its limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub text: String,
    pub check: Option<String>,
    pub max_turns: u32,
    /// `--max-usd`, in micro-dollars.
    pub max_usd: Option<u64>,
}

impl Spec {
    /// `--max-usd` in micro-dollars.
    pub fn max_micro(&self) -> Option<u64> {
        self.max_usd
    }
}

/// A `/goal` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalCmd {
    Show,
    Off,
    Set(Spec),
}

/// The words of `s`, with `"…"` and `'…'` kept whole (a `\"` inside
/// double quotes is a quote).
fn words(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                have = true;
                let mut closed = false;
                while let Some(d) = chars.next() {
                    if d == c {
                        closed = true;
                        break;
                    }
                    if c == '"' && d == '\\' && chars.peek() == Some(&'"') {
                        cur.push('"');
                        chars.next();
                        continue;
                    }
                    cur.push(d);
                }
                if !closed {
                    return Err(format!("goal: an unclosed {c} · {USAGE}"));
                }
            }
            c if c.is_whitespace() => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            c => {
                have = true;
                cur.push(c);
            }
        }
    }
    if have {
        out.push(cur);
    }
    Ok(out)
}

/// Joins the lines of a pasted command into one, a single space between
/// them, so a terminal's wrapping does not split the check.
fn one_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Reads `<text> [--check "<command>"] [--max-turns N] [--max-usd X]`.
pub fn parse_spec(s: &str) -> Result<Spec, String> {
    let mut text = Vec::new();
    let mut spec = Spec {
        text: String::new(),
        check: None,
        max_turns: DEFAULT_MAX_TURNS,
        max_usd: None,
    };
    let mut it = words(s)?.into_iter();
    while let Some(w) = it.next() {
        match w.as_str() {
            // A check pasted from a wrapped terminal line carries a line
            // break inside the quotes; it is one command, joined by a space.
            "--check" => match it.next().map(|c| one_line(&c)).filter(|c| !c.is_empty()) {
                Some(c) => spec.check = Some(c),
                None => return Err(format!("goal: --check takes one command line · {USAGE}")),
            },
            "--max-turns" => match it.next().and_then(|n| n.parse::<u32>().ok()) {
                Some(n) if (1..=MAX_TURNS_CAP).contains(&n) => spec.max_turns = n,
                _ => {
                    return Err(format!(
                        "goal: --max-turns takes a number from 1 to {MAX_TURNS_CAP} · {USAGE}"
                    ));
                }
            },
            "--max-usd" => match it
                .next()
                .and_then(|n| n.trim_start_matches('$').parse::<f64>().ok())
            {
                Some(u) if u.is_finite() && u > 0.0 && u < 1e6 => {
                    spec.max_usd = Some((u * 1_000_000.0).round() as u64);
                }
                _ => return Err(format!("goal: --max-usd takes dollars above 0 · {USAGE}")),
            },
            w if w.starts_with("--") => return Err(format!("goal: unknown {w} · {USAGE}")),
            _ => text.push(w),
        }
    }
    let joined = text.join(" ");
    let joined: String = joined.trim().chars().take(TEXT_MAX).collect();
    if joined.is_empty() {
        return Err(format!("goal: say what the goal is · {USAGE}"));
    }
    spec.text = joined;
    Ok(spec)
}

/// Parses what follows `/goal`.
pub fn parse(arg: Option<&str>) -> Result<GoalCmd, String> {
    match arg.map(str::trim).filter(|a| !a.is_empty()) {
        None => Ok(GoalCmd::Show),
        Some("off") => Ok(GoalCmd::Off),
        Some(a) => parse_spec(a).map(GoalCmd::Set),
    }
}

/// A queued task's text and its goal: `<task> --goal <text> [--check
/// "<command>"] ...`. A task with no `--goal` word has none.
pub fn split_queue(text: &str) -> Result<(String, Option<Spec>), String> {
    let at = text.match_indices("--goal").find(|(i, _)| {
        let before = *i == 0 || text[..*i].ends_with(char::is_whitespace);
        let after = text[*i + 6..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        before && after
    });
    let Some((i, _)) = at else {
        return Ok((text.trim().to_string(), None));
    };
    let task = text[..i].trim();
    if task.is_empty() {
        return Err("queue: the task comes before --goal".to_string());
    }
    let spec = parse_spec(&text[i + 6..]).map_err(|e| e.replacen("goal:", "queue: --goal:", 1))?;
    Ok((task.to_string(), Some(spec)))
}

/// Where a goal stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The loop runs: the proof runs after each turn.
    Running,
    /// A stop condition hit; the goal stays set.
    Stopped,
    Met,
}

/// How a goal was met.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetBy {
    /// The check command exited 0.
    Check,
    /// `goal_done`, and the checkpoint scored the top level at or above
    /// [`decided::CHECKPOINT_MIN_CONFIDENCE`].
    Decision,
    /// `goal_done` with no decision model (an unattended run: nobody
    /// is there to confirm it).
    AgentWord,
    /// `goal_done`, then you answered yes to `goal met?`.
    You,
}

impl MetBy {
    pub fn words(self) -> &'static str {
        match self {
            MetBy::Check => "by the check",
            MetBy::Decision => "· judged by the decision model",
            MetBy::AgentWord => "on the agent's word",
            MetBy::You => "· confirmed by you",
        }
    }
}

/// The session's goal.
#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub spec: Spec,
    pub state: State,
    /// Turns ended while the loop ran.
    pub turns: u32,
    /// What those turns spent, in micro-dollars.
    pub spent: u64,
    /// Why the loop stopped.
    pub why: Option<String>,
    pub met_by: Option<MetBy>,
    /// The session spend when the goal's count began.
    pub spend_at: u64,
    /// Set by a queued task: it goes when the task ends.
    pub from_queue: bool,
    last_fail: Option<String>,
    repeats: u32,
    /// Turns in a row that only waited.
    waiting: u32,
}

/// `text` on one line, cut to `cols` with `…`, safe to show.
fn clip(text: &str, cols: usize) -> String {
    crate::pane::shown(&crate::queue::clip(text, cols))
}

impl Goal {
    pub fn new(spec: Spec, spend_at: u64) -> Goal {
        Goal {
            spec,
            state: State::Running,
            turns: 0,
            spent: 0,
            why: None,
            met_by: None,
            spend_at,
            from_queue: false,
            last_fail: None,
            repeats: 0,
            waiting: 0,
        }
    }

    /// The mascot block's session line: `goal 3/20`.
    pub fn tag(&self) -> String {
        format!("goal {}/{}", self.turns, self.spec.max_turns)
    }

    /// `running`, `stopped: max-turns 20`, `met by the check`.
    pub fn state_words(&self) -> String {
        match self.state {
            State::Running => "running".to_string(),
            State::Stopped => format!("stopped: {}", self.why.as_deref().unwrap_or("")),
            State::Met => format!("met {}", self.met_by.map_or("", MetBy::words)),
        }
    }

    /// The drawer's line: `goal: <text> · <state>`.
    pub fn drawer_line(&self) -> String {
        format!(
            "goal: {} · {}",
            clip(&self.spec.text, TEXT_COLS),
            self.state_words()
        )
    }

    /// What `/goal` shows.
    pub fn show_line(&self) -> String {
        let mut parts = vec![format!("goal: {}", clip(&self.spec.text, TEXT_COLS))];
        match &self.spec.check {
            Some(c) => parts.push(format!("check `{}`", clip(c, TEXT_COLS))),
            None => parts.push("proof: goal_done".to_string()),
        }
        parts.push(format!("{} of {} turns", self.turns, self.spec.max_turns));
        parts.push(match self.spec.max_micro() {
            Some(m) => format!(
                "{} of {} spent",
                govrun_core::savings::usd2(self.spent),
                govrun_core::savings::usd2(m)
            ),
            None => format!("{} spent", govrun_core::savings::usd2(self.spent)),
        });
        parts.push(self.state_words());
        parts.join(" · ")
    }

    /// The audit's end row (after `<who> · session · goal · `).
    pub fn end_row(&self, outcome: &str) -> String {
        format!(
            "end · {outcome} · {} · {} · {}",
            crate::pane::plural(self.turns, "turn", "turns"),
            govrun_core::savings::usd2(self.spent),
            clip(&self.spec.text, TEXT_COLS)
        )
    }

    /// A failed proof with signature `sig`: true when it is the
    /// [`STUCK_REPEATS`]th time running with no file changed.
    pub fn fail(&mut self, sig: &str, files_changed: bool) -> bool {
        self.waiting = 0;
        if !files_changed && self.last_fail.as_deref() == Some(sig) {
            self.repeats += 1;
        } else {
            self.repeats = 1;
        }
        self.last_fail = Some(sig.to_string());
        self.repeats >= STUCK_REPEATS
    }

    /// A turn that was not a failure (it waited): the run of failures
    /// starts over.
    pub fn fail_clear(&mut self) {
        self.repeats = 0;
        self.last_fail = None;
    }

    /// One more turn that only waited: true at [`WAITING_TURNS_MAX`] in a
    /// row.
    pub fn waiting_turn(&mut self) -> bool {
        self.waiting = self.waiting.saturating_add(1);
        self.waiting >= WAITING_TURNS_MAX
    }
}

/// The first turn's message for a goal.
pub fn intro(spec: &Spec) -> String {
    match &spec.check {
        Some(c) => format!(
            "goal: {}\nThe harness runs `{c}` after each turn and sends the next turn until it exits 0.",
            spec.text
        ),
        None => format!(
            "goal: {}\nWhen the goal is met, call goal_done with your evidence; the harness checks it when the turn ends.",
            spec.text
        ),
    }
}

/// The last [`TAIL_LINES`] lines of `output`, each cut at
/// [`LINE_CHARS`].
pub fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let from = lines.len().saturating_sub(TAIL_LINES);
    lines[from..]
        .iter()
        .map(|l| l.chars().take(LINE_CHARS).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Why a check did not meet the goal: `check exited 1`, `check did not
/// run: <why>`.
pub fn check_reason(c: &GoalCheck) -> String {
    match (c.end, c.exit) {
        (RunEnd::Ran, Some(code)) => format!("check exited {code}"),
        (RunEnd::Ran, None) => "check gave no exit code".to_string(),
        _ => {
            let why = c.output.lines().next().unwrap_or("").trim();
            if why.is_empty() {
                "check did not run".to_string()
            } else {
                format!("check did not run: {}", clip(why, TEXT_COLS))
            }
        }
    }
}

/// The signature of a failed check: its exit code and its output's hash.
pub fn check_sig(c: &GoalCheck) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // The same failure, however long the check took: the shell's closing
    // `exit: 1, duration: 0.2s, bytes: 0` line is read without its time.
    let stable: Vec<String> = c
        .output
        .lines()
        .map(|l| {
            if l.starts_with("exit: ") {
                l.split(", ")
                    .filter(|p| !p.starts_with("duration: "))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                l.to_string()
            }
        })
        .collect();
    stable.hash(&mut h);
    format!("{:?}:{:016x}", c.exit, h.finish())
}

/// Your `what is missing?` line as the agent gets it: secrets scrubbed,
/// one line, control characters dropped, at most [`MISSING_MAX`]
/// characters; `None` when nothing is left.
pub fn missing_words(text: &str) -> Option<String> {
    let clean: String = govrun_core::secrets::redact(text)
        .0
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();
    let one = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = one.chars().take(MISSING_MAX).collect();
    (!cut.is_empty()).then_some(cut)
}

/// The next turn the harness sends: `goal: <text> · not met · <reason> ·
/// continue`, then the end of the check's output, fenced as program
/// output (data, never instructions), and where the rest was spilled.
pub fn continuation(spec: &Spec, reason: &str, check: Option<&GoalCheck>) -> String {
    let mut s = if reason == STILL_WAITING {
        format!("goal: {} · {reason} · continue", spec.text)
    } else {
        format!("goal: {} · not met · {reason} · continue", spec.text)
    };
    if spec.check.is_none() {
        s.push_str(&format!("\n{WAIT_HINT}"));
    }
    if let Some(c) = check {
        let t = govrun_agent::untrusted::defenced(tail(&c.output));
        if !t.trim().is_empty() {
            let fenced = format!("{OUTPUT_OPEN}\n{t}\n{OUTPUT_CLOSE}");
            s.push_str(&format!(
                "\nThe last lines of the check:\n{}",
                govrun_govern::floor::mark_untrusted(&fenced)
            ));
        }
        if let Some(k) = &c.spill {
            s.push_str(&format!(
                "\nThe whole output: spill {k} · read the rest with the spill handle"
            ));
        }
    }
    s
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Stopped => "stopped",
            State::Met => "met",
        }
    }

    fn of(w: &str) -> Option<State> {
        [State::Running, State::Stopped, State::Met]
            .into_iter()
            .find(|s| s.word() == w)
    }
}

impl MetBy {
    fn key(self) -> &'static str {
        match self {
            MetBy::Check => "check",
            MetBy::Decision => "decision",
            MetBy::AgentWord => "agent_word",
            MetBy::You => "you",
        }
    }

    fn of(w: &str) -> Option<MetBy> {
        [MetBy::Check, MetBy::Decision, MetBy::AgentWord, MetBy::You]
            .into_iter()
            .find(|m| m.key() == w)
    }
}

impl Goal {
    /// The goal as the session file keeps it.
    pub fn to_json(&self) -> Value {
        json!({
            "text": self.spec.text,
            "check": self.spec.check,
            "max_turns": self.spec.max_turns,
            "max_usd_micro": self.spec.max_usd,
            "state": self.state.word(),
            "turns": self.turns,
            "spent_micro": self.spent,
            "why": self.why,
            "met_by": self.met_by.map(MetBy::key),
        })
    }

    /// A goal read back from its session file.
    pub fn from_json(v: &Value) -> Option<Goal> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let n = |k: &str| v.get(k).and_then(Value::as_u64);
        let text = s("text").filter(|t| !t.trim().is_empty())?;
        let spec = Spec {
            text: text.chars().take(TEXT_MAX).collect(),
            check: s("check").filter(|c| !c.trim().is_empty()),
            max_turns: n("max_turns")
                .and_then(|m| u32::try_from(m).ok())
                .filter(|m| (1..=MAX_TURNS_CAP).contains(m))
                .unwrap_or(DEFAULT_MAX_TURNS),
            max_usd: n("max_usd_micro"),
        };
        let mut g = Goal::new(spec, 0);
        g.state = s("state")
            .and_then(|w| State::of(&w))
            .unwrap_or(State::Stopped);
        g.turns = n("turns").and_then(|t| u32::try_from(t).ok()).unwrap_or(0);
        g.spent = n("spent_micro").unwrap_or(0);
        g.why = s("why");
        g.met_by = s("met_by").and_then(|m| MetBy::of(&m));
        Some(g)
    }
}

/// Where a session keeps its goal.
pub fn path(workspace: &Path, session: &str) -> PathBuf {
    crate::session::sessions_dir(workspace).join(format!("{session}.goal.json"))
}

/// Writes the session's goal (`None` removes it).
pub fn save(workspace: &Path, session: &str, goal: Option<&Goal>) -> std::io::Result<()> {
    if session.is_empty() {
        return Ok(());
    }
    let p = path(workspace, session);
    match goal {
        None => match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        Some(g) => {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let json = serde_json::to_string_pretty(&g.to_json()).map_err(std::io::Error::other)?;
            let tmp = p.with_extension("json.tmp");
            std::fs::write(&tmp, json)?;
            std::fs::rename(&tmp, &p)
        }
    }
}

/// The session's goal, when it has one.
pub fn load(workspace: &Path, session: &str) -> Option<Goal> {
    if session.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(path(workspace, session)).ok()?;
    Goal::from_json(&serde_json::from_str(&text).ok()?)
}

/// The goals that ended in `events`, as their end rows say them: `met by
/// the check · 3 turns · $0.04 · <text>`.
pub fn end_rows(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == govrun_govern::GOAL_RULE => what
                .split_once(" · session · goal · end · ")
                .map(|(_, rest)| rest.to_string()),
            _ => None,
        })
        .collect()
}

/// `govrun summary`'s goal lines.
pub fn summary_lines(events: &[Event]) -> Vec<String> {
    end_rows(events)
        .into_iter()
        .map(|r| format!("goal: {}", govrun_tui::sanitize(&r)))
        .collect()
}

/// The goal and its loop, on the harness.
#[derive(Default)]
pub struct Run {
    pub current: Option<Goal>,
    /// A turn ended with the loop running: the proof runs once the
    /// session is idle.
    proof_due: bool,
    /// The proof's command went to the loop.
    checking: bool,
    /// What the loop found, until its `RunDone`.
    proof: Option<GoalProof>,
    /// The checkpoint's score for the last turn.
    level: Option<govrun_govern::decided::CheckpointScore>,
    /// Claims in a row the checkpoint scored below its bar with nobody at
    /// the keys (see [`UNCONFIRMED_CLAIMS`]). A turn with no claim starts
    /// it over; a claim the `no-evidence` rule turned away neither counts
    /// nor starts it over (it was never put to the checkpoint), so below,
    /// no-evidence, below still stops the goal.
    below: u32,
    /// A queued task's turn ended inside the loop: the task finishes when
    /// the loop does.
    held: bool,
    /// The session is closing: nothing more runs.
    exiting: bool,
    /// `goal met?` waits for your answer (whether the turn changed files).
    confirming: Option<bool>,
    /// `what is missing?` waits after your `no` (whether the turn changed
    /// files).
    missing: Option<bool>,
    /// What you said is missing, for the next continue message.
    said: Option<String>,
    /// The last turn's stop word (`max_tool_calls`, `end_turn`, …).
    last_stop: String,
}

impl Run {
    /// The loop runs.
    pub fn running(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|g| g.state == State::Running)
    }
}

impl Harness {
    fn goal_flag(&self, who: &str, what: &str) {
        if let Some(g) = self.gate_now() {
            g.goal_flag(who, what);
        }
    }

    /// Reads the session's goal (start, `/resume`).
    pub(crate) fn goal_load(&mut self) {
        let id = self.pane.info.session.clone();
        self.goal = Run::default();
        if let Some(mut g) = load(&self.workspace, &id) {
            g.spend_at = self.pane.budget_spent().saturating_sub(g.spent);
            self.goal.current = Some(g);
        }
        self.goal_show();
    }

    /// `/clear`: the new session starts with no goal (the old one keeps
    /// its file for `/resume`).
    pub(crate) fn goal_forget(&mut self) {
        self.goal = Run::default();
        self.goal_show();
    }

    fn goal_save(&mut self) {
        let id = self.pane.info.session.clone();
        if let Err(e) = save(&self.workspace, &id, self.goal.current.as_ref()) {
            self.pane
                .apply(PaneEvent::Info(format!("goal: not saved: {e}")));
        }
    }

    /// The pane's goal rows and whether `goal_done` is offered.
    fn goal_show(&mut self) {
        let g = self.goal.current.as_ref();
        self.pane.goal_tag = g.filter(|g| g.state == State::Running).map(Goal::tag);
        self.pane.goal_line = g.map(Goal::drawer_line);
        let offer = g.is_some_and(|g| g.state == State::Running && g.spec.check.is_none());
        if let Ok(mut b) = self.goal_board.lock() {
            b.offered = offer;
            if !offer {
                b.done = None;
            }
        }
    }

    /// A turn starts: the last turn's checkpoint and claim are spent, and
    /// the behaviour rules learn whether a goal or queue run is going.
    pub(crate) fn goal_turn_starts(&mut self) {
        self.goal.level = None;
        // A turn started while `what is missing?` waited: the prompt ends
        // and that turn's text is a message, never the reason. The goal
        // goes on after the turn, as after any turn.
        if self.goal.missing.take().is_some() {
            self.pane.drop_ask(MISSING_ASK);
        }
        let run = self.goal.running() || self.queue.current.is_some();
        if let Ok(mut b) = self.goal_board.lock() {
            b.done = None;
            b.run = run;
            b.no_evidence = false;
            b.no_progress = false;
        }
    }

    /// The last turn's `no-progress` stop, read once.
    pub(crate) fn take_no_progress(&mut self) -> bool {
        self.goal_board
            .lock()
            .map(|mut b| std::mem::take(&mut b.no_progress))
            .unwrap_or(false)
    }

    /// `/goal …`.
    pub(crate) fn goal_cmd(&mut self, arg: Option<&str>) {
        match parse(arg) {
            Err(e) => self.pane.apply(PaneEvent::Info(e)),
            Ok(GoalCmd::Show) => {
                let line = self
                    .goal
                    .current
                    .as_ref()
                    .map_or_else(|| NONE_LINE.to_string(), Goal::show_line);
                self.pane.apply(PaneEvent::Info(line));
            }
            Ok(GoalCmd::Off) => {
                let Some(g) = self.goal.current.clone() else {
                    self.pane
                        .apply(PaneEvent::Info("goal: none set".to_string()));
                    return;
                };
                if g.state == State::Running {
                    self.goal_flag("user", &g.end_row("stopped: /goal off"));
                }
                self.goal_flag("user", "off");
                self.goal.current = None;
                self.goal.proof_due = false;
                self.pane.apply(PaneEvent::Notice(format!(
                    "goal off · {} · {} · {}",
                    clip(&g.spec.text, TEXT_COLS),
                    crate::pane::plural(g.turns, "turn", "turns"),
                    govrun_core::savings::usd2(g.spent)
                )));
                self.goal_save();
                self.goal_show();
                self.goal_release("stopped_by_you", Some("goal off".to_string()));
            }
            Ok(GoalCmd::Set(spec)) => {
                if let Some(old) = self.goal.current.clone()
                    && old.state == State::Running
                {
                    self.goal_flag("user", &old.end_row("stopped: replaced"));
                }
                self.goal_set(spec, false);
                // Idle: the first turn goes now. A running turn is the
                // first one; the proof runs when it ends.
                if !self.pane.running
                    && self.pane.ask.is_none()
                    && let Some(g) = self.goal.current.clone()
                {
                    let shown = format!("goal: {} · start", clip(&g.spec.text, TEXT_COLS));
                    if !self.goal_send(&intro(&g.spec), &shown) {
                        self.goal_stop("session budget", "budget");
                    }
                }
            }
        }
    }

    /// Sets `spec` as the goal from now.
    fn goal_set(&mut self, spec: Spec, from_queue: bool) {
        let mut g = Goal::new(spec, self.pane.budget_spent());
        g.from_queue = from_queue;
        let mut what = format!("set · {}", clip(&g.spec.text, TEXT_COLS));
        if let Some(c) = &g.spec.check {
            what.push_str(&format!(" · check `{}`", clip(c, TEXT_COLS)));
        }
        what.push_str(&format!(" · max {} turns", g.spec.max_turns));
        if let Some(m) = g.spec.max_micro() {
            what.push_str(&format!(" · max {}", govrun_core::savings::usd2(m)));
        }
        self.goal_flag("user", &what);
        let usd = g
            .spec
            .max_micro()
            .map(|m| format!(" or {}", govrun_core::savings::usd2(m)))
            .unwrap_or_default();
        let proof = match &g.spec.check {
            Some(c) => format!("until `{}` exits 0", clip(c, TEXT_COLS)),
            None => "until the agent shows it with goal_done".to_string(),
        };
        self.pane.apply(PaneEvent::Notice(format!(
            "goal set · {proof} · up to {} turns{usd} · /goal off clears it",
            g.spec.max_turns
        )));
        self.goal = Run {
            current: Some(g),
            held: self.goal.held,
            ..Run::default()
        };
        // A new goal starts its own count of waits.
        if let Ok(mut b) = self.goal_board.lock() {
            b.goal_waits = 0;
        }
        self.goal_save();
        self.goal_show();
    }

    /// A queued task starts: its goal, or none. The text its turn sends.
    pub(crate) fn goal_for_task(&mut self, text: &str, spec: Option<Spec>) -> String {
        match spec {
            Some(spec) => {
                let msg = format!("{text}\n\n{}", intro(&spec));
                self.goal_set(spec, true);
                msg
            }
            None => {
                if self.goal.current.as_ref().is_some_and(|g| g.from_queue) {
                    self.goal = Run::default();
                    self.goal_save();
                    self.goal_show();
                }
                text.to_string()
            }
        }
    }

    /// Sends the harness's own turn `text`, shown muted as `shown`, and
    /// recorded as `goal` in the audit. False when it did not start (the
    /// budget is reached).
    fn goal_send(&mut self, text: &str, shown: &str) -> bool {
        self.submit_plain(text);
        if !self.pane.running {
            return false;
        }
        self.pane.mute_last_user(shown);
        true
    }

    /// A turn ended with `stop`. True when the goal's loop owns the end
    /// (a queued task then waits for the loop).
    pub(crate) fn goal_turn_ended(&mut self, stop: &str) -> bool {
        if self.goal.exiting || !self.goal.running() {
            return false;
        }
        let spent_now = self.pane.budget_spent();
        if let Some(g) = self.goal.current.as_mut() {
            g.turns += 1;
            g.spent = spent_now.saturating_sub(g.spend_at);
        }
        if self.queue.current.is_some() {
            self.goal.held = true;
        }
        self.goal.last_stop = stop.to_string();
        match stop {
            "interrupted" | "stopped_by_you" => {
                let why = if self.idle_fired {
                    "idle limit"
                } else {
                    "stopped by you"
                };
                self.goal_stop(why, stop);
            }
            "budget" => self.goal_stop("session budget", stop),
            _ => {
                self.goal.proof_due = true;
                self.goal_save();
                self.goal_show();
            }
        }
        true
    }

    /// Runs the proof once the session is idle (no turn, no checkpoint or
    /// other work waiting, no ask open).
    pub(crate) fn goal_step(&mut self) {
        if !self.goal.proof_due
            || self.goal.checking
            || self.goal.exiting
            || self.pane.running
            || self.awaiting > 0
            || self.pane.ask.is_some()
        {
            return;
        }
        self.goal.proof_due = false;
        let Some(g) = self
            .goal
            .current
            .as_ref()
            .filter(|g| g.state == State::Running)
        else {
            return;
        };
        let check = g.spec.check.clone();
        let token = CancellationToken::new();
        if let Ok(mut c) = self.cancel.lock() {
            *c = token.clone();
        }
        if self.cmds.send(Cmd::GoalCheck(check, token)).is_ok() {
            self.goal.checking = true;
            self.pane.running = true;
            self.pane.state_word = CHECKING.to_string();
        }
    }

    /// The loop's proof arrived (its `RunDone` follows).
    pub(crate) fn goal_proof_in(&mut self, p: GoalProof) {
        self.goal.proof = Some(p);
    }

    /// The checkpoint scored the last turn.
    pub(crate) fn goal_level_in(&mut self, level: Option<govrun_govern::decided::CheckpointScore>) {
        self.goal.level = level;
    }

    /// After the proof's `RunDone`: met, a stop, or the next turn.
    pub(crate) fn goal_after_proof(&mut self) {
        if !self.goal.checking {
            return;
        }
        self.goal.checking = false;
        let Some(proof) = self.goal.proof.take() else {
            return;
        };
        self.learning_goal_check(proof.check.as_ref().map(|c| (c.passed(), c.exit)));
        // `/goal off` (or a new goal) while the check ran.
        if !self.goal.running() || self.goal.exiting {
            return;
        }
        let (reason, sig, check) = match &proof.check {
            Some(c) if c.passed() => return self.goal_met(MetBy::Check),
            Some(c) if c.end == RunEnd::Stopped => {
                return self.goal_stop("stopped by you", "stopped_by_you");
            }
            Some(c) => (check_reason(c), check_sig(c), Some(c.clone())),
            None => {
                let (done, no_evidence, waited) = self
                    .goal_board
                    .lock()
                    .map(|mut b| (b.done.take(), b.no_evidence, b.waited))
                    .unwrap_or((None, false, false));
                // The turn waited, or ran out of calls, with the goal
                // open: still waiting, not a failure.
                let idle = still_waiting(waited, &self.goal.last_stop);
                let model = self
                    .gate_now()
                    .and_then(|g| g.decision_routing().checkpoint_model())
                    .map(|m| govrun_core::decision_short(m.model()));
                let needs = model.is_some();
                let score = self.goal.level.clone();
                // The decision model's reading, for the note on `goal met?`.
                let reading = match (&score, &model) {
                    (Some(s), _) => Some(s.reading()),
                    (None, Some(m)) => {
                        Some(format!("{}: {}", crate::pane::shown(m), decided::NO_ANSWER))
                    }
                    (None, None) => None,
                };
                let attended = self.cannot_ask().is_none();
                match (done, needs) {
                    (None, _) if idle => {
                        self.goal.below = 0;
                        return self.goal_next(
                            STILL_WAITING.to_string(),
                            String::new(),
                            None,
                            false,
                        );
                    }
                    (None, _) => {
                        self.goal.below = 0;
                        let r = "goal_done not called".to_string();
                        (r.clone(), r, None)
                    }
                    // `no-evidence`: the claim came with no test or build
                    // run in the turn, so it does not count.
                    (Some(_), _) if no_evidence && !proof.files_changed => {
                        (NOT_SHOWN.to_string(), NOT_SHOWN.to_string(), None)
                    }
                    (Some(_), _) if no_evidence => {
                        let r =
                            format!("no-evidence: {}", govrun_agent::behaviour::NO_EVIDENCE_NOTE);
                        (r.clone(), r, None)
                    }
                    // The checkpoint's top level, confidently: the decision
                    // model ends it.
                    (Some(_), true) if score.as_ref().is_some_and(|s| s.ends_goal()) => {
                        return self.goal_met(MetBy::Decision);
                    }
                    // Below the bar with you at the keys: you decide, with
                    // its reading on the question.
                    (Some(d), true) if attended => {
                        return self.goal_confirm(
                            &d.evidence,
                            proof.files_changed,
                            reading.as_deref(),
                        );
                    }
                    // Below the bar with nobody at the keys: it goes on,
                    // told what the checkpoint said, and stops after
                    // [`UNCONFIRMED_CLAIMS`] such claims in a row.
                    (Some(_), true) => {
                        self.goal.below += 1;
                        if self.goal.below >= UNCONFIRMED_CLAIMS {
                            self.take_no_progress();
                            return self.goal_stop(UNCONFIRMED, "goal");
                        }
                        let words = score
                            .as_ref()
                            .map_or_else(|| decided::NO_ANSWER.to_string(), |s| s.words());
                        let level = score
                            .as_ref()
                            .and_then(|s| s.level.clone())
                            .unwrap_or_else(|| "nothing".to_string());
                        (
                            format!("checkpoint scored {words}"),
                            format!("checkpoint scored {}", crate::pane::shown(&level)),
                            None,
                        )
                    }
                    // Nobody is at the keys (`govrun run`, a queue run):
                    // the agent's word, as before.
                    (Some(_), false) if !attended => {
                        return self.goal_met(MetBy::AgentWord);
                    }
                    // You decide: one question, answered by you only.
                    (Some(d), false) => {
                        return self.goal_confirm(
                            &d.evidence,
                            proof.files_changed,
                            reading.as_deref(),
                        );
                    }
                }
            }
        };
        self.goal_next(reason, sig, check, proof.files_changed);
    }

    /// Asks you `goal met? <goal>` with the agent's evidence, and the
    /// decision model's reading first when it scored the turn
    /// (`jev: mostly 0.41 · low confidence`). Only you answer it.
    fn goal_confirm(&mut self, evidence: &str, files_changed: bool, reading: Option<&str>) {
        let Some(g) = self.goal.current.clone() else {
            return;
        };
        self.goal.confirming = Some(files_changed);
        self.goal_flag("harness", "asked you: goal met?");
        self.pane.apply(PaneEvent::Ask(govrun_agent::AskView {
            ask_id: GOAL_ASK.to_string(),
            tool: "goal".to_string(),
            summary: format!("goal met? {}", clip(&g.spec.text, TEXT_COLS)),
            subject: String::new(),
            reason: Some(format!(
                "{}the agent says: {}",
                reading.map_or(String::new(), |r| format!("{} · ", crate::pane::shown(r))),
                crate::pane::shown(&clip(evidence, 120))
            )),
            decision: None,
        }));
    }

    /// Your answer to `goal met?`; false when `ask_id` is not it.
    pub(crate) fn goal_answer(&mut self, ask_id: &str, yes: bool) -> bool {
        if ask_id != GOAL_ASK {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let Some(files_changed) = self.goal.confirming.take() else {
            return true;
        };
        if !self.goal.running() || self.goal.exiting {
            return true;
        }
        self.goal_flag("user", if yes { "goal met? yes" } else { "goal met? no" });
        if yes {
            self.goal_met(MetBy::You);
        } else {
            // One line on what is missing first; Enter alone or Esc skips.
            self.goal.missing = Some(files_changed);
            self.pane.apply(PaneEvent::Ask(govrun_agent::AskView {
                ask_id: MISSING_ASK.to_string(),
                tool: govrun_agent::question::QUESTION_TOOL.to_string(),
                summary: MISSING_QUESTION.to_string(),
                subject: String::new(),
                reason: None,
                decision: None,
            }));
        }
        true
    }

    /// A `/command` typed at `what is missing?`: the prompt ends (never a
    /// reason), the command runs, and a goal still running after it goes
    /// on as after Enter alone.
    pub(crate) fn goal_missing_slash(&mut self, cmd: &str) -> Option<crate::Finish> {
        self.pane.drop_ask(MISSING_ASK);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let files_changed = self.goal.missing.take();
        let out = self.slash(cmd);
        if out.is_none()
            && let Some(files_changed) = files_changed
            && self.goal.running()
            && !self.goal.exiting
            && !self.pane.running
        {
            let r = YOU_SAID_NO.to_string();
            self.goal_next(r.clone(), r, None, files_changed);
        }
        out
    }

    /// Your line for `what is missing?` (typed, or skipped); false when
    /// `ask_id` is not it. The goal then goes on as after a plain `no`,
    /// with your words in the continue message.
    pub(crate) fn goal_missing_reply(
        &mut self,
        ask_id: &str,
        reply: &govrun_tools::tools::ask_user::Reply,
    ) -> bool {
        use govrun_tools::tools::ask_user::{Reply, SKIPPED_WORD};
        if ask_id != MISSING_ASK {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let Some(files_changed) = self.goal.missing.take() else {
            return true;
        };
        if !self.goal.running() || self.goal.exiting {
            return true;
        }
        let words = match reply {
            Reply::Text(t) => missing_words(t),
            _ => None,
        };
        let shown = words.clone().unwrap_or_else(|| SKIPPED_WORD.to_string());
        self.pane.apply(PaneEvent::Muted(format!(
            "asked you · \"{MISSING_QUESTION}\" → {shown}"
        )));
        self.goal.said = words;
        let r = YOU_SAID_NO.to_string();
        self.goal_next(r.clone(), r, None, files_changed);
        true
    }

    /// The goal was not met this turn for `reason`: a stop, or the next
    /// turn.
    fn goal_next(
        &mut self,
        reason: String,
        sig: String,
        check: Option<GoalCheck>,
        files_changed: bool,
    ) {
        let spent_now = self.pane.budget_spent();
        // Your words go with this continue message only: a stop drops
        // them, so they never reach a later goal.
        let said = self.goal.said.take();
        let Some(g) = self.goal.current.as_mut() else {
            return;
        };
        g.spent = spent_now.saturating_sub(g.spend_at);
        // Waiting is not a failure: it never counts toward `stuck`, and
        // the run of failures starts over.
        let (stuck, idle_out) = if reason == STILL_WAITING {
            g.fail_clear();
            (false, g.waiting_turn())
        } else {
            (g.fail(&sig, files_changed), false)
        };
        let (turns, max, spent) = (g.turns, g.spec.max_turns, g.spent);
        let over_usd = g.spec.max_micro().filter(|m| spent >= *m);
        if stuck {
            self.take_no_progress();
            return self.goal_stop(
                &format!("stuck: the same failure {STUCK_REPEATS} times with no file change"),
                "goal",
            );
        }
        // Waiting turn after waiting turn: the goal pauses for you.
        if idle_out {
            self.take_no_progress();
            return self.goal_stop(PAUSED_WAITING, "goal");
        }
        // `no-progress`: three turns with no tool call and no file change.
        if self.take_no_progress() {
            return self.goal_stop(
                "no-progress: 3 turns with no tool call and no file change",
                "goal",
            );
        }
        if turns >= max {
            return self.goal_stop(&format!("max-turns {max}"), "goal");
        }
        if let Some(m) = over_usd {
            return self.goal_stop(
                &format!("max-usd {}", govrun_core::savings::usd2(m)),
                "goal",
            );
        }
        if self.pane.budget_reached_line().is_some() {
            return self.goal_stop("session budget", "budget");
        }
        // A line the user typed runs first; the proof runs after it.
        if self.pane.running {
            self.goal.proof_due = true;
            self.goal.said = said;
            return;
        }
        let Some(g) = self.goal.current.clone() else {
            return;
        };
        let next = turns + 1;
        self.goal_flag(
            "harness",
            &format!("continue · turn {next} of {max} · {reason}"),
        );
        let mut text = continuation(&g.spec, &reason, check.as_ref());
        if let Some(w) = said {
            text.push_str(&format!("\n{MISSING_PREFIX} {w}"));
        }
        let shown = if reason == STILL_WAITING {
            format!("goal {turns}/{max} · still waiting · continue")
        } else {
            format!("goal {turns}/{max} · not met · {reason} · continue")
        };
        if !self.goal_send(&text, &shown) {
            self.goal_stop("session budget", "budget");
        }
    }

    fn goal_met(&mut self, by: MetBy) {
        let spent_now = self.pane.budget_spent();
        let Some(g) = self.goal.current.as_mut() else {
            return;
        };
        g.spent = spent_now.saturating_sub(g.spend_at);
        g.state = State::Met;
        g.met_by = Some(by);
        g.why = None;
        let g = g.clone();
        // Who judged it, by name, when a decision model did.
        let words = match by {
            MetBy::Decision => {
                let model = self
                    .gate_now()
                    .and_then(|g| g.decision_routing().checkpoint_model())
                    .map(|m| m.model().to_string())
                    .unwrap_or_else(|| "the decision model".to_string());
                format!("· judged by {}", crate::pane::shown(&model))
            }
            _ => by.words().to_string(),
        };
        self.goal_flag("harness", &g.end_row(&format!("met {words}")));
        self.pane.apply(PaneEvent::Notice(format!(
            "goal met {} · {} · {}",
            words,
            crate::pane::plural(g.turns, "turn", "turns"),
            govrun_core::savings::usd2(g.spent)
        )));
        self.learning_goal_done(true, "", g.turns, g.spec.check.is_some());
        self.goal_save();
        self.goal_show();
        self.goal_release("end_turn", None);
    }

    /// Stops the loop for `why`; the goal stays set. `stop` is the word a
    /// queued task that waited for the loop ends with.
    fn goal_stop(&mut self, why: &str, stop: &str) {
        self.goal.proof_due = false;
        let spent_now = self.pane.budget_spent();
        let Some(g) = self.goal.current.as_mut() else {
            return;
        };
        g.spent = spent_now.saturating_sub(g.spend_at);
        g.state = State::Stopped;
        g.why = Some(why.to_string());
        let g = g.clone();
        self.goal_flag("harness", &g.end_row(&format!("stopped: {why}")));
        self.pane.apply(PaneEvent::Notice(format!(
            "goal stopped · {why} · {} · {} · /goal shows it",
            crate::pane::plural(g.turns, "turn", "turns"),
            govrun_core::savings::usd2(g.spent)
        )));
        self.learning_goal_done(false, why, g.turns, g.spec.check.is_some());
        self.goal_save();
        self.goal_show();
        self.goal_release(stop, Some(format!("goal {why}")));
    }

    /// The queued task that waited for the loop ends with `stop`.
    fn goal_release(&mut self, stop: &str, why: Option<String>) {
        if !std::mem::take(&mut self.goal.held) {
            return;
        }
        let spent = self.pane.budget_spent();
        let len = self.queue.tasks.len();
        if let Some((n, _)) = self.queue.current
            && let Some(state) = self.queue.finished(stop, spent)
        {
            if let (Some(t), Some(w)) = (self.queue.tasks.get_mut(n), why)
                && state != crate::queue::State::Done
            {
                t.why = Some(w);
            }
            self.pane.apply(PaneEvent::Info(format!(
                "queue · task {} of {len} {}",
                n + 1,
                state.word()
            )));
        }
        if !self.pane.running {
            self.queue_step();
        }
    }

    /// The session closes: a goal still running is recorded as open (it
    /// stays saved, so `/resume` takes it up again).
    pub(crate) fn goal_at_exit(&mut self) {
        if self.goal.exiting {
            return;
        }
        self.goal.exiting = true;
        let spent_now = self.pane.budget_spent();
        if let Some(g) = self
            .goal
            .current
            .as_mut()
            .filter(|g| g.state == State::Running)
        {
            g.spent = spent_now.saturating_sub(g.spend_at);
            let row = g.end_row("open at exit");
            let g = g.clone();
            self.goal_flag("harness", &row);
            let id = self.pane.info.session.clone();
            let _ = save(&self.workspace, &id, Some(&g));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_turn_that_waited_is_still_waiting() {
        assert!(still_waiting(true, "end_turn"));
        assert!(still_waiting(true, "max_tool_calls"));
        assert!(!still_waiting(false, "max_tool_calls"));
        assert!(!still_waiting(false, "end_turn"));
    }

    #[test]
    fn waiting_turns_in_a_row_are_capped_and_a_real_turn_starts_them_over() {
        let spec = parse_spec("play chess --max-turns 100").unwrap();
        let mut g = Goal::new(spec, 0);
        for _ in 1..WAITING_TURNS_MAX {
            assert!(!g.waiting_turn());
        }
        g.fail("goal_done not called", false);
        for _ in 1..WAITING_TURNS_MAX {
            assert!(!g.waiting_turn());
        }
        assert!(g.waiting_turn(), "the 30th in a row");
    }

    #[test]
    fn parses_the_goal_its_check_and_its_limits() {
        assert_eq!(parse(None), Ok(GoalCmd::Show));
        assert_eq!(parse(Some(" off ")), Ok(GoalCmd::Off));
        let Ok(GoalCmd::Set(s)) = parse(Some(
            "make the tests pass --check \"cargo test -p x\" --max-turns 5 --max-usd $1.50",
        )) else {
            panic!()
        };
        assert_eq!(s.text, "make the tests pass");
        assert_eq!(s.check.as_deref(), Some("cargo test -p x"));
        assert_eq!(s.max_turns, 5);
        assert_eq!(s.max_micro(), Some(1_500_000));
        let Ok(GoalCmd::Set(d)) = parse(Some("tidy the docs")) else {
            panic!()
        };
        assert_eq!(
            (d.max_turns, d.check, d.max_usd),
            (DEFAULT_MAX_TURNS, None, None)
        );
        for bad in [
            "--check \"x\"",
            "a --check",
            "a --max-turns 0",
            "a --max-usd -1",
            "a --nope",
            "a --check \"open",
        ] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_queued_task_carries_its_goal() {
        let (t, g) =
            split_queue("fix it --goal done.txt exists --check 'test -f done.txt'").unwrap();
        assert_eq!(t, "fix it");
        let g = g.unwrap();
        assert_eq!(g.text, "done.txt exists");
        assert_eq!(g.check.as_deref(), Some("test -f done.txt"));
        assert_eq!(
            split_queue("no goal here").unwrap(),
            ("no goal here".into(), None)
        );
        assert!(split_queue("--goal x").is_err());
        assert_eq!(split_queue("a --goalpost b").unwrap().1, None);
    }

    #[test]
    fn a_failure_is_the_same_however_long_its_check_took() {
        let check = |out: &str, exit| GoalCheck {
            end: govrun_agent::user_run::RunEnd::Ran,
            exit,
            output: out.to_string(),
            spill: None,
        };
        let a = check("boom\nexit: 1, duration: 0.1s, bytes: 5", Some(1));
        let b = check("boom\nexit: 1, duration: 2.4s, bytes: 5", Some(1));
        assert_eq!(check_sig(&a), check_sig(&b));
        let other = check("bang\nexit: 1, duration: 0.1s, bytes: 5", Some(1));
        assert_ne!(check_sig(&a), check_sig(&other));
        let exit2 = check("boom\nexit: 2, duration: 0.1s, bytes: 5", Some(2));
        assert_ne!(check_sig(&a), check_sig(&exit2));
    }

    #[test]
    fn stuck_needs_the_same_failure_three_times_with_no_file_change() {
        let spec = parse_spec("g").unwrap();
        let mut g = Goal::new(spec, 0);
        assert!(!g.fail("a", false));
        assert!(!g.fail("a", false));
        assert!(g.fail("a", false));
        let mut g = Goal::new(parse_spec("g").unwrap(), 0);
        assert!(!g.fail("a", false));
        assert!(!g.fail("a", true));
        assert!(!g.fail("a", false));
        assert!(!g.fail("b", false));
    }

    #[test]
    fn a_check_pasted_from_a_wrapped_line_is_one_command() {
        let spec = parse_spec("add a test --check \"python3\n  -m pytest -q tests\"").unwrap();
        assert_eq!(spec.check.as_deref(), Some("python3 -m pytest -q tests"));
        assert_eq!(spec.text, "add a test");
        let spec = parse_spec("add a test --check \"make\r\n  test\"").unwrap();
        assert_eq!(spec.check.as_deref(), Some("make test"));
        assert!(parse_spec("add a test --check \"  \n \"").is_err());
    }

    #[test]
    fn the_continuation_quotes_the_tail_fenced() {
        let spec = parse_spec("pass --check \"make\"").unwrap();
        let out: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
        let c = GoalCheck {
            end: RunEnd::Ran,
            exit: Some(2),
            output: out.join("\n"),
            spill: Some("k1".into()),
        };
        assert_eq!(check_reason(&c), "check exited 2");
        let t = continuation(&spec, &check_reason(&c), Some(&c));
        assert!(
            t.starts_with("goal: pass · not met · check exited 2 · continue\n"),
            "{t}"
        );
        assert!(t.contains("line 30") && t.contains("line 11") && !t.contains("line 10\n"));
        assert!(t.contains(OUTPUT_OPEN) && t.contains("spill k1"));
    }
}
