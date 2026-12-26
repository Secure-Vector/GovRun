//! `/schedule-task`: a prompt the harness sends as a user turn on a
//! timer, while this session is open. A schedule lives in the running
//! session only: it ends with the session, `/clear`, `/cd` and `/resume`.
//!
//! A due schedule runs only when the session is idle (no turn, no ask,
//! nothing waiting for an answer). A repeating tick that comes due while
//! the session is busy is skipped, never queued, and the next one is
//! counted from then, so runs never pile up or overlap. Every tool call
//! of a scheduled turn passes the gate exactly as a typed one does:
//! nothing here answers, hides or pre-approves an ask.

use std::time::{Duration, Instant};

/// The shortest interval or delay.
pub const MIN_SPAN: Duration = Duration::from_secs(5);
/// The longest interval or delay.
pub const MAX_SPAN: Duration = Duration::from_secs(24 * 3600);
/// Schedules a session may hold.
pub const MAX_SCHEDULES: usize = 5;
/// Runs a repeating schedule makes when `--times` is not given.
pub const DEFAULT_RUNS: u32 = 200;
/// The most `--times` takes.
pub const TIMES_CAP: u32 = 10_000;
/// Failed turns in a row that pause a schedule.
pub const FAILS_STOP: u32 = 3;
/// Columns of a prompt in the list and the audit.
pub const PROMPT_COLS: usize = 48;
/// The audit flag's rule.
pub const RULE: &str = "schedule";
/// The usage line a bad argument is answered with.
pub const USAGE: &str = "usage: /schedule-task every <N>s|m|h [--times K] <prompt> · in <N>s|m|h <prompt> · at <HH:MM> <prompt> · list · stop <id>|all · resume <id>";
/// `/schedule-task list` with none set.
pub const NONE_LINE: &str = "schedule: none · /schedule-task every 5m <prompt> adds one";

/// When a schedule runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Again and again, this long after the last run's turn ended.
    Every(Duration),
    /// Once, this long from when it was set.
    In(Duration),
    /// Once, at the next local `HH:MM`.
    At(u8, u8),
}

impl When {
    pub fn repeats(self) -> bool {
        matches!(self, When::Every(_))
    }

    /// `every 5s`, `in 10m`, `at 09:30`.
    pub fn words(self) -> String {
        match self {
            When::Every(d) => format!("every {}", span_words(d)),
            When::In(d) => format!("in {}", span_words(d)),
            When::At(h, m) => format!("at {h:02}:{m:02}"),
        }
    }
}

/// A parsed `/schedule-task …`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    List,
    Add {
        when: When,
        times: Option<u32>,
        prompt: String,
    },
    /// `stop <id>`; `None` is `stop all`.
    Stop(Option<u32>),
    Resume(u32),
}

/// `5s`, `10m`, `2h`: a whole number and a unit.
pub fn span(s: &str) -> Option<Duration> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = n.parse().ok()?;
    let secs = match unit {
        "s" => n,
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3600)?,
        _ => return None,
    };
    Some(Duration::from_secs(secs))
}

/// A span as typed back: `90s`, `5m`, `2h`.
pub fn span_words(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 && s % 3600 == 0 {
        format!("{}h", s / 3600)
    } else if s >= 60 && s % 60 == 0 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// A time left, compact: `4s`, `3m`, `2h 14m` (rounded up).
pub fn left_words(d: Duration) -> String {
    let s = d.as_secs() + u64::from(d.subsec_nanos() > 0);
    if s < 120 {
        format!("{s}s")
    } else if s < 2 * 3600 {
        format!("{}m", s.div_ceil(60))
    } else {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    }
}

/// `--times` out of range.
const TIMES_LINE: &str = "schedule: --times takes 1 to 10000";

/// A span within the limits, or why not.
fn bounded(word: &str) -> Result<Duration, String> {
    let d = span(word).ok_or_else(|| USAGE.to_string())?;
    if d < MIN_SPAN {
        return Err(format!("schedule: {word} is too short; the shortest is 5s"));
    }
    if d > MAX_SPAN {
        return Err(format!("schedule: {word} is too long; the longest is 24h"));
    }
    Ok(d)
}

/// The first word of `s` and the rest (leading space gone, the rest's
/// own spacing kept).
fn first_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.split_once(char::is_whitespace) {
        Some((w, rest)) => (w, rest.trim_start()),
        None => (s, ""),
    }
}

/// `HH:MM`, 24 h.
fn clock(word: &str) -> Option<(u8, u8)> {
    let (h, m) = word.split_once(':')?;
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    if !digits(h) || h.len() > 2 || m.len() != 2 || !digits(m) {
        return None;
    }
    let (h, m): (u8, u8) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

/// An id: `2` or `#2`, never 0.
fn id(word: &str) -> Option<u32> {
    let w = word.strip_prefix('#').unwrap_or(word);
    if w.is_empty() || !w.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    w.parse().ok().filter(|n| *n > 0)
}

/// The words after `/schedule-task`.
pub fn parse(arg: Option<&str>) -> Result<Cmd, String> {
    let usage = || USAGE.to_string();
    let Some(arg) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
        return Ok(Cmd::List);
    };
    let (verb, rest) = first_word(arg);
    let prompt = |p: &str| -> Result<String, String> {
        let p = p.trim();
        if p.is_empty() {
            Err(usage())
        } else {
            Ok(p.to_string())
        }
    };
    match verb {
        "list" if rest.is_empty() => Ok(Cmd::List),
        "stop" => match rest {
            "all" => Ok(Cmd::Stop(None)),
            r => id(r).map(|n| Cmd::Stop(Some(n))).ok_or_else(usage),
        },
        "resume" => id(rest).map(Cmd::Resume).ok_or_else(usage),
        "every" | "in" => {
            let (w, mut rest) = first_word(rest);
            let d = bounded(w)?;
            let mut times = None;
            if verb == "every" {
                let (flag, after) = first_word(rest);
                if flag == "--times" {
                    let (k, after) = first_word(after);
                    if k.is_empty() || !k.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(usage());
                    }
                    let k: u32 = k.parse().map_err(|_| TIMES_LINE.to_string())?;
                    if k == 0 || k > TIMES_CAP {
                        return Err(TIMES_LINE.to_string());
                    }
                    times = Some(k);
                    rest = after;
                }
            } else if first_word(rest).0 == "--times" {
                return Err(usage());
            }
            let when = if verb == "every" {
                When::Every(d)
            } else {
                When::In(d)
            };
            Ok(Cmd::Add {
                when,
                times,
                prompt: prompt(rest)?,
            })
        }
        "at" => {
            let (w, rest) = first_word(rest);
            let (h, m) = clock(w).ok_or_else(usage)?;
            // `--times` belongs to `every` only.
            if first_word(rest).0 == "--times" {
                return Err(usage());
            }
            Ok(Cmd::Add {
                when: When::At(h, m),
                times: None,
                prompt: prompt(rest)?,
            })
        }
        _ => Err(usage()),
    }
}

/// How long from `now` (local wall-clock) to the next `h:m`: later today,
/// else tomorrow.
pub fn until_at(h: u8, m: u8, now: chrono::NaiveTime) -> Duration {
    use chrono::Timelike;
    let target = u64::from(h) * 3600 + u64::from(m) * 60;
    let at = u64::from(now.num_seconds_from_midnight());
    let day = 24 * 3600;
    Duration::from_secs(if target > at {
        target - at
    } else {
        target + day - at
    })
}

/// How a scheduled turn ended, for the schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// It ran (whatever the model concluded).
    Ok,
    /// A provider error or another failure.
    Failed,
    /// Ctrl-C (or Esc) stopped it.
    ByYou,
    /// The session budget stopped it.
    Budget,
    /// The pre-call check stopped it: the next call could pass the
    /// budget, which is not reached yet.
    NoRoom,
}

impl End {
    /// The end a turn's stop word means (`idle` when the idle limit cut
    /// it, which is a failure, not the user).
    pub fn from_stop(stop: &str, idle: bool) -> End {
        match stop {
            "interrupted" | "stopped_by_you" if idle => End::Failed,
            "interrupted" | "stopped_by_you" => End::ByYou,
            "budget" => End::Budget,
            "provider_error" | "error" => End::Failed,
            _ => End::Ok,
        }
    }
}

/// One schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub id: u32,
    pub when: When,
    /// The user's prompt, sent unchanged.
    pub prompt: String,
    /// Runs allowed (1 for a one-off).
    pub limit: u32,
    pub runs: u32,
    /// Failed turns in a row.
    pub fails: u32,
    pub due: Instant,
    /// Why it is paused; `None` while active.
    pub paused: Option<String>,
}

impl Schedule {
    fn active(&self) -> bool {
        self.paused.is_none()
    }
}

/// The session's schedules.
#[derive(Debug, Default)]
pub struct Book {
    pub list: Vec<Schedule>,
    next_id: u32,
    /// The schedule whose turn is running.
    pub running: Option<u32>,
}

/// What ending a scheduled turn did to its schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub id: u32,
    /// The one line to show when it paused or finished.
    pub line: Option<String>,
    /// The audit's words for that change.
    pub audit: Option<String>,
}

fn no_such(id: u32) -> String {
    format!("schedule #{id}: no such schedule · /schedule-task list")
}

/// The line and audit words for pausing `id` for `why`.
fn paused_outcome(id: u32, why: &str) -> Outcome {
    let how = if why == BUDGET_WHY || why == NO_ROOM_WHY {
        format!("/budget <usd>, then /schedule-task resume {id}")
    } else if why.ends_with("its limit") {
        format!("/schedule-task resume {id} runs it again")
    } else {
        format!("/schedule-task resume {id} starts it again")
    };
    Outcome {
        id,
        line: Some(format!("schedule #{id} paused · {why} · {how}")),
        audit: Some(format!("#{id} · paused: {why}")),
    }
}

/// Why a schedule paused at the session budget.
pub const BUDGET_WHY: &str = "session budget reached";

/// Why a schedule paused when the budget, not yet reached, leaves no
/// room for the next call (the pre-call check stopped the turn).
pub const NO_ROOM_WHY: &str = "the budget leaves no room for the next call";

impl Book {
    /// Adds a schedule whose first run is `first` from `now`.
    pub fn add(
        &mut self,
        when: When,
        times: Option<u32>,
        prompt: &str,
        first: Duration,
        now: Instant,
    ) -> Result<Schedule, String> {
        if self.list.len() >= MAX_SCHEDULES {
            return Err(format!(
                "schedule: {MAX_SCHEDULES} already, the most a session holds · /schedule-task stop <id> makes room"
            ));
        }
        self.next_id += 1;
        let s = Schedule {
            id: self.next_id,
            when,
            prompt: prompt.to_string(),
            limit: if when.repeats() {
                times.unwrap_or(DEFAULT_RUNS)
            } else {
                1
            },
            runs: 0,
            fails: 0,
            due: now + first,
            paused: None,
        };
        self.list.push(s.clone());
        Ok(s)
    }

    /// The confirmation line for a new schedule.
    pub fn added_line(s: &Schedule, first: Duration, budget: bool) -> String {
        let how = match s.when {
            When::Every(d) => format!("every {}", span_words(d)),
            When::In(_) => "once".to_string(),
            When::At(..) => format!("once {}", s.when.words()),
        };
        let stops = match (s.when.repeats(), budget) {
            (true, true) => format!("stops after {} runs or at the budget", s.limit),
            (true, false) => format!(
                "stops after {} runs · no budget set · /budget <usd> sets one",
                s.limit
            ),
            (false, true) => "stops at the budget".to_string(),
            (false, false) => "no budget set · /budget <usd> sets one".to_string(),
        };
        format!(
            "scheduled #{} · {how} · first run in {} · {stops} · /schedule-task stop {}",
            s.id,
            left_words(first),
            s.id
        )
    }

    /// The active schedule due first at `now`, if any is due.
    pub fn due(&self, now: Instant) -> Option<u32> {
        if self.running.is_some() {
            return None;
        }
        self.list
            .iter()
            .filter(|s| s.active() && s.due <= now)
            .min_by_key(|s| (s.due, s.id))
            .map(|s| s.id)
    }

    /// The session is busy at `now`: a repeating tick that came due is
    /// skipped, the next counted from now. A one-off waits for idle.
    pub fn skip_busy(&mut self, now: Instant) {
        let running = self.running;
        for s in self.list.iter_mut() {
            if let When::Every(d) = s.when
                && s.active()
                && s.due <= now
                && running != Some(s.id)
            {
                s.due = now + d;
            }
        }
    }

    /// Schedule `id` starts its run: its run number and prompt.
    pub fn start(&mut self, id: u32) -> Option<(u32, String)> {
        let s = self.list.iter_mut().find(|s| s.id == id && s.active())?;
        s.runs += 1;
        self.running = Some(id);
        Some((s.runs, s.prompt.clone()))
    }

    /// The running scheduled turn ended with `end` at `now`.
    pub fn end(&mut self, end: End, now: Instant) -> Option<Outcome> {
        let id = self.running.take()?;
        let at = self.list.iter().position(|s| s.id == id)?;
        let s = &mut self.list[at];
        match end {
            End::Ok => s.fails = 0,
            End::Failed | End::ByYou => s.fails += 1,
            End::Budget | End::NoRoom => {}
        }
        let why = match end {
            End::ByYou => Some("stopped by you".to_string()),
            End::Budget => Some(BUDGET_WHY.to_string()),
            End::NoRoom => Some(NO_ROOM_WHY.to_string()),
            End::Failed if s.fails >= FAILS_STOP => {
                Some(format!("{FAILS_STOP} failed turns in a row"))
            }
            _ => None,
        };
        if let Some(why) = why {
            s.paused = Some(why.clone());
            return Some(paused_outcome(id, &why));
        }
        match s.when {
            When::Every(d) => {
                s.due = now + d;
                if s.runs >= s.limit {
                    let why = format!(
                        "ran {} {}, its limit",
                        s.runs,
                        if s.runs == 1 { "time" } else { "times" }
                    );
                    s.paused = Some(why.clone());
                    return Some(paused_outcome(id, &why));
                }
                Some(Outcome {
                    id,
                    line: None,
                    audit: None,
                })
            }
            _ if end == End::Failed => {
                // A one-off whose turn failed: kept, paused, to run again.
                s.paused = Some("its turn did not finish".to_string());
                Some(Outcome {
                    id,
                    line: Some(format!(
                        "schedule #{id} failed · its turn did not finish · /schedule-task resume {id} runs it again"
                    )),
                    audit: Some(format!("#{id} · failed: its turn did not finish")),
                })
            }
            _ => {
                self.list.remove(at);
                Some(Outcome {
                    id,
                    line: Some(format!("schedule #{id} done · it ran once")),
                    audit: Some(format!("#{id} · done")),
                })
            }
        }
    }

    /// Pauses every active schedule for `why`; their outcomes.
    pub fn pause_all(&mut self, why: &str) -> Vec<Outcome> {
        let mut out = Vec::new();
        for s in self.list.iter_mut().filter(|s| s.active()) {
            s.paused = Some(why.to_string());
            out.push(paused_outcome(s.id, why));
        }
        out
    }

    pub fn stop(&mut self, id: u32) -> Result<Schedule, String> {
        let at = self
            .list
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| no_such(id))?;
        Ok(self.list.remove(at))
    }

    pub fn stop_all(&mut self) -> usize {
        std::mem::take(&mut self.list).len()
    }

    /// Starts paused schedule `id` again from `now`: the line to show.
    pub fn resume(&mut self, id: u32, now: Instant) -> Result<String, String> {
        let s = self
            .list
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| no_such(id))?;
        if s.active() {
            return Err(format!("schedule #{id} is not paused"));
        }
        s.paused = None;
        s.fails = 0;
        if s.runs >= s.limit {
            s.runs = 0;
        }
        let wait = match s.when {
            When::Every(d) => d,
            _ => Duration::ZERO,
        };
        s.due = now + wait;
        Ok(format!(
            "schedule #{id} resumed · next run in {}",
            left_words(wait)
        ))
    }

    /// `/schedule-task list`.
    pub fn lines(&self, now: Instant) -> Vec<String> {
        if self.list.is_empty() {
            return vec![NONE_LINE.to_string()];
        }
        self.list
            .iter()
            .map(|s| {
                let state = match (&s.paused, self.running == Some(s.id)) {
                    (_, true) => "running".to_string(),
                    (Some(why), _) => format!("paused: {why}"),
                    (None, _) => format!(
                        "next in {}",
                        left_words(s.due.saturating_duration_since(now))
                    ),
                };
                format!(
                    "  #{}  {}  {state}  runs {}/{}  {}",
                    s.id,
                    s.when.words(),
                    s.runs,
                    s.limit,
                    crate::queue::clip(&s.prompt, PROMPT_COLS)
                )
            })
            .collect()
    }

    /// The status row's tag: the next due schedule (`⏱ #1 in 4s`), or
    /// what holds it. `None` with no schedules.
    pub fn tag(&self, now: Instant, ask_open: bool) -> Option<String> {
        let clock = govrun_tui::glyph("⏱", "sched");
        if let Some(id) = self.running {
            return Some(if ask_open {
                format!("{clock} #{id} paused · ask open")
            } else {
                format!("{clock} #{id} running")
            });
        }
        let next = self
            .list
            .iter()
            .filter(|s| s.active())
            .min_by_key(|s| (s.due, s.id));
        match next {
            Some(s) if ask_open => Some(format!("{clock} #{} paused · ask open", s.id)),
            Some(s) => Some(format!(
                "{clock} #{} in {}",
                s.id,
                left_words(s.due.saturating_duration_since(now))
            )),
            None => self
                .list
                .first()
                .map(|s| format!("{clock} #{} paused", s.id)),
        }
    }
}

// ---- the harness's side -----------------------------------------------

use crate::Harness;
use crate::observer::PaneEvent;

impl Harness {
    /// Records a schedule change: a `schedule` flag reading `<who> ·
    /// session · schedule · <what>` (an ordinary flag row, so every
    /// audit reader takes it).
    fn schedule_flag(&self, who: &str, what: &str) {
        let _ = self.sink.append(&govrun_core::Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id: self.task_id,
            at: chrono::Utc::now(),
            kind: govrun_core::EventKind::Flag {
                severity: govrun_core::Severity::Low,
                rule: RULE.to_string(),
                what: format!("{who} · session · schedule · {what}"),
                where_to: None,
            },
        });
    }

    fn schedule_info(&mut self, line: String) {
        self.pane.apply(PaneEvent::Info(line));
    }

    /// Shows what ending a run or a pause did.
    fn schedule_outcome(&mut self, o: Outcome) {
        if let Some(a) = &o.audit {
            self.schedule_flag("harness", a);
        }
        if let Some(l) = o.line {
            self.pane.apply(PaneEvent::Notice(l));
        }
    }

    /// `/schedule-task …`.
    pub(crate) fn schedule_cmd(&mut self, arg: Option<&str>) {
        let now = self.pane.now();
        match parse(arg) {
            Err(e) => self.schedule_info(e),
            Ok(Cmd::List) => {
                for l in self.schedule.lines(now) {
                    self.schedule_info(l);
                }
            }
            Ok(Cmd::Add {
                when,
                times,
                prompt,
            }) => {
                let first = match when {
                    When::Every(d) | When::In(d) => d,
                    When::At(h, m) => until_at(h, m, chrono::Local::now().time()),
                };
                match self.schedule.add(when, times, &prompt, first, now) {
                    Err(e) => self.schedule_info(e),
                    Ok(s) => {
                        self.schedule_flag(
                            "user",
                            &format!(
                                "set #{} · {} · max {} {} · {}",
                                s.id,
                                s.when.words(),
                                s.limit,
                                if s.limit == 1 { "run" } else { "runs" },
                                crate::queue::clip(&prompt, PROMPT_COLS)
                            ),
                        );
                        let budget = self.pane.totals.budget.is_on();
                        self.schedule_info(Book::added_line(&s, first, budget));
                    }
                }
            }
            Ok(Cmd::Stop(Some(id))) => match self.schedule.stop(id) {
                Err(e) => self.schedule_info(e),
                Ok(_) => {
                    self.schedule_flag("user", &format!("stop #{id}"));
                    let tail = if self.schedule.running == Some(id) {
                        " · the turn running now goes on; Ctrl-C stops it"
                    } else {
                        ""
                    };
                    self.schedule_info(format!("schedule #{id} stopped{tail}"));
                }
            },
            Ok(Cmd::Stop(None)) => {
                let n = self.schedule.stop_all();
                self.schedule_flag("user", &format!("stop all ({n})"));
                self.schedule_info(format!("schedule: {n} stopped"));
            }
            Ok(Cmd::Resume(id)) => match self.schedule.resume(id, now) {
                Err(e) => self.schedule_info(e),
                Ok(line) => {
                    self.schedule_flag("user", &format!("resume #{id}"));
                    self.schedule_info(line);
                }
            },
        }
        self.schedule_show();
    }

    /// The session is busy for a schedule: a turn, an ask, a check or
    /// anything else waiting for an answer, or another run (queue, goal).
    fn schedule_busy(&self) -> bool {
        self.pane.running
            || self.awaiting > 0
            || self.pane.ask.is_some()
            || self.pane.picker.is_some()
            || self.pane.limit_wait.is_some()
            || self.pane.steer_turn.is_some()
            || self.goal.running()
            || self.queue.running
            || self.queue.current.is_some()
            || self.key_check_run.is_some()
            || self.key_held.is_some()
            || self.undo_pending.is_some()
            || self.add_dir_pending.is_some()
            || self.cd_pending.is_some()
            || self.prices_pending.is_some()
            || self.gc.is_some()
    }

    /// The status row's tag; true when it changed (a redraw).
    fn schedule_show(&mut self) -> bool {
        let tag = self.schedule.tag(self.pane.now(), self.pane.ask.is_some());
        if tag == self.pane.schedule_tag {
            return false;
        }
        self.pane.schedule_tag = tag;
        true
    }

    /// Called on every pump: a due schedule runs when the session is
    /// idle; a tick that comes due while it is busy is skipped. True when
    /// something on screen changed.
    pub(crate) fn schedule_poll(&mut self) -> bool {
        if self.schedule.list.is_empty() {
            return self.schedule_show();
        }
        let now = self.pane.now();
        if self.schedule_busy() {
            self.schedule.skip_busy(now);
        } else if self.schedule.due(now).is_some() {
            // The same check `/goal` makes before its next turn.
            if self.pane.budget_reached_line().is_some() {
                for o in self.schedule.pause_all(BUDGET_WHY) {
                    self.schedule_outcome(o);
                }
            } else if let Some(id) = self.schedule.due(now) {
                self.schedule_fire(id);
            }
        }
        self.schedule_show()
    }

    /// Sends schedule `id`'s prompt as a user turn, marked before it.
    fn schedule_fire(&mut self, id: u32) {
        let Some((run, prompt)) = self.schedule.start(id) else {
            return;
        };
        let every = self
            .schedule
            .list
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.when.words())
            .unwrap_or_default();
        self.schedule_flag("harness", &format!("#{id} · run {run} · {every}"));
        self.pane.apply(PaneEvent::Muted(format!(
            "{} scheduled #{id} · run {run}",
            govrun_tui::glyph("⏱", "sched")
        )));
        // `schedule_done` is offered in this turn only; its asks are
        // guarded.
        self.schedule_board(true);
        self.pane.sched_turn = true;
        self.submit(&prompt);
        if !self.pane.running {
            // It did not start (the budget, mostly): nothing stays offered.
            self.schedule_board(false);
            self.pane.sched_turn = false;
            let end = if self.pane.budget_reached_line().is_some() {
                End::Budget
            } else {
                End::Failed
            };
            let now = self.pane.now();
            if let Some(o) = self.schedule.end(end, now) {
                self.schedule_outcome(o);
            }
        }
    }

    /// A turn ended with `stop` (`None`: the loop failed outright).
    pub(crate) fn schedule_turn_ended(&mut self, stop: Option<&str>) {
        if self.schedule.running.is_none() {
            return;
        }
        let mut end = stop.map_or(End::Failed, |s| End::from_stop(s, self.idle_fired));
        // A budget stop below the limit: the next call did not fit.
        if end == End::Budget && self.pane.budget_reached_line().is_none() {
            end = End::NoRoom;
        }
        let now = self.pane.now();
        let id = self.schedule.running;
        let done = self.schedule_board(false);
        self.pane.sched_turn = false;
        if let (Some(id), Some(reason)) = (id, done) {
            // The agent said what it repeats for is over: it stops.
            self.schedule.running = None;
            let _ = self.schedule.stop(id);
            let reason = crate::pane::shown(&reason);
            self.schedule_flag("agent", &format!("#{id} · stopped by the agent · {reason}"));
            self.pane.apply(PaneEvent::Notice(format!(
                "scheduled #{id} stopped by the agent · {reason}"
            )));
        } else if let Some(o) = self.schedule.end(end, now) {
            self.schedule_outcome(o);
        }
        self.schedule_show();
    }

    /// Offers `schedule_done` (or stops offering it); the reason it
    /// recorded, taken.
    fn schedule_board(&mut self, on: bool) -> Option<String> {
        let mut b = self.goal_board.lock().ok()?;
        b.scheduled = on;
        b.schedule_done.take()
    }

    /// The session's schedules go (`/clear`, `/cd`, `/resume`): `why` for
    /// the audit, recorded in the old session's task. How many went.
    pub(crate) fn schedule_drop(&mut self, why: &str) -> usize {
        let n = std::mem::take(&mut self.schedule).list.len();
        if n > 0 {
            self.schedule_flag("harness", &format!("dropped {n} · {why}"));
        }
        self.schedule_show();
        n
    }

    /// The line for `n` schedules dropped, once the new session shows.
    pub(crate) fn schedule_dropped_line(&mut self, n: usize) {
        if n > 0 {
            self.schedule_info(format!("schedule: {n} dropped with the old session"));
        }
    }

    /// The session closes: its schedules end with it.
    pub(crate) fn schedule_at_exit(&mut self) {
        let n = std::mem::take(&mut self.schedule).list.len();
        if n > 0 {
            self.schedule_flag("harness", &format!("dropped {n} · session end"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    fn add(b: &mut Book, arg: &str, now: Instant) -> Schedule {
        let Ok(Cmd::Add {
            when,
            times,
            prompt,
        }) = parse(Some(arg))
        else {
            panic!("{arg}")
        };
        let first = match when {
            When::Every(d) | When::In(d) => d,
            When::At(..) => S(60),
        };
        b.add(when, times, &prompt, first, now).unwrap()
    }

    #[test]
    fn the_forms_parse_and_anything_else_is_the_usage() {
        assert_eq!(parse(None), Ok(Cmd::List));
        assert_eq!(parse(Some("list")), Ok(Cmd::List));
        assert_eq!(
            parse(Some("every 5s  check the board and move")),
            Ok(Cmd::Add {
                when: When::Every(S(5)),
                times: None,
                prompt: "check the board and move".into()
            })
        );
        assert_eq!(
            parse(Some("every 2m --times 3 run the tests")),
            Ok(Cmd::Add {
                when: When::Every(S(120)),
                times: Some(3),
                prompt: "run the tests".into()
            })
        );
        assert_eq!(
            parse(Some("in 1h write the summary")),
            Ok(Cmd::Add {
                when: When::In(S(3600)),
                times: None,
                prompt: "write the summary".into()
            })
        );
        assert_eq!(
            parse(Some("at 09:30 standup notes")),
            Ok(Cmd::Add {
                when: When::At(9, 30),
                times: None,
                prompt: "standup notes".into()
            })
        );
        assert_eq!(parse(Some("stop 2")), Ok(Cmd::Stop(Some(2))));
        assert_eq!(parse(Some("stop #2")), Ok(Cmd::Stop(Some(2))));
        assert_eq!(parse(Some("stop all")), Ok(Cmd::Stop(None)));
        assert_eq!(parse(Some("resume 1")), Ok(Cmd::Resume(1)));
        // The prompt keeps its own spacing and quotes.
        assert_eq!(
            parse(Some("in 5s say \"hi  there\"")),
            Ok(Cmd::Add {
                when: When::In(S(5)),
                times: None,
                prompt: "say \"hi  there\"".into()
            })
        );
        for bad in [
            "every",
            "every 5s",
            "every 5 do it",
            "every 5x do it",
            "every -5s do it",
            "every 1.5m do it",
            "in 5s --times 3 once",
            "at 9:30",
            "at 24:00 x",
            "at 12:60 x",
            "at 12:5 x",
            "at noon x",
            "stop",
            "stop x",
            "stop 0",
            "resume",
            "resume all",
            "list more",
            "sometime do it",
            "every 5s --times x do it",
            "every 5s --times 3",
            "at 09:30 --times 3 x",
            "in 5s --times 3 x",
        ] {
            assert_eq!(parse(Some(bad)), Err(USAGE.to_string()), "{bad}");
        }
    }

    #[test]
    fn intervals_are_five_seconds_to_a_day_and_times_is_capped() {
        assert!(
            parse(Some("every 4s x"))
                .unwrap_err()
                .contains("the shortest is 5s")
        );
        assert!(
            parse(Some("in 4s x"))
                .unwrap_err()
                .contains("the shortest is 5s")
        );
        assert!(
            parse(Some("every 25h x"))
                .unwrap_err()
                .contains("the longest is 24h")
        );
        assert!(parse(Some("every 1441m x")).is_err());
        assert!(parse(Some("every 24h x")).is_ok());
        assert!(parse(Some("every 5s --times 10000 x")).is_ok());
        assert!(
            parse(Some("every 5s --times 10001 x"))
                .unwrap_err()
                .contains("--times takes 1 to 10000")
        );
        assert!(parse(Some("every 5s --times 0 x")).is_err());
        let now = Instant::now();
        let mut b = Book::default();
        for i in 0..MAX_SCHEDULES {
            add(&mut b, &format!("every 5s task {i}"), now);
        }
        let e = b
            .add(When::Every(S(5)), None, "one more", S(5), now)
            .unwrap_err();
        assert_eq!(
            e,
            "schedule: 5 already, the most a session holds · /schedule-task stop <id> makes room"
        );
    }

    #[test]
    fn at_is_the_next_local_time_today_or_tomorrow() {
        let t = |h, m, s| chrono::NaiveTime::from_hms_opt(h, m, s).unwrap();
        assert_eq!(until_at(9, 30, t(9, 0, 0)), S(30 * 60));
        assert_eq!(until_at(9, 30, t(9, 29, 30)), S(30));
        // Passed today, or this very minute: tomorrow.
        assert_eq!(until_at(9, 30, t(9, 30, 0)), S(24 * 3600));
        assert_eq!(until_at(9, 0, t(10, 0, 0)), S(23 * 3600));
        assert_eq!(until_at(0, 0, t(23, 59, 0)), S(60));
    }

    #[test]
    fn words_for_spans_and_time_left() {
        assert_eq!(span_words(S(5)), "5s");
        assert_eq!(span_words(S(90)), "90s");
        assert_eq!(span_words(S(300)), "5m");
        assert_eq!(span_words(S(7200)), "2h");
        assert_eq!(left_words(S(4)), "4s");
        assert_eq!(left_words(Duration::from_millis(3_200)), "4s");
        assert_eq!(left_words(Duration::ZERO), "0s");
        assert_eq!(left_words(S(119)), "119s");
        assert_eq!(left_words(S(150)), "3m");
        assert_eq!(left_words(S(2 * 3600 + 14 * 60)), "2h 14m");
        assert_eq!(When::Every(S(5)).words(), "every 5s");
        assert_eq!(When::At(7, 5).words(), "at 07:05");
    }

    #[test]
    fn with_no_budget_set_the_confirmation_says_so() {
        let now = Instant::now();
        let mut b = Book::default();
        let s = add(&mut b, "every 5s check the board", now);
        assert_eq!(
            Book::added_line(&s, S(5), false),
            "scheduled #1 · every 5s · first run in 5s · stops after 200 runs · no budget set · /budget <usd> sets one · /schedule-task stop 1"
        );
        let s = add(&mut b, "in 10m x", now);
        assert_eq!(
            Book::added_line(&s, S(600), false),
            "scheduled #2 · once · first run in 10m · no budget set · /budget <usd> sets one · /schedule-task stop 2"
        );
    }

    #[test]
    fn a_failed_one_off_says_it_failed_and_how_to_run_it_again() {
        let t0 = Instant::now();
        let mut b = Book::default();
        add(&mut b, "in 5s once", t0);
        b.start(1);
        let o = b.end(End::Failed, t0).unwrap();
        assert_eq!(
            o.line.as_deref(),
            Some(
                "schedule #1 failed · its turn did not finish · /schedule-task resume 1 runs it again"
            )
        );
        assert_eq!(b.list.len(), 1, "kept, paused, to run again");
        assert_eq!(b.due(t0 + S(60)), None);
        assert!(b.resume(1, t0).is_ok());
        assert_eq!(b.due(t0), Some(1));
    }

    #[test]
    fn the_confirmation_says_what_how_often_first_run_and_how_to_stop() {
        let now = Instant::now();
        let mut b = Book::default();
        let s = add(&mut b, "every 5s check the board", now);
        assert_eq!(
            Book::added_line(&s, S(5), true),
            "scheduled #1 · every 5s · first run in 5s · stops after 200 runs or at the budget · /schedule-task stop 1"
        );
        let s = add(&mut b, "every 1m --times 3 x", now);
        assert_eq!(
            Book::added_line(&s, S(60), true),
            "scheduled #2 · every 1m · first run in 60s · stops after 3 runs or at the budget · /schedule-task stop 2"
        );
        let s = add(&mut b, "in 10m x", now);
        assert_eq!(
            Book::added_line(&s, S(600), true),
            "scheduled #3 · once · first run in 10m · stops at the budget · /schedule-task stop 3"
        );
        let s = add(&mut b, "at 09:30 x", now);
        assert_eq!(
            Book::added_line(&s, S(3600), true),
            "scheduled #4 · once at 09:30 · first run in 60m · stops at the budget · /schedule-task stop 4"
        );
    }

    #[test]
    fn a_busy_tick_is_skipped_never_queued_and_the_interval_runs_from_the_turn_end() {
        let t0 = Instant::now();
        let mut b = Book::default();
        add(&mut b, "every 5s look", t0);
        assert_eq!(b.due(t0 + S(4)), None);
        assert_eq!(b.due(t0 + S(5)), Some(1));
        // Busy when it came due: skipped, the next from now.
        b.skip_busy(t0 + S(7));
        assert_eq!(b.due(t0 + S(11)), None);
        assert_eq!(b.due(t0 + S(12)), Some(1));
        // Idle at 12 s: it runs; a 20 s turn ends at 32 s.
        assert_eq!(b.start(1), Some((1, "look".to_string())));
        assert_eq!(b.running, Some(1));
        // While its own turn runs it is never due again.
        assert_eq!(b.due(t0 + S(30)), None);
        assert_eq!(b.end(End::Ok, t0 + S(32)).unwrap().line, None);
        assert_eq!(b.running, None);
        assert_eq!(b.due(t0 + S(36)), None);
        assert_eq!(b.due(t0 + S(37)), Some(1));
        // A one-off that came due while busy waits and runs once idle.
        let mut b = Book::default();
        add(&mut b, "in 5s once", t0);
        b.skip_busy(t0 + S(9));
        assert_eq!(b.due(t0 + S(9)), Some(1));
        b.start(1);
        let o = b.end(End::Ok, t0 + S(10)).unwrap();
        assert_eq!(o.line.as_deref(), Some("schedule #1 done · it ran once"));
        assert!(b.list.is_empty());
    }

    #[test]
    fn it_pauses_at_its_run_limit_after_three_failures_and_on_ctrl_c() {
        let t0 = Instant::now();
        let mut b = Book::default();
        add(&mut b, "every 5s --times 2 x", t0);
        b.start(1);
        assert_eq!(b.end(End::Ok, t0).unwrap().line, None);
        b.start(1);
        let o = b.end(End::Ok, t0).unwrap();
        assert_eq!(
            o.line.as_deref(),
            Some(
                "schedule #1 paused · ran 2 times, its limit · /schedule-task resume 1 runs it again"
            )
        );
        assert_eq!(b.due(t0 + S(3600)), None);
        assert!(b.resume(1, t0).is_ok());
        assert_eq!(b.list[0].runs, 0);
        assert_eq!(b.due(t0 + S(5)), Some(1));

        // The default limit is 200 runs.
        let mut b = Book::default();
        assert_eq!(add(&mut b, "every 5s x", t0).limit, DEFAULT_RUNS);

        // Three failed turns in a row; a good one in between resets it.
        let mut b = Book::default();
        add(&mut b, "every 5s x", t0);
        for end in [End::Failed, End::Failed, End::Ok, End::Failed, End::Failed] {
            b.start(1);
            assert_eq!(b.end(end, t0).unwrap().line, None);
        }
        b.start(1);
        let o = b.end(End::Failed, t0).unwrap();
        assert_eq!(
            o.line.as_deref(),
            Some(
                "schedule #1 paused · 3 failed turns in a row · /schedule-task resume 1 starts it again"
            )
        );
        assert!(o.audit.unwrap().contains("paused: 3 failed turns in a row"));

        // Ctrl-C pauses at once.
        let mut b = Book::default();
        add(&mut b, "every 5s x", t0);
        b.start(1);
        let o = b.end(End::ByYou, t0).unwrap();
        assert_eq!(
            o.line.as_deref(),
            Some("schedule #1 paused · stopped by you · /schedule-task resume 1 starts it again")
        );
        assert_eq!(b.tag(t0, false).as_deref(), Some("⏱ #1 paused"));
        assert_eq!(
            b.resume(1, t0),
            Ok("schedule #1 resumed · next run in 5s".to_string())
        );
        assert_eq!(
            b.resume(1, t0),
            Err("schedule #1 is not paused".to_string())
        );
        assert_eq!(
            b.resume(9, t0),
            Err("schedule #9: no such schedule · /schedule-task list".to_string())
        );

        // The budget.
        let mut b = Book::default();
        add(&mut b, "every 5s x", t0);
        b.start(1);
        let o = b.end(End::Budget, t0).unwrap();
        assert_eq!(
            o.line.as_deref(),
            Some(
                "schedule #1 paused · session budget reached · /budget <usd>, then /schedule-task resume 1"
            )
        );
        // Only the pre-call check stopped it: the limit is not reached.
        let mut b = Book::default();
        add(&mut b, "every 5s x", t0);
        b.start(1);
        let o = b.end(End::NoRoom, t0).unwrap();
        assert_eq!(
            o.line.as_deref(),
            Some(
                "schedule #1 paused · the budget leaves no room for the next call · /budget <usd>, then /schedule-task resume 1"
            )
        );
        let mut b = Book::default();
        add(&mut b, "every 5s x", t0);
        add(&mut b, "every 9s y", t0);
        assert_eq!(b.pause_all("session budget reached").len(), 2);
        assert_eq!(b.due(t0 + S(60)), None);
    }

    #[test]
    fn stop_list_and_the_status_tag() {
        let t0 = Instant::now();
        let mut b = Book::default();
        assert_eq!(b.tag(t0, false), None);
        assert_eq!(b.lines(t0), vec![NONE_LINE.to_string()]);
        add(
            &mut b,
            "every 5s check the board and make the best move you can find",
            t0,
        );
        add(&mut b, "in 2m y", t0);
        assert_eq!(b.tag(t0 + S(1), false).as_deref(), Some("⏱ #1 in 4s"));
        assert_eq!(
            b.tag(t0 + S(1), true).as_deref(),
            Some("⏱ #1 paused · ask open")
        );
        assert_eq!(
            b.lines(t0 + S(1)),
            vec![
                "  #1  every 5s  next in 4s  runs 0/200  check the board and make the best move you can …".to_string(),
                "  #2  in 2m  next in 119s  runs 0/1  y".to_string(),
            ]
        );
        b.start(1);
        assert_eq!(b.tag(t0 + S(6), false).as_deref(), Some("⏱ #1 running"));
        b.end(End::Ok, t0 + S(6));
        assert_eq!(b.stop(1).unwrap().id, 1);
        assert_eq!(b.tag(t0 + S(7), false).as_deref(), Some("⏱ #2 in 113s"));
        assert_eq!(
            b.stop(1).unwrap_err(),
            "schedule #1: no such schedule · /schedule-task list"
        );
        assert_eq!(b.stop_all(), 1);
        assert_eq!(b.tag(t0, false), None);
        // Ids are not reused within the session.
        assert_eq!(add(&mut b, "every 5s z", t0).id, 3);
    }

    #[test]
    fn a_failure_is_a_provider_error_or_the_idle_limit_and_ctrl_c_is_yours() {
        assert_eq!(End::from_stop("end_turn", false), End::Ok);
        assert_eq!(End::from_stop("max_tool_calls", false), End::Ok);
        assert_eq!(End::from_stop("provider_error", false), End::Failed);
        assert_eq!(End::from_stop("interrupted", false), End::ByYou);
        assert_eq!(End::from_stop("stopped_by_you", false), End::ByYou);
        assert_eq!(End::from_stop("interrupted", true), End::Failed);
        assert_eq!(End::from_stop("budget", false), End::Budget);
    }
}
