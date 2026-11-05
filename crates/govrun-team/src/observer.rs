//! The observer a child agent reports to. It keeps the child's text for
//! the result (the parent's transcript does not stream it) and passes the
//! child's tool rows, asks and notes up to the parent's observer with the
//! member's name in front.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_agent::{AskView, NoteKind, StatusLine, ToolCallView, TurnObserver};
use uuid::Uuid;

use crate::handback::Handback;
use crate::{Status, Team};

/// Bytes of a child's text kept (the tail; the start is dropped past it).
pub const TEXT_CAP: usize = 256 * 1024;

/// Drops the front of `s` so it holds at most `cap` bytes.
fn keep_tail(s: &mut String, cap: usize) {
    if s.len() <= cap {
        return;
    }
    let mut cut = s.len() - cap;
    while !s.is_char_boundary(cut) {
        cut += 1;
    }
    s.drain(..cut);
}

/// What a sub-agent is doing, for the idle limit: when it last showed
/// activity and whether anything is in flight. A model call, a tool, a
/// check or a wait for a provider limit in flight is activity even when it
/// says nothing (each has its own timeout), so only a sub-agent with
/// nothing in flight and nothing heard for the limit is idle.
#[derive(Debug)]
pub struct IdleWatch {
    last: Mutex<Instant>,
    tools: AtomicI64,
    model: AtomicBool,
    sensor: AtomicBool,
    limit_wait: AtomicBool,
}

impl Default for IdleWatch {
    fn default() -> Self {
        IdleWatch {
            last: Mutex::new(Instant::now()),
            tools: AtomicI64::new(0),
            model: AtomicBool::new(false),
            sensor: AtomicBool::new(false),
            limit_wait: AtomicBool::new(false),
        }
    }
}

impl IdleWatch {
    /// Something happened: the clock restarts.
    pub fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn in_flight(&self) -> bool {
        self.tools.load(Ordering::Relaxed) > 0
            || self.model.load(Ordering::Relaxed)
            || self.sensor.load(Ordering::Relaxed)
            || self.limit_wait.load(Ordering::Relaxed)
    }

    /// How long nothing has been heard while nothing is in flight; `None`
    /// while something is in flight.
    pub fn idle_for(&self) -> Option<Duration> {
        if self.in_flight() {
            return None;
        }
        Some(
            self.last
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .elapsed(),
        )
    }

    /// Test hook: forgets everything in flight, as a sub-agent that
    /// stalled with nothing running would look.
    #[doc(hidden)]
    pub fn clear_in_flight_for_test(&self) {
        self.tools.store(0, Ordering::Relaxed);
        self.model.store(false, Ordering::Relaxed);
        self.sensor.store(false, Ordering::Relaxed);
        self.limit_wait.store(false, Ordering::Relaxed);
        self.touch();
    }

    /// A model call went out.
    pub fn call_started(&self) {
        self.model.store(true, Ordering::Relaxed);
        self.touch();
    }

    /// A tool call started: the model call that asked for it is over.
    pub fn tool_started(&self) {
        self.model.store(false, Ordering::Relaxed);
        self.tools.fetch_add(1, Ordering::Relaxed);
        self.touch();
    }

    /// A tool call ended.
    pub fn tool_finished(&self) {
        let _ = self
            .tools
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some((n - 1).max(0))
            });
        self.touch();
    }

    fn sensor(&self, on: bool) {
        self.sensor.store(on, Ordering::Relaxed);
        self.touch();
    }

    fn limit_wait(&self, on: bool) {
        self.limit_wait.store(on, Ordering::Relaxed);
        self.touch();
    }
}

#[derive(Default)]
struct Transcript {
    /// Everything the child said.
    all: String,
    /// What it said since its last tool call: its answer, once it is done.
    last: String,
}

/// Forwards a child's activity to its parent's observer.
pub struct ChildObserver {
    name: String,
    parent: Arc<dyn TurnObserver>,
    text: Mutex<Transcript>,
    member: Option<(Team, Uuid)>,
    watch: Option<Arc<IdleWatch>>,
    /// What the child's calls did, for its hand-back.
    handback: Mutex<Handback>,
}

impl ChildObserver {
    /// An observer for the child called `name`, reporting to `parent`.
    pub fn new(name: impl Into<String>, parent: Arc<dyn TurnObserver>) -> Self {
        Self {
            name: name.into(),
            parent,
            text: Mutex::new(Transcript::default()),
            member: None,
            watch: None,
            handback: Mutex::new(Handback::default()),
        }
    }

    /// Reports every sign of life to `watch` (the idle limit).
    pub(crate) fn with_watch(mut self, watch: Arc<IdleWatch>) -> Self {
        self.watch = Some(watch);
        self
    }

    fn alive(&self) {
        if let Some(w) = &self.watch {
            w.touch();
        }
    }

    /// Also keeps the member's row in `team` current.
    pub(crate) fn for_member(mut self, team: Team, id: Uuid) -> Self {
        self.member = Some((team, id));
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The child's answer: what it said after its last tool call, or all it
    /// said when that is empty.
    pub fn text(&self) -> String {
        let t = self.text.lock().unwrap_or_else(|e| e.into_inner());
        if t.last.trim().is_empty() {
            t.all.trim().to_string()
        } else {
            t.last.trim().to_string()
        }
    }

    /// Forgets the text of the last turn (a new turn starts).
    pub(crate) fn reset(&self) {
        *self.text.lock().unwrap_or_else(|e| e.into_inner()) = Transcript::default();
        *self.handback.lock().unwrap_or_else(|e| e.into_inner()) = Handback::default();
    }

    /// The hand-back of the turn so far, its `not done:` line taken from
    /// `final_text`.
    pub fn handback(&self, final_text: &str) -> Handback {
        let mut h = self
            .handback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        h.finish(final_text);
        h
    }

    fn prefixed(&self, call: &ToolCallView) -> ToolCallView {
        ToolCallView {
            call_id: format!("{}:{}", self.name, call.call_id),
            tool: format!("{} · {}", self.name, call.tool),
            summary: call.summary.clone(),
            bytes_returned: call.bytes_returned,
            subject: call.subject.clone(),
            change: call.change.clone(),
            image: call.image,
            shown: call.shown.clone(),
            result: call.result.clone(),
        }
    }

    fn touch(&self, f: impl FnOnce(&mut crate::Member)) {
        if let Some((team, id)) = &self.member {
            team.update(*id, f);
        }
    }
}

impl TurnObserver for ChildObserver {
    fn text_delta(&self, s: &str) {
        self.alive();
        let mut t = self.text.lock().unwrap_or_else(|e| e.into_inner());
        t.all.push_str(s);
        t.last.push_str(s);
        keep_tail(&mut t.all, TEXT_CAP);
        keep_tail(&mut t.last, TEXT_CAP);
    }

    fn call_started(&self) {
        if let Some(w) = &self.watch {
            w.call_started();
        }
    }

    fn sensor_started(&self, _command: &str) {
        if let Some(w) = &self.watch {
            w.sensor(true);
        }
    }

    fn sensor_finished(&self, _view: &govrun_agent::observer::SensorView) {
        if let Some(w) = &self.watch {
            w.sensor(false);
        }
    }

    fn decision_call(
        &self,
        _purpose: &str,
        _answers: &[govrun_core::AuditAnswer],
        _cost_usd: f64,
        _latency_ms: u64,
    ) {
        self.alive();
    }

    fn steered(&self, _text: &str) {
        self.alive();
    }

    fn tool_started(&self, call: &ToolCallView) {
        if let Some(w) = &self.watch {
            w.tool_started();
        }
        {
            let mut t = self.text.lock().unwrap_or_else(|e| e.into_inner());
            if !t.all.is_empty() && !t.all.ends_with('\n') {
                t.all.push('\n');
            }
            t.last.clear();
        }
        self.parent.tool_started(&self.prefixed(call));
    }

    fn tool_finished(&self, call: &ToolCallView, outcome_summary: &str, verdict: &str) {
        if let Some(w) = &self.watch {
            w.tool_finished();
        }
        self.touch(|m| {
            m.steps += 1;
            if m.status == Status::Waiting {
                m.status = Status::Running;
            }
        });
        self.parent
            .tool_finished(&self.prefixed(call), outcome_summary, verdict);
    }

    fn status(&self, line: StatusLine) {
        self.alive();
        // A grandchild's line passes through to the parent: it is never
        // this member's own figures.
        if !line.from_child {
            self.touch(|m| {
                m.tokens_in = line.input_tokens;
                m.tokens_out = line.output_tokens;
                m.cost_micro_usd = line.cost_micro_usd;
                m.context_tokens = line.context_tokens;
            });
        }
        self.parent.status(StatusLine {
            model: format!("{} · {}", self.name, line.model),
            from_child: true,
            ..line
        });
    }

    fn context_line(&self, _line: &str) {
        self.alive();
    }

    fn ask(&self, ask: AskView) {
        self.alive();
        self.touch(|m| m.status = Status::Waiting);
        self.parent.ask(AskView {
            tool: format!("{} · {}", self.name, ask.tool),
            ..ask
        });
    }

    fn note(&self, kind: NoteKind, text: &str) {
        self.alive();
        self.parent.note(kind, &format!("{} · {text}", self.name));
    }

    /// A child waiting out a usage limit shows on the parent as a count
    /// (`1 child waiting for a limit`), never as the parent's own wait.
    fn limit_wait(&self, line: Option<&str>) {
        if let Some(w) = &self.watch {
            w.limit_wait(line.is_some());
        }
        self.parent.child_limit_wait(&self.name, line.is_some());
    }

    fn child_limit_wait(&self, child: &str, waiting: bool) {
        self.parent
            .child_limit_wait(&format!("{} · {child}", self.name), waiting);
    }

    /// Kept for the hand-back; a grandchild's calls never reach here (its
    /// own observer keeps them), so nothing is passed up.
    fn call_done(&self, record: &govrun_agent::facts::CallRecord, text: &str, verdict: &str) {
        let workspace = self.member.as_ref().map(|(t, _)| t.workspace.clone());
        let workspace = workspace.unwrap_or_default();
        self.handback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(&workspace, record, text, verdict);
    }
}
