//! The governed turn, top to bottom.
//!
//! ```text
//! 0  BEGIN     new turn, memory digest into L1, user input into L3, log it;
//!              guides into L0 on the first turn, repository map into L1
//! 1  COMPOSE   assemble the ledger into a request
//! 2  BUDGET    cancel and spend limit; compact BEFORE the call when over the cap;
//!              then the hard guard fits the request under window - reserve
//! 3  CALL      one provider call, streamed to the pane, priced and audited
//! 4  DECIDE    assistant blocks into L3; no tool calls means the turn ends
//! 5  ACT       every call through the gate, then run, then the stop rules
//!    5d SENSE  after the response's last edit: sensors once, correction,
//!              a guide at a rule's second fire, a pause at its third
//! 6  LOOP      demote consumed results to stubs, back to 1
//! 7  CLOSE     extract facts into memory, log the end, report
//! ```
//!
//! Every stop is one of [`StopCause`] and is decided by counters and
//! config, never by timing, so the same inputs take the same path.

/// The note under a call whose provider sent no usage: its cost is unknown.
pub const NO_USAGE_NOTE: &str = "cost unknown · the provider sent no usage";

use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use futures_util::{FutureExt, StreamExt};
use govrun_context::{
    CompactOpts, ContextError, EntryId, EntryKind, FitAction, FitReport, Layer, SpillHandle,
    output_budget, reserve_for,
};
use govrun_core::VerdictKind;
use govrun_core::savings::SavingSource;
use govrun_govern::{AskAnswer, Effect, Flag, GateDecision, Source};
use govrun_provider::{
    Block, Cost, ModelInfo, ProviderError, Request, Response, StreamEvent, StreamSink, Usage,
};
use govrun_tools::{Intent, ToolCall, ToolError, ToolOutcome, WebNeed};
use tokio_util::sync::CancellationToken;

use crate::behaviour as bh;
use crate::facts::{self, CallRecord};
use crate::observer::{AskView, NoteKind, StatusLine, ToolCallView, TurnObserver};
use crate::render::{self, SPILL_FAILED, canonical};
use crate::session::{self, SessionLine};
use crate::spillq::Queued;
use crate::strategy::{Plan, SERVED};
use crate::{Agent, AgentError, DEFAULT_MAX_OUTPUT, StopCause, TurnReport, notes};

/// Tools whose calls in one response may run concurrently.
const READ_ONLY: [&str; 3] = ["read", "glob", "grep"];

/// One model call's wait for a usage limit.
struct LimitState {
    started: Instant,
    tries: u32,
    /// A waiting line went to the observer.
    shown: bool,
    /// The reset time of the previous try, if any (`Some(None)`: a try
    /// without one).
    recorded: Option<Option<chrono::DateTime<chrono::Utc>>>,
}

impl LimitState {
    fn new() -> Self {
        LimitState {
            started: Instant::now(),
            tries: 0,
            shown: false,
            recorded: None,
        }
    }
}

/// How a wait for a usage limit came out.
enum LimitOutcome {
    /// Send the call again.
    Again,
    /// The user stopped it (Esc, Ctrl-C).
    Stopped,
    /// Past the cap: the call fails with this error.
    GaveUp(ProviderError),
}

/// Up to `max` of jitter, from the clock's nanoseconds.
fn jitter(max: std::time::Duration) -> std::time::Duration {
    let cap = max.as_millis() as u64;
    if cap == 0 {
        return std::time::Duration::ZERO;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    std::time::Duration::from_millis(nanos % cap)
}

/// Identical calls with this much tool time between them (other calls
/// running from one's result to the next one's start) do not count as
/// repeats.
pub const STUCK_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// A result as the model gets it, for the stuck detector: its text (with
/// any file the harness inlined) and the bytes of its image.
/// At most [`FINGERPRINT_HEAD`] bytes of each, plus its whole length.
fn result_fingerprint(text: &str, image: Option<&[u8]>) -> u64 {
    use std::hash::{Hash, Hasher};
    let head = |b: &[u8], h: &mut std::hash::DefaultHasher| {
        b.len().hash(h);
        b[..b.len().min(FINGERPRINT_HEAD)].hash(h);
    };
    let mut h = std::hash::DefaultHasher::new();
    head(text.as_bytes(), &mut h);
    image.is_some().hash(&mut h);
    if let Some(i) = image {
        head(i, &mut h);
    }
    h.finish()
}

/// How much of a result its fingerprint reads.
const FINGERPRINT_HEAD: usize = 256 * 1024;

/// Times in a row a call's changed result may start the other calls'
/// counts over; past it the call looks like a clock and its changes no
/// longer do, until it answers something it answered before.
const CHANGE_RESETS_MAX: u8 = 2;

/// State of one turn.
struct Turn {
    number: u32,
    started: Instant,
    usage: Usage,
    cost: Cost,
    tool_calls: u32,
    compactions: u32,
    /// Stuck detector: (tool, canonical input) repeated this many times
    /// with the same result and nothing changed between, the tool time
    /// ([`Turn::tool_time`]) at its last result, and that result's
    /// fingerprint ([`result_fingerprint`]).
    seen: HashMap<String, (u8, std::time::Duration, u64)>,
    /// Every result fingerprint this turn: a call's first result that is
    /// none of these is new information.
    results: std::collections::HashSet<u64>,
    /// Per call key: its changed results in a row that reset the others,
    /// whether it now looks like a clock, and every result it gave.
    changes: HashMap<String, (u8, bool, std::collections::HashSet<u64>)>,
    /// Wall time spent inside tool calls this turn (the detector's clock):
    /// never the model's time or a person's answer to an ask.
    tool_time: std::time::Duration,
    /// [`Turn::tool_time`] when the calls now running started.
    tool_base: std::time::Duration,
    /// When the calls now running started, by the wall clock: a linked
    /// file an MCP result may carry was written after it.
    ran_wall: Option<std::time::SystemTime>,
    /// The files inlined into an MCP call's result, by call id, for its
    /// audit row.
    inlined: HashMap<String, Vec<std::path::PathBuf>>,
    repeat_noted: bool,
    failed_edits: u8,
    edits_noted: bool,
    /// Consecutive responses whose calls were all refused.
    refused_streak: u32,
    /// Results the model has not seen yet; consumed by the next call.
    unseen: Vec<String>,
    assistant_text: Vec<String>,
    records: Vec<CallRecord>,
    /// Spill writes from the ledger, flushed off the runtime thread.
    spill: Queued,
    /// Files edited or written since the sensors last ran.
    edited: Vec<std::path::PathBuf>,
    /// Our estimate of the request last composed (what the next call sends).
    sent_estimate: u32,
    /// Input tokens of calls cut mid-stream this turn (Ctrl-C while the
    /// model streamed): the request estimates, since the provider reported
    /// and priced nothing for them.
    cut_input: u32,
    /// Output tokens counted from the stream.
    streamed_output: u32,
    /// Images sent this turn (attachments and reads), for the per-turn
    /// limit.
    images: u32,
    /// A provider "prompt too long" was already answered with a refit.
    overflow_retried: bool,
    /// The pre-call budget check stopped the turn and said so.
    budget_noted: bool,
    /// A behaviour rule's word for the next call's row (`error ·
    /// phantom-path`), set once the call ran.
    row_tag: Option<&'static str>,
}

/// How a call failed.
enum CallFailed {
    Stop(StopCause),
    /// The provider said the prompt does not fit its window.
    Overflow(String),
}

/// Refits allowed before a call, when rendering moves the estimate.
const FIT_ROUNDS: usize = 3;

/// True for the providers' "prompt too long" answers: Anthropic's 400
/// `invalid_request_error` (`prompt is too long`), OpenAI's
/// `context_length_exceeded` (`maximum context length`).
///
/// `ProviderError` keeps only the provider's message (not its type or
/// code), so the message must START with one of these phrases: a 400 that
/// merely quotes user content containing them does not trigger a refit.
pub(crate) fn is_context_overflow(e: &ProviderError) -> bool {
    let ProviderError::BadRequest(m) = e else {
        return false;
    };
    let m = m.trim_start().to_ascii_lowercase();
    [
        "prompt is too long",
        "this model's maximum context length",
        "maximum context length",
        "context_length_exceeded",
        "context length exceeded",
        "context window exceeded",
        "input is too long",
    ]
    .iter()
    .any(|p| m.starts_with(p))
}

/// Characters of a provider error shown in the transcript, at most.
const ERROR_NOTE_CHARS: usize = 120;

/// Characters of a model-call error shown in the transcript: long enough
/// for a provider's own reason after the hint.
const MODEL_ERROR_NOTE_CHARS: usize = 320;

/// A model-call error for the transcript: its first line, secrets
/// masked, at most [`MODEL_ERROR_NOTE_CHARS`] characters, cut at a word.
pub fn model_error_note(text: &str) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    let (clean, _) = govrun_tools::secrets::redact(first);
    if clean.chars().count() <= MODEL_ERROR_NOTE_CHARS {
        return clean;
    }
    let cut: String = clean.chars().take(MODEL_ERROR_NOTE_CHARS - 1).collect();
    let whole = match cut.rfind(' ') {
        Some(at) if at > MODEL_ERROR_NOTE_CHARS / 2 => &cut[..at],
        _ => cut.as_str(),
    };
    format!("{}…", whole.trim_end())
}

/// A provider error for the transcript: its first line, secrets masked,
/// at most 120 characters.
pub(crate) fn short_error(text: &str) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    let (clean, _) = govrun_tools::secrets::redact(first);
    if clean.chars().count() > ERROR_NOTE_CHARS {
        let mut t: String = clean.chars().take(ERROR_NOTE_CHARS - 1).collect();
        t.push('…');
        t
    } else {
        clean
    }
}

/// Seen results are demoted to stubs once they hold this many tokens
/// together (one cache rebuild per batch, not one per step).
pub(crate) const DEMOTE_BATCH_TOKENS: u32 = govrun_context::DEMOTE_BATCH_TOKENS;

/// The smallest window the TOON legend goes into L0 for.
const LEGEND_MIN_WINDOW: u32 = 8_192;

/// Output tokens a request must leave room for, at least.
pub const OUTPUT_FLOOR: u32 = 256;

/// The pre-call budget check's verdict: send with this reply allowance,
/// or stop before sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Afford {
    Send(u32),
    Stop,
}

/// Whether a call of `input_tokens` (our estimate) asking for up to
/// `max_output` reply tokens fits in `remaining` micro-USD on model `m`,
/// at its worst: the estimate plus 10 % (it can undercount), at the
/// higher of the uncached and the cache-write input price. The reply
/// allowance is cut to what is left after the input; below `floor` (and
/// below what was asked) the call is not worth sending, and below the
/// provider's own minimum ([`ModelInfo::min_output`]) it would not be
/// kept. A model with no price is never stopped or capped.
pub fn afford(
    m: &ModelInfo,
    input_tokens: u32,
    max_output: u32,
    remaining: u64,
    floor: u32,
) -> Afford {
    afford_with_margin(m, input_tokens, max_output, remaining, floor, 110)
}

/// [`afford`] with the input estimate raised by `margin_pct` percent
/// instead of 110: 125 for a count no provider has calibrated (the
/// summarizer's and `/learn deep`'s heuristic counts).
pub fn afford_with_margin(
    m: &ModelInfo,
    input_tokens: u32,
    max_output: u32,
    remaining: u64,
    floor: u32,
    margin_pct: u64,
) -> Afford {
    let in_price = m.input_per_mtok.max(m.cache_write_per_mtok).max(0.0);
    let out_price = m.output_per_mtok.max(0.0);
    if in_price == 0.0 && out_price == 0.0 {
        return Afford::Send(max_output);
    }
    // tokens * (USD per million tokens) is micro-USD; `as` saturates.
    let worst_tokens = u64::from(input_tokens)
        .saturating_mul(margin_pct.max(100))
        .saturating_add(99)
        / 100;
    let input_cost = (worst_tokens as f64 * in_price).ceil() as u64;
    if in_price > 0.0 && input_cost >= remaining {
        return Afford::Stop;
    }
    let left = remaining.saturating_sub(input_cost);
    if out_price == 0.0 {
        return Afford::Send(max_output);
    }
    // The provider may send more than asked (a Responses model's raised
    // cap): what it sends is what can be billed.
    let min = m.min_output();
    let fits = (left as f64 / out_price).floor();
    if fits >= f64::from(max_output.max(min)) {
        return Afford::Send(max_output);
    }
    let fits = fits as u32;
    if fits < floor.max(min) {
        Afford::Stop
    } else {
        Afford::Send(fits)
    }
}

/// The smallest window the output floor is enforced for (the smallest
/// real local-model window).
const FLOOR_MIN_WINDOW: u32 = 4_096;

/// The error kind of a call review held (see [`crate::review`]).
const HELD_KIND: &str = "Held";

/// One call after the gate saw it (step 5a).
enum Slot {
    /// Allowed: run it against the intent the gate saw.
    Run {
        intent: Intent,
        verdict: &'static str,
    },
    /// Settled without running: refused, or the tool rejected the input.
    Settled {
        text: String,
        verdict: &'static str,
        intent: Option<Intent>,
        /// The ToolError variant when the tool rejected the input.
        error: Option<&'static str>,
    },
    /// Cancelled while waiting for the user.
    Interrupted,
}

impl Agent {
    /// Runs one turn for `user_input` until the model ends it or a stop
    /// rule fires. `cancel` is checked before every call and while the
    /// model streams.
    ///
    /// Tools run inside the turn see it through [`crate::scope::current`].
    pub async fn run_turn(
        &mut self,
        user_input: &str,
        cancel: CancellationToken,
    ) -> Result<TurnReport, AgentError> {
        // Review's count of `decide` calls starts over with each turn.
        self.gate.decision_routing().review_turn_started();
        // `wait`'s count of waits in a row starts over with each turn.
        if let Some(b) = &self.goal_board
            && let Ok(mut b) = b.lock()
        {
            b.waits = 0;
            b.waited = false;
        }
        let scope = crate::scope::TurnScope {
            task_id: self.gate.task_id(),
            model: self.cfg.model.clone(),
            cancel: cancel.clone(),
            budget_remaining: self.budget_remaining(),
            budget_left: Some(self.budget_left_fn()),
            observer: self.observer.clone(),
            gate: self.gate.clone(),
            asks: self.asks.clone(),
        };
        crate::scope::within(scope, self.run_turn_scoped(user_input, cancel)).await
    }

    async fn run_turn_scoped(
        &mut self,
        user_input: &str,
        cancel: CancellationToken,
    ) -> Result<TurnReport, AgentError> {
        if self.cfg.max_turns > 0 && self.turns_run >= self.cfg.max_turns {
            return Err(AgentError::MaxTurns(self.cfg.max_turns));
        }

        // 0  BEGIN: new turn, memory digest into L1, the user input into L3.
        let number = self.ledger.begin_turn();
        // This turn's checkpoints are never evicted while it runs (nor,
        // for a subagent, its parent's running turn).
        let _checkpoint_turn = self.toolbox.fence().checkpoints().map(|s| s.begin_turn());
        self.turns_run += 1;
        let mut t = Turn::new(number);
        self.behaviour_state().begin_turn(user_input);
        self.strategy_turn_start(number);
        self.ensure_legend();
        let l1_before = self.l1_text();
        let first = self.digest_entry.is_none() && self.turns_run == 1;
        self.refresh_digest().await;
        self.harness_begin(user_input).await;
        self.refresh_instructions().await;
        self.task_start_hook(user_input).await;
        if self.prefix_refresh && !first && self.l1_text() != l1_before {
            self.observer.note(
                NoteKind::Compaction,
                "context: prefix changed · cache will rebuild",
            );
        }
        self.prefix_refresh = false;
        let user_entry =
            self.ledger
                .push(Layer::RecentWindow, EntryKind::UserTurn, user_input, None);
        // The user's attachments ride with the text they came with.
        t.images = self.attach_staged(user_entry);
        self.log(SessionLine::User {
            turn: number,
            text: user_input.to_string(),
        })
        .await;
        // The running turn counts: the pane reads its number while the
        // first reply streams.
        self.observer.status(self.status_line(&t));

        // `test-first`: the check runs before the first model
        // call of the attempt.
        if self.cfg.approach == crate::approach::Approach::TestFirst
            && !self.approach_state.checked_first
        {
            self.approach_state.checked_first = true;
            self.approach_check(&cancel).await;
        }
        // Lines the user steered in that no model call has answered yet.
        let mut steered: Vec<String> = Vec::new();
        let stop = loop {
            // A turn that stops here never takes a queued line.
            if let Some(stop) = self.guard(&cancel) {
                break stop;
            }
            // Messages from other agents land before the next call.
            steered.extend(self.take_incoming(number, &cancel).await);
            // 1  COMPOSE: the ledger in layer order becomes the request.
            let mut req = self.compose(&mut t);

            // 2  BUDGET: stop on cancel or when the spend limit is
            //    reached; compact before calling when over the soft cap
            //    (never after a failed call: that ends the turn at step 3).
            if let Some(stop) = self.guard(&cancel) {
                break stop;
            }
            // The soft cap applies the same compaction plan `/compact`
            // does, and says so with an `auto ·` note.
            // With the strategist on, it decides (compact at the soft cap,
            // a note under pressure); otherwise the soft cap alone.
            // `/compact auto off`: no fold at the soft cap. The hard guard
            // below still fits the request, compacting once near the window
            // rather than failing the call.
            let changed = if !self.cfg.auto_compact {
                false
            } else if self.strategy_on() {
                self.strategist_before_call(&mut t).await
            } else {
                self.cfg.context_strategies
                    && self.ledger.needs_compaction()
                    && self.auto_compact(&mut t).await
            };
            if changed {
                req = self.compose(&mut t);
                // The summarizer's call may have spent the rest.
                if let Some(stop) = self.guard(&cancel) {
                    break stop;
                }
            }
            // The hard guard, independent of the soft cap: the request
            // never exceeds window - reserve by our estimate.
            let window = self.ledger.budget().window;
            match self.fitted(req, window, &mut t).await {
                Ok(r) => req = r,
                Err(stop) => break stop,
            }
            // The spend limit before the call: never send one that could
            // pass it (its reply allowance is capped to what is left).
            if let Err(stop) = self.afford_call(&mut req, &mut t) {
                break stop;
            }

            // 3  CALL: one provider call. Rate limits and overload are
            //    retried inside the provider; a "prompt too long" is
            //    refitted at 80% of the window and retried once; any
            //    other error ends the turn.
            let response = match self.call(&req, &mut t, &cancel).await {
                Ok(r) => r,
                Err(CallFailed::Stop(stop)) => break stop,
                Err(CallFailed::Overflow(msg)) => match self.refit(msg, &mut t, &cancel).await {
                    Ok(r) => r,
                    Err(stop) => break stop,
                },
            };
            // The model has seen them.
            steered.clear();

            // 4  DECIDE: the assistant blocks go into L3. No tool calls
            //    means the model is done.
            let calls = self.record_response(&response, &mut t).await;
            if calls.is_empty() {
                break StopCause::EndTurn;
            }

            // 5  ACT: each call through the gate, then run, then the stop
            //    rules (stuck, tool call limit, budget, cancel).
            let acted = self.act(calls, &mut t, &cancel).await;

            // 5d SENSE: after the last edit of the response the sensors
            //    run once; a rule's third fire pauses the turn (stuck).
            let edited_now = !t.edited.is_empty();
            let sensed = match acted {
                Some(StopCause::Interrupted) => None,
                _ => {
                    self.sense(number, std::mem::take(&mut t.edited), &cancel)
                        .await
                }
            };
            if let Some(stop) = acted.or(sensed) {
                break stop;
            }
            // An enforced arm: the check after each edit batch,
            // and the step cap.
            if edited_now {
                self.approach_check(&cancel).await;
            }
            if self.cfg.approach.enforced() && self.approach_state.capped(self.cfg.approach) {
                break StopCause::MaxToolCalls;
            }

            // 6  LOOP: consumed and old results become one-line stubs.
            if self.cfg.context_strategies {
                self.demote(&t).await;
            }
        };

        // A stop before any model call saw the steered lines: the pane
        // puts them back in the input.
        if stop != StopCause::EndTurn && !steered.is_empty() {
            self.observer.steer_returned(&steered);
        }
        // 7  CLOSE: facts into memory, the end line, the report.
        Ok(self.close(t, stop).await)
    }

    // ---- step 0 ---------------------------------------------------------

    /// Puts the memory digest in L1 (one entry). L1 is part of the cached
    /// prefix, so it is rebuilt only at the task boundary (the first turn
    /// of this agent) or after `refresh_prefix`, never every turn.
    async fn refresh_digest(&mut self) {
        if !self.prefix_refresh {
            return;
        }
        let memory = self.memory.clone();
        let digest = tokio::task::spawn_blocking(move || memory.digest())
            .await
            .unwrap_or_default();
        match self.digest_entry {
            Some(id) => {
                self.ledger.replace_text(id, digest);
            }
            None if !digest.trim().is_empty() => {
                let id = self.ledger.push(
                    Layer::MemoryDigest,
                    EntryKind::MemoryDigest,
                    digest,
                    Some("memory".to_string()),
                );
                self.digest_entry = Some(id);
            }
            None => {}
        }
    }

    /// The TOON legend, once, in L0: every structured tool result uses the
    /// notation, so the model reads the explanation once, in the cached
    /// prefix, and no tool spec repeats it.
    fn ensure_legend(&mut self) {
        // A test-sized window (under 8k) has no room to spare for it.
        if self.ledger.budget().window < LEGEND_MIN_WINDOW {
            return;
        }
        let legend = govrun_tools::spec::LEGEND;
        let present = self
            .ledger
            .entries()
            .iter()
            .any(|e| e.kind == EntryKind::ToolSchema && e.text == legend);
        if !present {
            let id = self.ledger.push(
                Layer::StablePrefix,
                EntryKind::ToolSchema,
                legend,
                Some("toon-legend".to_string()),
            );
            self.ledger.pin(id);
        }
    }

    /// The strategist before a model call: at the soft cap the compaction
    /// plan runs (as the soft cap alone would), under pressure the model
    /// is asked for a note. True when the ledger changed.
    async fn strategist_before_call(&mut self, t: &mut Turn) -> bool {
        let mut changed = false;
        for d in self.before_call_decisions() {
            match d {
                govrun_strategy::Decision::Compact { why, .. } => {
                    let before = self.ledger.request_tokens();
                    if self.auto_compact(t).await {
                        changed = true;
                        let saved = u64::from(before.saturating_sub(self.ledger.request_tokens()));
                        // The compaction itself counted this saving.
                        self.record_strategy(t.number, &why, saved, false).await;
                    }
                }
                govrun_strategy::Decision::Advise { note, why } => {
                    self.pressure_note(&note);
                    changed = true;
                    self.record_strategy(t.number, &why, 0, true).await;
                }
                _ => {}
            }
        }
        changed
    }

    /// The task-start hook, once per new task: the first turn of an agent
    /// that was not resumed. Its text goes into L1 (source `precedent`).
    async fn task_start_hook(&mut self, user_input: &str) {
        let replay = self.replay_notes.take();
        if let Some(notes) = replay
            && self.turns_run != 1
        {
            self.start_block_hooks(user_input, Some(&notes)).await;
            return;
        }
        if self.turns_run != 1 {
            return;
        }
        self.start_block_hooks(user_input, None).await;
        let Some(hook) = self.task_start.clone() else {
            return;
        };
        let start = crate::TaskStart {
            task: user_input.to_string(),
            workspace: self.cfg.workspace.clone(),
        };
        let text = tokio::task::spawn_blocking(move || hook(&start))
            .await
            .ok()
            .flatten();
        if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
            let (text, _) = govrun_tools::secrets::redact(&text);
            self.ledger.push(
                Layer::MemoryDigest,
                EntryKind::MemoryDigest,
                text,
                Some("precedent".to_string()),
            );
        }
    }

    /// The sourced task-start hooks (lessons), in install order: each
    /// block goes into L1 under its source, its note into the session log
    /// and the pane, its counts into the audit as `LessonsApplied`. With
    /// `replay` (the first turn after a resume), only the sources whose
    /// note the log carries run again, and their block goes back into L1
    /// with no event and no note.
    async fn start_block_hooks(&mut self, user_input: &str, replay: Option<&[String]>) {
        for (source, hook) in self.start_blocks.clone() {
            if let Some(notes) = replay {
                let prefix = format!("{source}:");
                if !notes.iter().any(|n| n.starts_with(&prefix)) {
                    continue;
                }
            }
            let start = crate::TaskStart {
                task: user_input.to_string(),
                workspace: self.cfg.workspace.clone(),
            };
            let block = tokio::task::spawn_blocking(move || hook(&start))
                .await
                .ok()
                .flatten();
            let Some(block) = block.filter(|b| !b.text.trim().is_empty()) else {
                continue;
            };
            let (text, _) = govrun_tools::secrets::redact(&block.text);
            let id = self.ledger.push(
                Layer::MemoryDigest,
                EntryKind::MemoryDigest,
                text,
                Some(source.clone()),
            );
            if replay.is_some() {
                continue;
            }
            let tokens = self.ledger.get(id).map_or(0, |e| e.tokens);
            if let Some((count, sessions)) = block.lessons {
                let gate = self.gate.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    gate.lessons_applied(count, tokens, sessions)
                })
                .await;
            }
            if let Some(note) = block.note {
                self.observer
                    .note(NoteKind::Guide, &note.replacen(": ", " · ", 1));
                self.log(SessionLine::Note {
                    turn: self.turns_run,
                    text: note,
                })
                .await;
            }
        }
    }

    /// L1 as the request carries it.
    fn l1_text(&self) -> String {
        self.ledger
            .entries()
            .iter()
            .filter(|e| e.layer == Layer::MemoryDigest)
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    // ---- step 1 ---------------------------------------------------------

    /// System = L0 (cached) + L1 (uncached); messages = L2 to L4. The
    /// request is measured with the ledger's counter; what it carries
    /// beyond the entries (tool schemas, rendering) becomes the ledger's
    /// overhead, so the ledger's request estimate is this request's.
    /// `max_tokens` never asks for more than fits in the window.
    fn compose(&mut self, t: &mut Turn) -> Request {
        // Old images give way to the per-request cap (they stay as one line).
        self.ledger.cap_images(
            crate::images::SEND_BYTES_MAX,
            crate::images::SEND_BLOCKS_MAX,
        );
        let vision = self.takes_images();
        let names = self.toolbox.names();
        let delegation = names.iter().any(|n| n == "agent");
        // Review's block: only while review is on and `decide` is offered
        // (a decision model can be called).
        let review = self.gate.decision_routing().review()
            && names.iter().any(|n| n == crate::decide_tool::DECIDE_TOOL);
        let mut req = {
            let a = self.ledger.assemble();
            Request {
                system: render::system_full(&a, vision, delegation, review),
                messages: render::messages_with(&a, vision),
                tools: {
                    let mut specs = self.toolbox.specs();
                    govrun_tools::spec::note_images(&mut specs, vision);
                    specs
                },
                max_output: self.model.clamp_output(DEFAULT_MAX_OUTPUT),
                effort: self.cfg.effort,
                deadline: self.cfg.call_deadline,
            }
        };
        let estimate = render::estimate(&req, |s| self.ledger.count_text(s));
        let overhead = estimate.saturating_sub(self.ledger.used_tokens());
        self.ledger.set_overhead(overhead);
        let estimate = self.ledger.request_tokens();
        t.sent_estimate = estimate;
        req.max_output =
            output_budget(self.ledger.budget().window, estimate, req.max_output).max(1);
        req
    }

    /// Output tokens kept free for the reply in `window`.
    fn reserve(&self, window: u32) -> u32 {
        reserve_for(window, self.model.clamp_output(DEFAULT_MAX_OUTPUT))
    }

    /// Fits the ledger so the request is at most `window - reserve` by our
    /// estimate, recomposing after each fit (rendering can move the
    /// estimate). Every action is a `ContextUsage` row and a transcript
    /// note. When the brief and guides alone do not fit, the turn ends
    /// with a note; when only the current turn is still too large after
    /// everything older was shed, it is sent as is with a note (the
    /// provider's own refusal is then refitted once, see `refit`).
    async fn fitted(
        &mut self,
        req: Request,
        window: u32,
        t: &mut Turn,
    ) -> Result<Request, StopCause> {
        let req = self.fitted_inner(req, window, t).await?;
        // Never ask for a reply that cannot fit: below the floor the turn
        // ends here instead of calling the provider with max_tokens 1.
        // Windows under 4096 exist only as test fixtures (the 2k-window
        // turn tests send over-window requests to a fake provider).
        let full = self.ledger.budget().window;
        if full >= FLOOR_MIN_WINDOW
            && full.saturating_sub(self.ledger.request_tokens()) < OUTPUT_FLOOR
        {
            self.observer.note(
                NoteKind::Error,
                &format!(
                    "this model's window ({}k) leaves no room for a reply · pick a larger model with /model",
                    (full + 500) / 1000
                ),
            );
            self.audit_context_usage().await;
            return Err(StopCause::ContextWindow);
        }
        Ok(req)
    }

    async fn fitted_inner(
        &mut self,
        mut req: Request,
        window: u32,
        t: &mut Turn,
    ) -> Result<Request, StopCause> {
        let reserve = self.reserve(window);
        let limit = window.saturating_sub(reserve);
        for _ in 0..FIT_ROUNDS {
            if self.ledger.request_tokens() <= limit {
                return Ok(req);
            }
            self.observer.compacting(true);
            let report = self.fit_pass(window, reserve, t).await;
            self.observer.compacting(false);
            req = self.compose(t);
            match report.error {
                Some(e @ ContextError::WindowTooSmall { .. }) => {
                    self.observer.note(NoteKind::Error, &e.to_string());
                    self.audit_context_usage().await;
                    return Err(StopCause::ContextWindow);
                }
                Some(e) => {
                    self.current_turn_over(&e);
                    return Ok(req);
                }
                None => {}
            }
        }
        if self.ledger.request_tokens() > limit {
            self.current_turn_over(&ContextError::TurnTooLarge {
                needed: self.ledger.request_tokens().saturating_add(reserve),
                window,
            });
        }
        Ok(req)
    }

    fn current_turn_over(&self, e: &ContextError) {
        self.observer
            .note(NoteKind::Compaction, &format!("context: {e} · sent as is"));
    }

    /// One `Ledger::fit_with`, off the async thread like a compaction (the
    /// summarizer may block), then the notes, rows and spill flush.
    async fn fit_pass(&mut self, window: u32, reserve: u32, t: &mut Turn) -> FitReport {
        let summarizer = self.summarizer.clone();
        let outside = self.outside_other();
        let ledger = &mut self.ledger;
        let spill = &t.spill;
        let mut pass = move || {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                ledger.fit_with(window, reserve, summarizer.as_ref(), spill)
            }))
        };
        let multi = tokio::runtime::Handle::current().runtime_flavor()
            == tokio::runtime::RuntimeFlavor::MultiThread;
        let result = if multi {
            tokio::task::block_in_place(pass)
        } else {
            pass()
        };
        let report = match result {
            Ok(r) => r,
            Err(_) => {
                self.observer.note(
                    NoteKind::Error,
                    "context: fitting failed: the summarizer panicked",
                );
                FitReport {
                    error: Some(ContextError::TurnTooLarge {
                        needed: self.ledger.request_tokens().saturating_add(reserve),
                        window,
                    }),
                    ..FitReport::default()
                }
            }
        };
        self.log_outside_since(outside).await;
        let failed = t.spill.flush(self.spill.clone()).await;
        if !failed.is_empty() {
            self.spill_failed(&failed);
            self.lost_spills.extend(failed);
        }
        if !report.actions.is_empty() {
            self.context_shrank();
        }
        for action in &report.actions {
            let folded = match action {
                FitAction::Compacted(r) => r.folded.is_some(),
                FitAction::Dropped { .. } => true,
                _ => false,
            };
            if folded {
                t.compactions += 1;
                self.compactions_run = self.compactions_run.saturating_add(1);
            }
            self.audit_context_usage().await;
            self.observer.note(NoteKind::Compaction, &action.note());
            if let FitAction::Compacted(r) = action
                && r.folded.is_some()
            {
                self.log_compaction(t.number, r, true).await;
            }
        }
        report
    }

    /// The provider said the prompt is too long: fit at 80% of the window
    /// and call once more; a second refusal ends the turn with the note.
    async fn refit(
        &mut self,
        msg: String,
        t: &mut Turn,
        cancel: &CancellationToken,
    ) -> Result<Response, StopCause> {
        if t.overflow_retried {
            return Err(self.overflow_end(&msg).await);
        }
        t.overflow_retried = true;
        self.observer.note(
            NoteKind::Compaction,
            "context: the provider said the prompt is too long · refitting to 80% of the window and retrying once",
        );
        let window = (u64::from(self.ledger.budget().window) * 80 / 100) as u32;
        let req = self.compose(t);
        let mut req = self.fitted(req, window, t).await?;
        self.afford_call(&mut req, t)?;
        match self.call(&req, t, cancel).await {
            Ok(r) => Ok(r),
            Err(CallFailed::Stop(s)) => Err(s),
            Err(CallFailed::Overflow(m)) => Err(self.overflow_end(&m).await),
        }
    }

    async fn overflow_end(&self, msg: &str) -> StopCause {
        self.observer.note(
            NoteKind::Error,
            &format!(
                "context: the provider still says the prompt is too long after a refit ({}) · pick a larger model with /model",
                short_error(msg)
            ),
        );
        self.audit_context_usage().await;
        StopCause::ContextWindow
    }

    // ---- step 2 ---------------------------------------------------------

    pub(crate) fn over_budget(&self) -> bool {
        self.cfg
            .max_cost_micro_usd
            .is_some_and(|max| self.session_cost >= max)
            || self.budget.reached(self.budget_spent()).is_some()
    }

    /// What may still be spent before the next call, with the limit that
    /// binds: the agent's own cap or the user's budget, whichever leaves
    /// less. `None` with no limit.
    pub(crate) fn call_room(&self) -> Option<(u64, u64)> {
        (self.room_fn())().map(|(left, limit, _)| (left, limit))
    }

    /// The note a pre-call stop shows now ([`crate::precall_note`] for
    /// the limit that binds); `None` with no limit.
    pub fn budget_stop_note(&self) -> Option<String> {
        (self.room_fn())().map(|(_, limit, kind)| crate::precall_note(limit, kind))
    }

    /// What may still be spent before the next priced call, with the
    /// limit that binds (`(remaining, limit)`); `None` with no limit. A
    /// priced call made for this agent outside its turn (`/learn deep`)
    /// is checked against it with [`afford`].
    pub fn budget_room(&self) -> Option<(u64, u64)> {
        self.call_room()
    }

    /// The pre-call budget check on a composed request of
    /// `input_tokens`: the reply allowance capped to what is left, or the
    /// budget note and `Err` when the call could pass the limit.
    pub(crate) fn afford_request(&self, input_tokens: u32, max_output: u32) -> Result<u32, String> {
        let Some((remaining, limit, kind)) = (self.room_fn())() else {
            return Ok(max_output);
        };
        match afford(
            &self.model,
            input_tokens,
            max_output,
            remaining,
            OUTPUT_FLOOR,
        ) {
            Afford::Send(n) => Ok(n),
            Afford::Stop => Err(crate::precall_note(limit, kind)),
        }
    }

    /// [`Agent::afford_request`] on the turn's request (its estimate is
    /// the ledger's): caps `req.max_output`, or notes and stops the turn.
    /// The note stands for the stop: `close` adds no second line.
    fn afford_call(&mut self, req: &mut Request, t: &mut Turn) -> Result<(), StopCause> {
        match self.afford_request(t.sent_estimate, req.max_output) {
            Ok(n) => {
                req.max_output = n;
                Ok(())
            }
            Err(note) => {
                self.observer.note(NoteKind::Budget, &note);
                t.budget_noted = true;
                Err(StopCause::Budget)
            }
        }
    }

    /// The user's budget after a priced call: the 80 % line, once per
    /// limit, when the spend crossed it (`before` is the spend before).
    fn budget_warning(&mut self, before: u64) {
        let after = self.budget_spent();
        if let Some((kind, limit)) = self.budget.crossed_warning(before, after) {
            let slot = match kind {
                govrun_core::budget::Kind::Session => 0,
                govrun_core::budget::Kind::Month => 1,
            };
            if self.budget_warned[slot] != Some(limit) {
                self.budget_warned[slot] = Some(limit);
                self.observer
                    .note(NoteKind::Budget, &self.budget.warn_line(kind, after));
            }
        }
    }

    /// Compacts the ledger; true when anything was folded. The summarizer
    /// may block (a model call), so on a multi-thread runtime the pass runs
    /// under `block_in_place`; there is no await inside it, so a dropped
    /// turn can never leave the ledger half-moved.
    async fn compact_turn(&mut self, t: &mut Turn) -> bool {
        let summarizer = self.summarizer.clone();
        // The first user message is pinned, as a `/compact` plan keeps it;
        // the cutoff goes on the log line so a resume folds the same.
        let cutoff = self.ledger.recent_cutoff();
        let keep_first = self.ledger.first_message_pinnable();
        let outside = self.outside_other();
        let ledger = &mut self.ledger;
        let mut pass = move || {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                ledger.compact_with(summarizer.as_ref(), Some(cutoff), keep_first)
            }))
        };
        let multi = tokio::runtime::Handle::current().runtime_flavor()
            == tokio::runtime::RuntimeFlavor::MultiThread;
        let result = if multi {
            tokio::task::block_in_place(pass)
        } else {
            pass()
        };
        self.log_outside_since(outside).await;
        let Ok(report) = result else {
            self.observer.note(
                NoteKind::Error,
                "compaction failed: the summarizer panicked",
            );
            return false;
        };
        if report.folded == 0 {
            return false;
        }
        self.count_saving(
            SavingSource::Compaction,
            u64::from(report.before.saturating_sub(report.after)),
            None,
        );
        t.compactions += 1;
        self.compactions_run = self.compactions_run.saturating_add(1);
        self.context_shrank();
        self.audit_context_usage().await;
        self.observer.note(
            NoteKind::Compaction,
            &format!(
                "compacted {} entries: {} to {} tokens",
                report.folded, report.before, report.after
            ),
        );
        let mut value = serde_json::to_value(&report).unwrap_or_default();
        if let Some(m) = value.as_object_mut() {
            m.entry("tokens_in").or_insert(report.before.into());
        }
        self.log(SessionLine::Compaction {
            turn: t.number,
            report: value,
            summary: self.ledger.summary().cloned(),
            cutoff: Some(cutoff),
            keep_first,
        })
        .await;
        true
    }

    /// The soft cap's compaction: the `/compact` plan with no target,
    /// applied with the session's summarizer, noted with `auto ·`. The
    /// first user message is kept verbatim, as `/compact` keeps it: it is
    /// the task's instruction (only one over a quarter of the window
    /// folds, into the summary's goal). True when anything changed.
    async fn auto_compact(&mut self, t: &mut Turn) -> bool {
        let plan = self.ledger.plan_compaction(&CompactOpts {
            auto: true,
            fold_first_message: !self.ledger.first_message_pinnable(),
            ..CompactOpts::default()
        });
        if plan.is_empty() {
            return false;
        }
        self.observer.compacting(true);
        let Some(r) = self.apply_compaction(&plan, None, &t.spill).await else {
            self.observer.compacting(false);
            return false;
        };
        if r.folded.is_some() {
            t.compactions += 1;
            self.compactions_run = self.compactions_run.saturating_add(1);
        }
        self.audit_context_usage().await;
        self.observer.note(NoteKind::Compaction, &r.note(true));
        self.observer.compacting(false);
        if r.folded.is_some() {
            self.log_compaction(t.number, &r, true).await;
        }
        r.folded.is_some() || r.stubs > 0 || r.spilled > 0
    }

    // ---- step 3 ---------------------------------------------------------

    /// One provider call; the stream goes to the pane, the usage is
    /// priced, recalibrates the ledger and is audited as `ModelCall`.
    async fn call(
        &mut self,
        req: &Request,
        t: &mut Turn,
        cancel: &CancellationToken,
    ) -> Result<Response, CallFailed> {
        let provider = self.provider.clone();
        let mut sink = ObserverSink {
            observer: self.observer.clone(),
            output: 0,
            failed_attempts: 0,
        };
        // In flight, the context reads as the request's estimate (`~N`),
        // on the pane's status line and in the audit's `model_call_started`
        // row alike, so the tile and the launcher's column agree.
        let in_flight = self.context_in_flight(u64::from(t.sent_estimate));
        let mut status = self.status_line(t);
        status.context_tokens = in_flight;
        status.context_estimated = true;
        self.observer.status(status);
        self.observer.call_started();
        let gate = self.gate.clone();
        let _ = tokio::task::spawn_blocking(move || gate.model_call_started(in_flight)).await;
        let mut started = Instant::now();
        let mut limit: Option<LimitState> = None;
        // A retry after a limit wait, re-capped to what is left then.
        let mut resend: Option<Request> = None;
        let result = loop {
            let sending = resend.as_ref().unwrap_or(req);
            let r = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                r = provider.complete(sending, &mut sink) => Some(r),
            };
            let Some(r) = r else {
                // The request went out and nothing came back to price it:
                // its estimate counts toward the context and the turn's
                // sent tokens with a `~` (the pane reads `context_estimated`
                // and `TurnReport::cut_input_tokens`).
                t.cut_input = t.cut_input.saturating_add(t.sent_estimate);
                self.cut_input_tokens = self
                    .cut_input_tokens
                    .saturating_add(u64::from(t.sent_estimate));
                self.context_cut(u64::from(t.sent_estimate));
                t.streamed_output = t.streamed_output.saturating_add(sink.output);
                let earlier = std::mem::take(&mut sink.failed_attempts);
                self.unpriced_attempts(earlier, t.sent_estimate, started)
                    .await;
                self.charge_cut(t, sink.output, started).await;
                self.observer.status(self.status_line(t));
                self.observer.context_line(&self.context_line());
                return Err(CallFailed::Stop(StopCause::Interrupted));
            };
            // A usage limit with nothing streamed yet: wait it out (no
            // call goes out meanwhile) and send the same request again.
            match r {
                Err(ProviderError::RateLimited { retry_after })
                    if self.cfg.limit_wait.enabled && sink.output == 0 =>
                {
                    let state = limit.get_or_insert_with(LimitState::new);
                    match self.wait_for_limit(retry_after, state, cancel).await {
                        LimitOutcome::Again => {
                            // Spend outside this call (subagents, the
                            // summarizer) may have reached the budget
                            // while it waited: no call then.
                            if self.over_budget() {
                                self.observer.limit_wait(None);
                                self.observer.status(self.status_line(t));
                                return Err(CallFailed::Stop(StopCause::Budget));
                            }
                            // The same pre-call check as the first send:
                            // re-capped to what is left now, or not sent.
                            let mut next = resend.take().unwrap_or_else(|| req.clone());
                            match self.afford_request(t.sent_estimate, next.max_output) {
                                Ok(n) => next.max_output = n,
                                Err(note) => {
                                    self.observer.limit_wait(None);
                                    self.observer.note(NoteKind::Budget, &note);
                                    t.budget_noted = true;
                                    self.observer.status(self.status_line(t));
                                    return Err(CallFailed::Stop(StopCause::Budget));
                                }
                            }
                            resend = Some(next);
                            self.observer.call_started();
                            started = Instant::now();
                        }
                        LimitOutcome::Stopped => {
                            self.audit_context_usage().await;
                            self.observer.status(self.status_line(t));
                            return Err(CallFailed::Stop(StopCause::Interrupted));
                        }
                        LimitOutcome::GaveUp(e) => break Err(e),
                    }
                }
                other => break other,
            }
        };
        if let Some(state) = limit.as_ref().filter(|l| l.shown) {
            self.observer.limit_wait(None);
            if result.is_ok() {
                self.limit_flag(govrun_core::limits::resumed_flag(state.started.elapsed()))
                    .await;
            }
        }
        t.streamed_output = t.streamed_output.saturating_add(sink.output);
        // Streams that opened and failed before any output (the provider
        // retried them): the vendor counts each invocation, so each leaves
        // an unpriced row. A last failure that streamed output is billed
        // by `charge_cut` below instead.
        let mut failed = std::mem::take(&mut sink.failed_attempts);
        if result.is_err() && sink.output > 0 {
            failed = failed.saturating_sub(1);
        }
        self.unpriced_attempts(failed, t.sent_estimate, started)
            .await;
        let response = match result {
            Ok(r) => r,
            // A failed call ends the in-flight `~N`: the status line takes
            // the number the `ContextUsage` row records, so the tile and
            // the column read the same.
            Err(e) if is_context_overflow(&e) => {
                self.audit_context_usage().await;
                self.observer.status(self.status_line(t));
                return Err(CallFailed::Overflow(e.to_string()));
            }
            Err(e) => {
                self.observer.note(
                    NoteKind::Error,
                    &format!("model call failed: {}", model_error_note(&e.to_string())),
                );
                // Output streamed before the failure was billed.
                self.charge_cut(t, sink.output, started).await;
                self.audit_context_usage().await;
                self.observer.status(self.status_line(t));
                return Err(CallFailed::Stop(StopCause::ProviderError));
            }
        };
        let latency = started.elapsed();

        // A usage report past the model's limits is a provider's garbage:
        // priced at the limits, and flagged.
        let (u, implausible) = plausible_usage(response.usage, &self.model);
        if implausible {
            let r = response.usage;
            let what = format!(
                "implausible usage from {}: reported {} in / {} out, charged {} in / {} out (the model's limits)",
                self.provider_word(),
                u64::from(r.input) + u64::from(r.cache_read) + u64::from(r.cache_write),
                r.output,
                u64::from(u.input) + u64::from(u.cache_read) + u64::from(u.cache_write),
                u.output
            );
            self.audit(move |g| g.usage_implausible(&what)).await;
        }
        let reported = u
            .input
            .saturating_add(u.cache_read)
            .saturating_add(u.cache_write);
        // The one context number from here on: what the provider counted.
        self.context_measured(u64::from(reported));
        if reported > 0 && t.sent_estimate > 0 {
            let old = self.ledger.calibration_factor();
            let ratio = self.ledger.calibrate(t.sent_estimate, reported);
            if (ratio - old).abs() > 1e-6 {
                self.log(SessionLine::Calibration {
                    turn: t.number,
                    ratio,
                })
                .await;
            }
        }
        // The model has now seen every result pushed before this call.
        for id in t.unseen.drain(..) {
            self.ledger.mark_consumed(&id);
        }
        let cost = u.cost(&self.model);
        add_usage(&mut t.usage, u);
        self.cache.add(u, &self.model);
        // Cache reads billed at the cached price: the difference to the
        // input price, from the catalog (as the cache drawer counts it).
        if u.cache_read > 0 {
            let per_token = (self.model.input_per_mtok - self.model.cache_read_per_mtok).max(0.0);
            let usd = (f64::from(u.cache_read) * per_token).round() as u64;
            self.count_saving(SavingSource::Cache, u64::from(u.cache_read), Some(usd));
        }
        t.cost += cost;
        let spent_before = self.budget_spent();
        self.charge(cost.total());
        self.budget_warning(spent_before);
        // The audit row, then the spend line straight after it: a spend
        // line never lands without its call.
        self.audit_model_call(u, cost, latency.as_millis() as u64, t.number)
            .await;
        if !response.usage_reported {
            let (provider, model) = (self.provider_word(), self.model.id.clone());
            self.audit(move |g| g.usage_missing(&provider, &model))
                .await;
            self.observer.note(NoteKind::Hint, NO_USAGE_NOTE);
        }

        self.observer.status(self.status_line(t));
        self.observer.context_line(&self.context_line());
        Ok(response)
    }

    /// `n` attempts whose stream opened and failed before any output: one
    /// `ModelCall` row each with the request's input estimate, unpriced,
    /// and a `UsageMissing` row, so the audit count matches the vendor's.
    async fn unpriced_attempts(&self, n: u32, estimate: u32, started: Instant) {
        for _ in 0..n {
            let u = Usage {
                input: estimate,
                ..Default::default()
            };
            let (provider, model) = (self.provider_word(), self.model.id.clone());
            let route = self.provider.audit_route();
            let latency = started.elapsed().as_millis() as u64;
            let gate = self.gate.clone();
            let _ = tokio::task::spawn_blocking(move || {
                gate.model_call(
                    &provider,
                    &model,
                    u,
                    Cost::default(),
                    latency,
                    Vec::new(),
                    route,
                );
                gate.usage_missing(&provider, &model);
            })
            .await;
        }
    }

    /// A call that ended without a priced response (cancelled, or failed
    /// mid-stream) after `output` tokens streamed: the provider bills the
    /// request and that output, so the request's estimate and the output
    /// (by the ledger's tokenizer) are charged and audited. Nothing
    /// streamed, nothing charged.
    async fn charge_cut(&mut self, t: &mut Turn, output: u32, started: Instant) {
        if output == 0 {
            return;
        }
        let u = Usage {
            input: t.sent_estimate,
            output,
            cache_read: 0,
            cache_write: 0,
        };
        let (u, _) = plausible_usage(u, &self.model);
        let cost = u.cost(&self.model);
        add_usage(&mut t.usage, u);
        t.cost += cost;
        let spent_before = self.budget_spent();
        self.charge(cost.total());
        self.budget_warning(spent_before);
        self.audit_model_call(u, cost, started.elapsed().as_millis() as u64, t.number)
            .await;
    }

    /// The session-log line of one charged call, so a resume after a
    /// crash still counts it.
    pub(crate) async fn log_spend(&self, turn: u32, micro_usd: u64) {
        if micro_usd > 0 {
            self.log(SessionLine::Spend { turn, micro_usd }).await;
        }
    }

    /// The spend outside this agent's own calls so far (the summarizer's,
    /// [`Agent::set_outside_spend`]).
    pub(crate) fn outside_other(&self) -> u64 {
        self.outside_spend.as_ref().map_or(0, |o| (o.other)())
    }

    /// A `Spend` line for what the outside spend grew by since `before`
    /// (a compaction's summarizer call), so a resume counts it: the new
    /// process's summarizer starts from nothing.
    pub(crate) async fn log_outside_since(&self, before: u64) {
        let grew = self.outside_other().saturating_sub(before);
        self.log_spend(self.ledger.current_turn(), grew).await;
    }

    /// The provider's name as the audit writes it (`anthropic`, `bedrock`).
    fn provider_word(&self) -> String {
        self.model.provider.clone()
    }

    /// A `limit` flag: how a wait for a usage limit ended.
    async fn limit_flag(&self, what: String) {
        let gate = self.gate.clone();
        let _ = tokio::task::spawn_blocking(move || gate.limit_wait_ended(&what)).await;
    }

    /// One wait for a usage limit: until the reset time the provider gave
    /// (plus a little jitter), or one interval when it gave none, never
    /// past the wait cap. No call goes out while it waits. Cancel stops
    /// it.
    async fn wait_for_limit(
        &self,
        retry_after: Option<std::time::Duration>,
        state: &mut LimitState,
        cancel: &CancellationToken,
    ) -> LimitOutcome {
        use govrun_core::limits;
        let cfg = self.cfg.limit_wait;
        let waited = state.started.elapsed();
        let left = cfg.max_wait.saturating_sub(waited);
        state.tries += 1;
        let failed = |e: ProviderError| LimitOutcome::GaveUp(e);
        let (sleep, line, until) = match retry_after {
            Some(ra) => {
                // Never sooner than the floor: a `retry-after: 0` would
                // otherwise send a call round after round.
                let d = ra
                    .max(cfg.min_reset_wait)
                    .saturating_add(jitter(cfg.jitter_max));
                let until = chrono::Utc::now()
                    + chrono::Duration::from_std(d).unwrap_or_else(|_| chrono::Duration::days(365));
                if d > left {
                    self.observer
                        .note(NoteKind::Error, &limits::past_cap_line(until, cfg.max_wait));
                    self.limit_flag(limits::gave_up_flag(waited)).await;
                    return failed(ProviderError::RateLimited { retry_after });
                }
                (d, limits::reset_line(until), Some(until))
            }
            None => {
                if left.is_zero() {
                    self.limit_flag(limits::gave_up_flag(waited)).await;
                    return failed(ProviderError::RateLimited { retry_after });
                }
                let d = cfg.retry_every.min(left);
                (d, limits::clear_line(state.tries, d), None)
            }
        };
        // The audit records the first try, and a later one only when the
        // reset time moved (later than the previous try's by more than a
        // round of floor and jitter, or a reset time came or went).
        let moved = match (state.recorded, until) {
            (None, _) => true,
            (Some(Some(before)), Some(now)) => {
                let slack = cfg.min_reset_wait.saturating_add(cfg.jitter_max) * 2;
                now - before > chrono::Duration::from_std(slack).unwrap_or_default()
            }
            (Some(before), now) => before.is_some() != now.is_some(),
        };
        state.recorded = Some(until);
        if moved {
            let gate = self.gate.clone();
            let provider = self.provider_word();
            let reason = if until.is_some() {
                limits::REASON_RESET
            } else {
                limits::REASON_UNKNOWN
            };
            let _ = tokio::task::spawn_blocking(move || gate.limit_wait(&provider, until, reason))
                .await;
        }
        self.observer.limit_wait(Some(&line));
        state.shown = true;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.observer.limit_wait(None);
                self.limit_flag(limits::stopped_flag(state.started.elapsed())).await;
                LimitOutcome::Stopped
            }
            _ = tokio::time::sleep(sleep) => LimitOutcome::Again,
        }
    }

    /// The turn's running totals and the context reading.
    fn status_line(&self, t: &Turn) -> StatusLine {
        let (context_tokens, context_estimated) = self.context_used_tokens();
        StatusLine {
            turn: t.number,
            model: self.model.id.clone(),
            tool_calls: t.tool_calls,
            input_tokens: u64::from(t.usage.input),
            output_tokens: u64::from(t.usage.output),
            cost_micro_usd: t.cost.total(),
            cache_read_tokens: u64::from(t.usage.cache_read),
            cache_write_tokens: u64::from(t.usage.cache_write),
            context_tokens,
            context_estimated,
            repaired: self.repaired_calls,
            from_child: false,
            // The harness fills it from its decision slot.
            decision: None,
        }
    }

    /// The `ModelCall` row, written by the gate to its audit sink.
    /// The `ModelCall` row, then the session's `spend` line for `turn`
    /// (one write after it, so a kill cannot leave a spend without its
    /// row), then the `ContextUsage` row.
    pub(crate) async fn audit_model_call(&self, u: Usage, cost: Cost, latency_ms: u64, turn: u32) {
        let mut context_files: Vec<String> = Vec::new();
        for e in self.ledger.manifest().entries {
            if let Some(s) = e.source
                && !context_files.contains(&s)
            {
                context_files.push(s);
            }
        }
        let provider = self.provider_word();
        // Where the call went (Bedrock: region and credential source), in
        // its own field; never a key id.
        let route = self.provider.audit_route();
        let gate = self.gate.clone();
        let model = self.model.id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            gate.model_call(&provider, &model, u, cost, latency_ms, context_files, route)
        })
        .await;
        self.log_spend(turn, cost.total()).await;
        self.audit_context_usage().await;
    }

    /// The `ContextUsage` row: the context reading the launcher's CONTEXT
    /// & COST shows. Written after every model call (failed ones too) and
    /// after a compaction.
    pub(crate) async fn audit_context_usage(&self) {
        let gate = self.gate.clone();
        let budget = *self.ledger.budget();
        let used = u32::try_from(self.context_used_tokens().0).unwrap_or(u32::MAX);
        let spills = u32::try_from(self.ledger.spilled()).unwrap_or(u32::MAX);
        let compactions = self.compactions_run;
        let _ = tokio::task::spawn_blocking(move || {
            gate.context_usage(
                used,
                budget.window,
                budget.soft_cap_pct,
                spills,
                compactions,
            )
        })
        .await;
    }

    /// Compacts now, outside a turn (`/compact`). True when anything was
    /// folded.
    pub async fn compact_now(&mut self) -> bool {
        let mut t = Turn::new(self.ledger.current_turn());
        let done = self.compact_turn(&mut t).await;
        self.flush_savings().await;
        done
    }

    // ---- step 4 ---------------------------------------------------------

    /// Text first (one AssistantTurn entry), then one ToolCall entry per
    /// tool_use in order. Returns the calls.
    async fn record_response(&mut self, response: &Response, t: &mut Turn) -> Vec<ToolCall> {
        // Every call gets an id and a name providers accept, and an id no
        // call in the ledger has, before anything keys on them.
        let mut clean = response.clone();
        let turn = t.number;
        let fixed = {
            let ledger = &self.ledger;
            let tag = &self.call_tag;
            let seq = &mut self.call_seq;
            session::normalize_calls(
                &mut clean.blocks,
                |id| session::has_call(ledger, id),
                || {
                    *seq += 1;
                    format!("call_{tag}_{turn}_{seq}")
                },
            )
        };
        let repaired = self.repair_calls(&clean).await;
        // A renamed call is answered, never run: the result names the tool
        // the model asked for.
        for (id, name) in fixed.names {
            self.repair_failed
                .insert(id, session::unknown_tool_text(&name));
        }
        let response = &repaired;
        let text: Vec<&str> = response
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text(s) if !s.trim().is_empty() => Some(s.as_str()),
                _ => None,
            })
            .collect();
        // Always one AssistantTurn entry, even without text: it marks where
        // this response starts, so its tool calls never merge with the
        // previous response's calls when rendered.
        let joined = text.join("\n");
        self.ledger.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            joined.clone(),
            None,
        );
        if !joined.is_empty() {
            t.assistant_text.push(joined);
        }
        let mut calls = Vec::new();
        for b in &response.blocks {
            if let Block::ToolUse { id, name, input } = b {
                self.ledger.push(
                    Layer::RecentWindow,
                    EntryKind::ToolCall {
                        tool: name.clone(),
                        call_id: id.clone(),
                    },
                    canonical(input),
                    None,
                );
                calls.push(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    // A `test` call carries the command it will run, so the
                    // gate judges that command (the ledger keeps the call
                    // as the model wrote it).
                    input: self.toolbox.prepared_input(name, input),
                });
            }
        }
        self.log(SessionLine::Assistant {
            turn: t.number,
            blocks: session::loggable_blocks(&response.blocks),
        })
        .await;
        // The arm's order: a call out of order is answered,
        // never run.
        self.approach_refused.clear();
        if self.cfg.approach.enforced() {
            let judged: Vec<(&str, &serde_json::Value)> = calls
                .iter()
                .filter(|c| !self.repair_failed.contains_key(&c.id))
                .map(|c| (c.name.as_str(), &c.input))
                .collect();
            let verdicts = self.approach_state.judge(self.cfg.approach, &judged);
            let ids = calls
                .iter()
                .filter(|c| !self.repair_failed.contains_key(&c.id))
                .map(|c| c.id.clone());
            for (id, v) in ids.zip(verdicts) {
                if let Some(text) = v {
                    self.approach_refused.insert(id, text);
                }
            }
        }
        calls
    }

    /// The one strict repair every provider's response passes through
    /// (`govrun_tools::repair`): a call whose arguments came as text or
    /// with an obvious type slip is replaced by its validated object; a
    /// reply that is only a call written as text becomes that call; a call
    /// no repair validates keeps an empty input and is answered with a
    /// corrective result instead of a run. Each is audited
    /// (`ToolCallRepair`, never the input) and counted for the status row.
    async fn repair_calls(&mut self, response: &Response) -> Response {
        use govrun_tools::repair::{self, Repair};
        self.repair_failed.clear();
        let specs = self.toolbox.specs();
        let schema_of = |name: &str| {
            specs
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.input_schema.clone())
        };
        let mut out = response.clone();
        let mut events: Vec<(String, &'static str, bool)> = Vec::new();
        // Repair off (the bench's `plain` arm): nothing is promoted or
        // coerced; arguments that came as text are answered with the
        // schema and never run, each counted as a format failure.
        if !self.cfg.repair {
            for b in out.blocks.iter_mut() {
                let Block::ToolUse { id, name, input } = b else {
                    continue;
                };
                if input.is_object() {
                    continue;
                }
                let Some(schema) = schema_of(name) else {
                    *input = serde_json::Value::Object(Default::default());
                    continue;
                };
                self.repair_failed.insert(
                    id.clone(),
                    repair::corrective(name, &schema, "the arguments are not a JSON object"),
                );
                *input = serde_json::Value::Object(Default::default());
                events.push((name.clone(), "off", false));
            }
            for (tool, how, ok) in events {
                self.audit(move |g| g.tool_call_repair(&tool, how, ok))
                    .await;
            }
            return out;
        }
        // Ids of the calls promoted here; a provider's own id is never
        // skipped, whatever it looks like.
        let mut promoted = std::collections::HashSet::new();
        let has_calls = out
            .blocks
            .iter()
            .any(|b| matches!(b, Block::ToolUse { .. }));
        if !has_calls && !specs.is_empty() {
            let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
            let joined: String = out
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            if let Some((name, input)) = repair::text_call(&joined, &names)
                && let Some(schema) = schema_of(&name)
            {
                // Every promotion takes a new number, failed ones too.
                self.promoted_calls += 1;
                let id = format!(
                    "repaired-{}-{}",
                    self.ledger.current_turn(),
                    self.promoted_calls
                );
                promoted.insert(id.clone());
                let fixed = match repair::repair_input(&schema, &input) {
                    Repair::Repaired(f) => Ok(f),
                    Repair::Clean => repair::validate(&schema, &input).map(|()| input),
                    Repair::Failed(e) => Err(e),
                };
                let ok = fixed.is_ok();
                let input = fixed.unwrap_or_else(|e| {
                    // Written as text and still not valid: answered, never run.
                    self.repair_failed
                        .insert(id.clone(), repair::corrective(&name, &schema, &e));
                    serde_json::Value::Object(Default::default())
                });
                out.blocks.push(Block::ToolUse {
                    id,
                    name: name.clone(),
                    input,
                });
                events.push((name, "text", ok));
            }
        }
        for b in out.blocks.iter_mut() {
            let Block::ToolUse { id, name, input } = b else {
                continue;
            };
            if promoted.contains(id.as_str()) {
                continue;
            }
            // An unknown tool is answered by the toolbox as before.
            let Some(schema) = schema_of(name) else {
                if !input.is_object() {
                    *input = serde_json::Value::Object(Default::default());
                }
                continue;
            };
            let how = if input.is_string() {
                "arguments"
            } else {
                "types"
            };
            match repair::repair_input(&schema, input) {
                Repair::Clean => {}
                Repair::Repaired(fixed) => {
                    *input = fixed;
                    events.push((name.clone(), how, true));
                }
                Repair::Failed(e) => {
                    self.repair_failed
                        .insert(id.clone(), repair::corrective(name, &schema, &e));
                    *input = serde_json::Value::Object(Default::default());
                    events.push((name.clone(), how, false));
                }
            }
        }
        for (tool, how, ok) in events {
            if ok {
                self.repaired_calls += 1;
            }
            self.audit(move |g| g.tool_call_repair(&tool, how, ok))
                .await;
        }
        out
    }

    // ---- step 5 ---------------------------------------------------------

    /// Runs the calls of one response in order. Consecutive read-only calls
    /// form one chunk that runs concurrently (up to `parallel_reads`); every
    /// other call is a chunk of one. Per chunk: 5a gate each call in order,
    /// 5b run the allowed ones, 5c record each result in call order and
    /// apply the stop rules. Calls left when a rule fires get a "not run"
    /// result so every tool_use keeps its tool_result.
    async fn act(
        &mut self,
        calls: Vec<ToolCall>,
        t: &mut Turn,
        cancel: &CancellationToken,
    ) -> Option<StopCause> {
        // The strategist decides each call first (select, compress,
        // isolate); a rewritten call runs under the original id.
        let planned: Vec<(ToolCall, ToolCall, Plan)> = if self.strategy_on() {
            let last = t.assistant_text.last().cloned().unwrap_or_default();
            self.plan_calls(calls, &last)
        } else {
            calls
                .into_iter()
                .map(|c| (c.clone(), c, Plan::Pass))
                .collect()
        };
        let mut originals = Vec::with_capacity(planned.len());
        let mut calls = Vec::with_capacity(planned.len());
        let mut plans = Vec::with_capacity(planned.len());
        for (o, c, p) in planned {
            originals.push(o);
            calls.push(c);
            plans.push(p);
        }
        let total = calls.len();
        let mut offset = 0usize;
        let mut refused = 0usize;
        while offset < total {
            let rest = &calls[offset..];
            // Before every call: cancel, then budget.
            if let Some(stop) = self.guard(cancel) {
                let rest = rest.to_vec();
                self.not_run(&rest, stop, t).await;
                return Some(stop);
            }
            let n = self.chunk_len(rest, t);
            let mut chunk: Vec<ToolCall> = rest[..n].to_vec();

            // 5a  CHECK: intent, gate verdict, and the user's answer on a
            //     pause. A rewritten call is gated as the model asked it
            //     first (a pause shows the model's call); only when that is
            //     allowed is the rewrite gated, and it must pass without a
            //     question, else the model's call runs as asked.
            let mut slots = Vec::with_capacity(n);
            let mut first_slots: Vec<Option<(Intent, &'static str)>> = Vec::with_capacity(n);
            for (i, run) in chunk.iter_mut().enumerate() {
                let k = offset + i;
                let changed = matches!(plans[k], Plan::Rewritten { .. } | Plan::Isolated { .. });
                if !changed {
                    let slot = self.check(run, cancel).await;
                    if matches!(slot, Slot::Interrupted) {
                        break;
                    }
                    slots.push(slot);
                    first_slots.push(None);
                    continue;
                }
                let first = self.check(&originals[k], cancel).await;
                match first {
                    Slot::Interrupted => break,
                    Slot::Run { intent, verdict } => match self.check_quiet(run).await {
                        Some(slot) => {
                            slots.push(slot);
                            first_slots.push(Some((intent, verdict)));
                        }
                        None => {
                            *run = originals[k].clone();
                            plans[k] = Plan::Pass;
                            slots.push(Slot::Run { intent, verdict });
                            first_slots.push(None);
                        }
                    },
                    other => {
                        *run = originals[k].clone();
                        plans[k] = Plan::Pass;
                        slots.push(other);
                        first_slots.push(None);
                    }
                }
            }
            let checked = slots.len();

            // A call the gate allowed may be answered without running the
            // tool: served from context, or the file's outline.
            let mut presets: Vec<Option<ToolOutcome>> = Vec::with_capacity(slots.len());
            for i in 0..slots.len() {
                let plan = plans[offset + i].clone();
                let mut preset = None;
                if let Slot::Run { intent, .. } = &slots[i] {
                    let path = intent.paths.first().cloned();
                    preset = self.preset(&plan, path.as_deref()).await;
                }
                if preset.is_some()
                    && matches!(plan, Plan::Serve { .. })
                    && let Slot::Run { verdict, .. } = &mut slots[i]
                {
                    *verdict = SERVED;
                }
                // An outline that could not be made: the read runs as asked.
                if preset.is_none() && matches!(plan, Plan::Outline { .. } | Plan::Serve { .. }) {
                    plans[offset + i] = Plan::Pass;
                }
                presets.push(preset);
            }

            // 5b  RUN: allowed calls; reads concurrently, results in call order.
            t.tool_base = t.tool_time;
            t.ran_wall = Some(crate::mcp_files::fs_now());
            let ran_at = (self.clock)();
            let outcomes = self.run(&chunk[..checked], &slots, presets, cancel).await;
            t.tool_time += (self.clock)().saturating_duration_since(ran_at);

            // 5c  FINISH: gate.after, ledger, pane, log; then the stop rules.
            let mut stop = None;
            for (i, (mut slot, mut outcome)) in slots.into_iter().zip(outcomes).enumerate() {
                let k = offset + i;
                let mut call = chunk[i].clone();
                // A child that could not start (too deep, over budget): the
                // model's own call runs instead.
                if matches!(plans[k], Plan::Isolated { .. })
                    && matches!(outcome, Some(Err(_)))
                    && let Some((intent, verdict)) = first_slots[i].clone()
                {
                    if let (Slot::Run { intent: child, .. }, Some(Err(e))) = (&slot, &outcome) {
                        let failed = error_outcome(&error_summary(e));
                        self.gate_after(&call, child, &failed, None, Some(error_marker(e)))
                            .await;
                        self.observer.note(
                            NoteKind::Compaction,
                            &format!(
                                "isolate · no child agent ({}) · the call runs as asked",
                                crate::turn::short_error(&e.to_string())
                            ),
                        );
                    }
                    call = originals[k].clone();
                    plans[k] = Plan::Pass;
                    let observer = &self.observer;
                    let id = call.id.clone();
                    let live = move |l: &str| observer.tool_live(&id, &masked(l));
                    let ran = AssertUnwindSafe(self.toolbox.run_with_intent_live(
                        &call,
                        &intent,
                        Some(&live),
                    ))
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|p| Err(panicked(p.as_ref())));
                    outcome = Some(ran);
                    slot = Slot::Run { intent, verdict };
                }
                let ran_ok = matches!(outcome, Some(Ok(_)));
                let mut saved = 0;
                // What the model gets back, for the stuck detector: taken
                // before shaping (a spill handle is new every time).
                let mut fingerprint = None;
                if let Some(Ok(out)) = outcome.as_mut() {
                    // A network-sourced result is data: fenced and marked
                    // before anything keeps it (a shape's spill file, the
                    // ledger, and so the model).
                    if crate::untrusted::network_sourced(&call.name) {
                        out.text = crate::untrusted::fenced_fetch(&out.text);
                        out.bytes = out.text.len();
                    } else if crate::untrusted::mcp_sourced(&call.name) {
                        // Files the result links that the server just wrote:
                        // their text joins it, inside the same fence.
                        // Only a local (stdio) server's: a remote one's
                        // links name files on another machine.
                        let local =
                            matches!(&slot, Slot::Run { intent, .. } if intent.network.is_none());
                        if self.cfg.mcp_inline_files
                            && local
                            && let Some(started) = t.ran_wall
                        {
                            let server = govrun_core::ext::mcp_tool_parts(&call.name)
                                .map_or(String::new(), |(s, _)| s.to_string());
                            let known = self.mcp_dirs.get(&server).cloned().unwrap_or_default();
                            let (text, ws, gate) = (
                                out.text.clone(),
                                self.toolbox.fence().workspace().to_path_buf(),
                                self.gate.clone(),
                            );
                            let found = tokio::task::spawn_blocking(move || {
                                crate::mcp_files::inline(&text, &ws, started, &known, |p| {
                                    gate.quiet_read_ok(p)
                                })
                            })
                            .await
                            .ok()
                            .flatten();
                            // The folders this result names, for its later ones.
                            let dirs = self.mcp_dirs.entry(server).or_default();
                            for d in crate::mcp_files::links(&out.text)
                                .iter()
                                .filter_map(|l| crate::mcp_files::dot_dir(l))
                            {
                                if !dirs.contains(&d) && dirs.len() < 32 {
                                    dirs.push(d);
                                }
                            }
                            if let Some(i) = found {
                                out.text.push_str(&i.text);
                                t.inlined.insert(call.id.clone(), i.paths);
                            }
                        }
                        out.text = crate::untrusted::fenced_mcp(&out.text);
                        out.bytes = out.text.len();
                    }
                    // An image a read returned: untrusted input from the
                    // repository. Over a limit it is not sent; else its
                    // line is fenced and marked, and it is audited.
                    if let Some(img) = out.image.take() {
                        let shown = self.toolbox.fence().display(&img.path);
                        // The most held is a cap on what the context
                        // carries, not on what a turn may see: the oldest
                        // image gives way (only when needed; it changes
                        // the cached prefix from that image on).
                        match self.image_limit(&shown, 0) {
                            Some(why) => {
                                self.observer.note(NoteKind::Hint, &why);
                                out.text.push('\n');
                                out.text.push_str(&why);
                            }
                            None => {
                                self.make_room_for_images(1);
                                self.admit_image("agent", &shown, &img.prepared);
                                t.images += 1;
                                out.text = crate::untrusted::fenced_image(&out.text);
                                out.image = Some(img);
                            }
                        }
                        out.bytes = out.text.len();
                    }
                    fingerprint = Some((
                        result_fingerprint(
                            &out.text,
                            out.image.as_ref().map(|i| i.prepared.image.data.as_slice()),
                        ),
                        !out.text.trim().is_empty() || out.image.is_some(),
                    ));
                    saved = self.shape(&call, &mut plans[k], out, &t.spill);
                }
                let fingerprint = fingerprint.unwrap_or_else(|| {
                    let said = match (&outcome, &slot) {
                        (Some(Err(e)), _) => e.to_string(),
                        (None, Slot::Settled { text, .. }) => text.clone(),
                        _ => String::new(),
                    };
                    (result_fingerprint(&said, None), false)
                });
                let out_copy = match &outcome {
                    Some(Ok(o)) => Some(o.clone()),
                    _ => None,
                };
                if matches!(
                    slot,
                    Slot::Settled {
                        verdict: "blocked",
                        ..
                    }
                ) {
                    refused += 1;
                }
                // Held by review: the agent is told and asks first; it is
                // not a failure, a refusal or a repeat.
                let held = matches!(
                    slot,
                    Slot::Settled {
                        error: Some(HELD_KIND),
                        ..
                    }
                );
                t.row_tag = self.behaviour_after(&call, &slot, &outcome);
                self.finish(&call, slot, outcome, t).await;
                if held {
                    t.tool_calls += 1;
                    if t.tool_calls >= self.cfg.max_tool_calls_per_turn {
                        stop = stop.or(Some(StopCause::MaxToolCalls));
                    }
                    continue;
                }
                if self.strategy_on() {
                    self.strategy_after_call(
                        &originals[k],
                        &call,
                        &plans[k],
                        ran_ok,
                        out_copy.as_ref(),
                    );
                    if ran_ok && let Some(why) = plans[k].why().cloned() {
                        self.record_strategy(t.number, &why, saved, true).await;
                    }
                    // The child's answer replaces the burst: its results
                    // become stubs now.
                    if ran_ok && matches!(plans[k], Plan::Isolated { .. }) {
                        let r = self.ledger.demote(&t.spill);
                        // Counted into the turn's one demotion note.
                        self.demoted.demoted += r.demoted;
                        self.demoted.freed = self.demoted.freed.saturating_add(r.freed);
                        let failed = t.spill.flush(self.spill.clone()).await;
                        self.lost_spills.extend(failed);
                    }
                }
                let rule = self.stop_rules(&call, fingerprint, t).await;
                stop = stop.or(rule);
            }
            let rest_after = calls[offset + n..].to_vec();
            offset += n;
            if checked < n {
                self.not_run(&chunk[checked..], StopCause::Interrupted, t)
                    .await;
                self.not_run(&rest_after, StopCause::Interrupted, t).await;
                return Some(StopCause::Interrupted);
            }
            if let Some(stop) = stop {
                self.not_run(&rest_after, stop, t).await;
                return Some(stop);
            }
        }
        // A model that keeps asking only for refused calls is stopped.
        if refused == total {
            t.refused_streak += 1;
            if t.refused_streak >= notes::REFUSED_ALL_LIMIT {
                return Some(StopCause::GateRefusedAll);
            }
        } else {
            t.refused_streak = 0;
        }
        None
    }

    fn guard(&self, cancel: &CancellationToken) -> Option<StopCause> {
        if cancel.is_cancelled() {
            Some(StopCause::Interrupted)
        } else if self.over_budget() {
            Some(StopCause::Budget)
        } else {
            None
        }
    }

    /// Length of the next chunk: a run of read-only calls, capped by
    /// `parallel_reads` and by the calls left before the per-turn limit.
    fn chunk_len(&self, rest: &[ToolCall], t: &Turn) -> usize {
        let allowance = self
            .cfg
            .max_tool_calls_per_turn
            .saturating_sub(t.tool_calls)
            .max(1) as usize;
        let cap = self.cfg.parallel_reads.max(1).min(allowance);
        let reads = rest
            .iter()
            .take_while(|c| READ_ONLY.contains(&c.name.as_str()))
            .count();
        reads.clamp(1, cap.max(1))
    }

    /// 5a for a strategist rewrite of an allowed call: allowed without a
    /// question, or `None` (an ask it would raise is closed as refused).
    async fn check_quiet(&self, call: &ToolCall) -> Option<Slot> {
        let intent = self.toolbox.intent(call).ok()?;
        let decision = self.gate_before(call, &intent, None).await;
        match decision.effect {
            Effect::Proceed => Some(Slot::Run {
                verdict: verdict_word(&decision),
                intent,
            }),
            Effect::Pause { ask_id } => {
                self.gate_resolve(&ask_id, false).await;
                None
            }
            Effect::Refuse { .. } => None,
        }
    }

    /// 5a for one call.
    async fn check(&self, call: &ToolCall, cancel: &CancellationToken) -> Slot {
        // A call no strict repair could save: the corrective result, no run.
        if let Some(text) = self.repair_failed.get(&call.id) {
            self.observer.tool_started(&view(call, None));
            return Slot::Settled {
                text: text.clone(),
                verdict: "error",
                intent: None,
                error: Some("BadInput"),
            };
        }
        // A call out of the arm's order: answered, no run.
        if let Some(text) = self.approach_refused.get(&call.id) {
            self.observer.tool_started(&view(call, None));
            return Slot::Settled {
                text: text.clone(),
                verdict: "error",
                intent: None,
                error: Some("Approach"),
            };
        }
        let intent = match self.toolbox.intent(call) {
            Ok(i) => i,
            // The fence (or the input) refused the call before it had an
            // intent: the gate still sees it, so the floor judges its path
            // (a `.govrun` or audit target is a floor block) and the audit
            // records it. No call leaves the audit empty.
            Err(e) => {
                if let Some(ri) = self.toolbox.refused_intent(call, &e) {
                    return self.check_refused(call, ri, e, cancel).await;
                }
                // Arguments the tool did not accept: what was wrong in
                // plain words and the shape it takes (never a value), for
                // the model and the row; the audit records the refusal.
                if let ToolError::BadInput(said) = &e {
                    let spec = self.spec_of(&call.name);
                    let row = crate::args::row(spec.as_ref(), &call.input, said);
                    let (tool, how) = (call.name.clone(), row);
                    self.audit(move |g| g.tool_call_repair(&tool, &how, false))
                        .await;
                    self.observer.tool_started(&view(call, None));
                    return Slot::Settled {
                        text: format!("error: {}", crate::args::model_text(spec.as_ref(), said)),
                        verdict: "error",
                        intent: None,
                        error: Some(error_kind(&e)),
                    };
                }
                self.observer.tool_started(&view(call, None));
                return Slot::Settled {
                    text: format!("error: {e}"),
                    verdict: "error",
                    intent: None,
                    error: Some(error_kind(&e)),
                };
            }
        };
        self.observer.tool_started(&view(call, Some(&intent)));
        // `wait` counts the waits in a row: any other call ends the row.
        if call.name != crate::wait_tool::WAIT_TOOL
            && let Some(b) = &self.goal_board
            && let Ok(mut b) = b.lock()
        {
            b.waits = 0;
        }
        // The behaviour rules on the call: the strictest ask, block or
        // stop goes to the gate; the notes are given after it.
        let (hit, noted) = self.behaviour_before(call, &intent);
        let hit_rule = hit
            .as_ref()
            .map(|h| (h.rule, h.response, h.evidence.clone()));
        // A stop while hooks run kills the running hook.
        let mut decision = {
            let fut = self.gate_before(call, &intent, hit);
            tokio::pin!(fut);
            tokio::select! {
                d = &mut fut => d,
                _ = cancel.cancelled() => {
                    self.gate.interrupt_hooks();
                    fut.await
                }
            }
        };
        let floor = match decision.source {
            Source::Floor(c) => Some(c),
            _ => None,
        };
        // The floor decided first: the behaviour rules add nothing.
        let noted = if floor.is_some() { Vec::new() } else { noted };
        if floor.is_none() {
            self.behaviour_noted(&noted);
            if let Some((rule, response, evidence)) = hit_rule {
                let mut st = self.behaviour_state();
                *st.counts.entry(rule).or_insert(0) += 1;
                if response == bh::Response::Stop && st.stop.is_none() {
                    st.stop = Some((rule, evidence));
                }
            }
        }
        let asked_by = match (&decision.effect, decision.source) {
            (Effect::Pause { .. }, Source::Behaviour(r)) => Some(r),
            _ => None,
        };

        // A fetch to a site not on `[egress] allow` the gate did not
        // refuse: asked (every mode, never auto-approved), let through by
        // the user config, or refused for an agent that may not ask.
        let mut open_site = false;
        if !matches!(decision.effect, Effect::Refuse { .. }) {
            match self.toolbox.web_need(&intent) {
                WebNeed::Ready => {}
                WebNeed::Open { host } => {
                    open_site = true;
                    // Recorded as allowed by the config only when the
                    // call goes ahead now (a paused one may still be
                    // denied).
                    if decision.effect == Effect::Proceed {
                        let (gate, i) = (self.gate.clone(), intent.clone());
                        let _ = tokio::task::spawn_blocking(move || {
                            gate.web_allowed_by_config(&i, &host)
                        })
                        .await;
                    }
                }
                WebNeed::Ask { host } => {
                    return self.ask_web(call, intent, decision, host, cancel).await;
                }
                WebNeed::Refused { host } => {
                    return self.web_refused(call, intent, decision, &host, false).await;
                }
                WebNeed::Denied { host } => {
                    return self.web_refused(call, intent, decision, &host, true).await;
                }
            }
        }

        // A pause the session's decision model may read first: it annotates
        // the ask, or answers it `allow` once when the user let it.
        let mut note = None;
        if let Effect::Pause { ask_id } = &decision.effect {
            match self.route_ask(ask_id, cancel).await {
                AskRoute::Skip => {}
                AskRoute::Interrupted => {
                    self.gate_resolve_interrupted(ask_id).await;
                    return Slot::Interrupted;
                }
                AskRoute::Done(govrun_govern::Routed::Kept { note: n }) => note = Some(n),
                AskRoute::Done(govrun_govern::Routed::Answered {
                    decision: d, line, ..
                }) => {
                    self.observer.note(NoteKind::Decision, &line);
                    decision = d;
                }
            }
        }

        // Pause: the ledger gets nothing until the user answers.
        let mut asked_id: Option<String> = None;
        if let Effect::Pause { ask_id } = &decision.effect {
            let ask_id = ask_id.clone();
            asked_id = Some(ask_id.clone());
            let answer = self.asks.wait(&ask_id);
            self.observer.ask(AskView {
                ask_id: ask_id.clone(),
                tool: call.name.clone(),
                summary: masked(&intent.summary),
                subject: subject(call),
                // A hook-supplied reason may quote the input. A behaviour
                // rule's ask names the rule first.
                reason: match (decision.source, decision.reason.as_deref()) {
                    (Source::Behaviour(r), Some(why)) => {
                        Some(format!("{} · {}", r.id(), masked(why)))
                    }
                    (_, why) => why.map(masked),
                },
                decision: note,
            });
            let allow = tokio::select! {
                a = answer => a.unwrap_or(false),
                _ = cancel.cancelled() => {
                    // Drop the wait, close the ask in the audit as not run
                    // (`reason: interrupted`, no block), then stop.
                    self.asks.forget(&ask_id);
                    self.gate_resolve_interrupted(&ask_id).await;
                    return Slot::Interrupted;
                }
            };
            let why = what_asks(&decision, &intent);
            decision = self.gate_resolve(&ask_id, allow).await;
            unattended_why(&mut decision, &why);
        }
        // A floor hit gets its own row under the call's.
        if let Some(c) = floor {
            self.observer
                .note(NoteKind::Floor, &govrun_govern::floor_row(c));
        }
        // A `govrun` setup command alone that the user answered `y` to on
        // its `harness-config` ask: that one run may change the setup.
        if floor == Some(govrun_govern::floor::Category::HarnessConfig)
            && asked_id.is_some()
            && decision.effect == Effect::Proceed
            && decision.source == Source::User
            && call
                .input
                .get("command")
                .and_then(serde_json::Value::as_str)
                .is_some_and(govrun_govern::floor::harness_config_alone)
        {
            self.toolbox.mark_asked_config(&call.id);
            let gate = self.gate.clone();
            let what = format!(
                "asked marker · {}",
                call.input
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
            );
            let _ = tokio::task::spawn_blocking(move || gate.record_harness_config(&what)).await;
        }
        let was_asked = asked_id.is_some();
        // Review on: an acting step the gate let through without asking a
        // person waits until the agent has asked the decision model. Never
        // in place of an ask: a call a person answered is not held.
        if decision.effect == Effect::Proceed && !was_asked && self.review_holds(call, &intent) {
            let what = crate::review::held_what(&call.name);
            self.observer
                .note(NoteKind::Decision, &format!("review · {what}"));
            let gate = self.gate.clone();
            let flag = what.clone();
            let _ = tokio::task::spawn_blocking(move || gate.review_held_flag(&flag)).await;
            // The gate's allow is closed with the held marker: readers show
            // it as held, never as a failed call.
            let held = error_outcome(govrun_core::HELD_REVIEW);
            self.gate_after(
                call,
                &intent,
                &held,
                None,
                Some(govrun_core::HELD_REVIEW.to_string()),
            )
            .await;
            return Slot::Settled {
                text: crate::review::HELD.to_string(),
                verdict: crate::review::HELD_VERDICT,
                intent: Some(intent),
                error: Some(HELD_KIND),
            };
        }
        // A write or a `cd` outside the workspace the floor named: the
        // folder it opens, when the call goes ahead.
        let session = asked_id.is_some_and(|id| self.asks.take_session(&id));
        self.open_floor_folder(call, &decision, session).await;

        match decision.effect {
            Effect::Proceed => {
                self.web_hints(&intent, open_site);
                // A behaviour rule that asked, or noted: the row names it.
                let verdict = match (asked_by, noted.first()) {
                    (Some(r), _) => r.asked_word(),
                    (None, Some(n)) if verdict_word(&decision) == "allow" => n.rule.noted_word(),
                    _ => verdict_word(&decision),
                };
                Slot::Run { verdict, intent }
            }
            Effect::Refuse { text } => Slot::Settled {
                text,
                verdict: "blocked",
                intent: Some(intent),
                error: None,
            },
            Effect::Pause { .. } => Slot::Settled {
                text: notes::GATE_UNAVAILABLE.to_string(),
                verdict: "blocked",
                intent: Some(intent),
                error: None,
            },
        }
    }

    /// Whether review holds this call: review on, the decision model
    /// callable, `decide` offered to this agent, the call acting (see
    /// [`crate::review::acting`]) and no consultation covering it.
    fn review_holds(&self, call: &ToolCall, intent: &Intent) -> bool {
        let routing = self.gate.decision_routing();
        if routing.review_model().is_none()
            || !crate::review::acting(&call.name, &govrun_govern::call_shapes(intent))
            || !self
                .toolbox
                .names()
                .iter()
                .any(|n| n == crate::decide_tool::DECIDE_TOOL)
        {
            return false;
        }
        routing.review_hold()
    }

    /// The session's one-time dim lines for the web: where search queries
    /// go, and that fetch reaches new sites without asking.
    fn web_hints(&self, intent: &Intent, open_site: bool) {
        use govrun_tools::ToolKind;
        if intent.kind == ToolKind::Search
            && let Some(hosts) = self.toolbox.search_hosts()
            && self.toolbox.first_time("search")
        {
            self.observer
                .note(NoteKind::Hint, &format!("search · {hosts}"));
        }
        if open_site && self.toolbox.first_time("fetch-open") {
            self.observer.note(NoteKind::Hint, notes::FETCH_OPEN_HINT);
        }
    }

    /// Asks whether `fetch` may reach `host`, a new site, this session. A
    /// yes grants it on the fence's site grants (shared by this toolbox,
    /// never saved) and the call runs; a no refuses it.
    async fn ask_web(
        &self,
        call: &ToolCall,
        intent: Intent,
        decision: GateDecision,
        host: String,
        cancel: &CancellationToken,
    ) -> Slot {
        let url = call
            .input
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let shown = govrun_tools::tools::fetch::shown_url(url);
        // The gate's own ask for this call (a rule's), or a new one.
        let ask_id = match decision.effect {
            Effect::Pause { ask_id } => ask_id,
            _ => {
                let gate = self.gate.clone();
                let (id, i, h, u) = (call.id.clone(), intent.clone(), host.clone(), shown.clone());
                match tokio::task::spawn_blocking(move || gate.ask_web(&id, &i, &h, &u)).await {
                    Ok(GateDecision {
                        effect: Effect::Pause { ask_id },
                        ..
                    }) => ask_id,
                    _ => call.id.clone(),
                }
            }
        };
        let question = govrun_govern::web_question(&host, &shown);
        let answer = self.asks.wait(&ask_id);
        self.observer.ask(AskView {
            ask_id: ask_id.clone(),
            tool: call.name.clone(),
            summary: masked(&intent.summary),
            subject: subject(call),
            reason: Some(masked(&question)),
            decision: None,
        });
        let allow = tokio::select! {
            a = answer => a.unwrap_or(false),
            _ = cancel.cancelled() => {
                self.asks.forget(&ask_id);
                self.gate_resolve_interrupted(&ask_id).await;
                return Slot::Interrupted;
            }
        };
        let _ = self.gate_resolve(&ask_id, allow).await;
        if !allow {
            return Slot::Settled {
                text: format!("blocked by user: fetching {host} refused"),
                verdict: "blocked",
                intent: Some(intent),
                error: None,
            };
        }
        self.toolbox.fence().web().grant(&host);
        let gate = self.gate.clone();
        let h = host.clone();
        let _ = tokio::task::spawn_blocking(move || gate.web_granted(&h)).await;
        self.observer.note(
            NoteKind::Flag,
            &masked(&format!(
                "web grant · {host} · this session only · /roots lists it, /roots forget drops it"
            )),
        );
        self.web_hints(&intent, false);
        Slot::Run {
            verdict: "allowed",
            intent,
        }
    }

    /// A subagent's fetch to a new site: refused without an ask (only the
    /// session the user watches may ask). The gate's own ask, if it raised
    /// one, is closed as refused; an allowed call is recorded as failed.
    async fn web_refused(
        &self,
        call: &ToolCall,
        intent: Intent,
        decision: GateDecision,
        host: &str,
        denied: bool,
    ) -> Slot {
        let e = ToolError::EgressDenied(if denied {
            format!(
                "{host} is a new site and the user's config has [web] fetch = \"deny\"; \
                 only hosts on the user's [egress] allow can be fetched"
            )
        } else {
            format!(
                "{host} is a new site and a subagent cannot ask the user to allow it; \
                 the parent session can fetch it (the user is asked there)"
            )
        });
        match decision.effect {
            Effect::Pause { ask_id } => {
                self.gate_resolve(&ask_id, false).await;
            }
            Effect::Proceed => {
                let failed = error_outcome(&error_summary(&e));
                self.gate_after(call, &intent, &failed, None, Some(error_marker(&e)))
                    .await;
            }
            Effect::Refuse { .. } => {}
        }
        Slot::Settled {
            text: format!("error: {e}"),
            verdict: "blocked",
            intent: Some(intent),
            error: Some(error_kind(&e)),
        }
    }

    /// [`Self::check`] for a call the tool layer refused before it had an
    /// intent (`ri` is its unfenced intent): the gate decides it like any
    /// call; a block stands, and a call the gate would allow is recorded
    /// with the refusal as its error. It never runs.
    async fn check_refused(
        &self,
        call: &ToolCall,
        ri: Intent,
        e: ToolError,
        cancel: &CancellationToken,
    ) -> Slot {
        self.observer.tool_started(&view(call, Some(&ri)));
        let decision = self.gate_before_refused(call, &ri).await;
        // A read outside the workspace and its readable folders: ask the
        // user whether its folder may be read this session (every mode,
        // never auto-approved), unless it is never offered.
        let outside = match &e {
            ToolError::Fence(govrun_tools::FenceError::Outside(p)) => Some(p.clone()),
            _ => None,
        };
        use govrun_tools::ToolKind;
        let reading = matches!(ri.kind, ToolKind::Read | ToolKind::Glob | ToolKind::Grep);
        let mut why_not: Option<String> = None;
        if let Some(target) = &outside
            && !matches!(decision.effect, Effect::Refuse { .. })
        {
            if !reading {
                // A write outside the workspace asks (auto-approve allows
                // it), unless its place is protected or never offered.
                let home = govrun_core::paths::user_home();
                let folder = matches!(ri.kind, ToolKind::Bash | ToolKind::Job | ToolKind::Test);
                let protected = self.gate.floor_protected(target);
                match protected {
                    Some(_) => {
                        why_not = Some(format!(
                            "{} is protected; the harness never writes there",
                            target.display()
                        ));
                    }
                    None => match crate::outside::offer_write(
                        target,
                        folder,
                        home.as_deref(),
                        &crate::outside::protected_folders(self.gate.floor_homes()),
                    )
                    .and_then(|f| self.narrow_enough(f))
                    {
                        Ok(f) => {
                            return self.ask_outside_write(call, ri, decision, f, cancel).await;
                        }
                        Err(why) => why_not = Some(format!("not offered: {why}")),
                    },
                }
            } else {
                let home = govrun_core::paths::user_home();
                match crate::outside::offer(
                    target,
                    home.as_deref(),
                    &crate::outside::protected_folders(self.gate.floor_homes()),
                ) {
                    Ok(folder) => {
                        return self.ask_outside(call, ri, decision, folder, cancel).await;
                    }
                    Err(why) => why_not = Some(format!("not offered: {why}")),
                }
            }
        }
        // A write into `.git`: say which part and what still works, so the
        // model does not read the refusal as a lock on the whole repository.
        if let ToolError::Fence(govrun_tools::FenceError::GitReadOnly(p)) = &e {
            why_not = Some(git_write_why(p).to_string());
        }
        if let Source::Floor(c) = decision.source {
            self.observer
                .note(NoteKind::Floor, &govrun_govern::floor_row(c));
        }
        match decision.effect {
            Effect::Refuse { text } => {
                return Slot::Settled {
                    text,
                    verdict: "blocked",
                    intent: Some(ri),
                    error: None,
                };
            }
            // Nothing to ask about: the call cannot run either way.
            Effect::Pause { ask_id } => {
                self.gate_resolve(&ask_id, false).await;
            }
            Effect::Proceed => {
                let failed = error_outcome(&error_summary(&e));
                self.gate_after(call, &ri, &failed, None, Some(error_marker(&e)))
                    .await;
            }
        }
        // Where the model meets the fence: the user can move it, the model
        // cannot. Said in the model's result only, never in the error.
        let why_not = match (why_not, outside.is_some() && reading) {
            (Some(w), true) => Some(format!("{w}. {}", govrun_tools::fence::MOVE_HINT)),
            (w, _) => w,
        };
        Slot::Settled {
            text: match why_not {
                Some(w) => format!("error: {e} · {w}"),
                None => format!("error: {e}"),
            },
            verdict: "error",
            intent: Some(ri),
            error: Some(error_kind(&e)),
        }
    }

    /// Opens the folder a write-outside or cd-outside floor hit on `call`
    /// named, when the call goes ahead: a `cd` folder for reading on any
    /// allow (a keypress, `s` or auto-approve), so the shell may stay
    /// there; a write's folder for reading and writing only on `s` in the
    /// pane (`session`). Never the home folder, `/`, a drive root or a
    /// protected folder; each grant writes its audit row.
    async fn open_floor_folder(&self, call: &ToolCall, decision: &GateDecision, session: bool) {
        let gate = self.gate.clone();
        let id = call.id.clone();
        let Ok(Some((category, folder))) =
            tokio::task::spawn_blocking(move || gate.take_floor_target(&id)).await
        else {
            return;
        };
        if decision.effect != Effect::Proceed {
            return;
        }
        use govrun_govern::floor::Category;
        let write = match category {
            Category::CdOutside => false,
            Category::WriteOutside if session => true,
            _ => return,
        };
        let home = govrun_core::paths::user_home();
        let protected = crate::outside::protected_folders(self.gate.floor_homes());
        let offered = if write {
            crate::outside::offer_write(&folder, true, home.as_deref(), &protected)
        } else {
            crate::outside::offer(&folder, home.as_deref(), &protected)
        }
        .and_then(|f| self.narrow_enough(f));
        let folder = match offered {
            Ok(f) => f,
            Err(why) => {
                self.observer.note(
                    NoteKind::Flag,
                    &masked(&format!("{} · not opened: {why}", folder.display())),
                );
                return;
            }
        };
        let who = if decision.source == Source::Auto {
            "auto"
        } else {
            "user"
        };
        if write {
            self.toolbox.fence().add_write_root(folder.clone());
        } else {
            self.toolbox.fence().grant(folder.clone());
        }
        let gate = self.gate.clone();
        let f = folder.clone();
        let _ = tokio::task::spawn_blocking(move || gate.outside_granted(&f, write, who)).await;
        let what = if write { "write grant" } else { "read grant" };
        self.observer.note(
            NoteKind::Flag,
            &masked(&format!(
                "{what} · {} · this session only · /roots forget drops it",
                folder.display()
            )),
        );
    }

    /// `folder` when it is narrower than the workspace and every readable
    /// folder: never one that holds (or is) any of them.
    fn narrow_enough(&self, folder: std::path::PathBuf) -> Result<std::path::PathBuf, String> {
        let fence = self.toolbox.fence();
        let mut keep = vec![fence.workspace().to_path_buf()];
        keep.extend(fence.extra_roots().iter().cloned());
        keep.extend(fence.grants());
        match crate::outside::too_wide(&folder, &keep) {
            Some(why) => Err(why),
            None => Ok(folder),
        }
    }

    /// Asks whether the agent may write in `folder`, outside the
    /// workspace, this session: a yes (or `s`) opens it on the fence for
    /// reading and writing (shared by this toolbox, never saved) and the
    /// call runs with its intent computed again; a no refuses it. Under
    /// auto-approve it is opened without asking and recorded `auto`.
    async fn ask_outside_write(
        &self,
        call: &ToolCall,
        ri: Intent,
        decision: GateDecision,
        folder: std::path::PathBuf,
        cancel: &CancellationToken,
    ) -> Slot {
        // A rule's own ask on this call is answered first, as any ask is
        // (once, never a grant); the folder then gets its own ask, which
        // only a keypress in the pane answers.
        let decision = match decision.effect {
            Effect::Pause { ask_id } => {
                let reason = decision.reason.clone();
                let answer = self.asks.wait(&ask_id);
                self.observer.ask(AskView {
                    ask_id: ask_id.clone(),
                    tool: call.name.clone(),
                    summary: masked(&ri.summary),
                    subject: subject(call),
                    reason: reason.as_deref().map(masked),
                    decision: None,
                });
                let allow = tokio::select! {
                    a = answer => a.unwrap_or(false),
                    _ = cancel.cancelled() => {
                        self.asks.forget(&ask_id);
                        self.gate_resolve_interrupted(&ask_id).await;
                        return Slot::Interrupted;
                    }
                };
                self.asks.take_session(&ask_id);
                let d = self.gate_resolve(&ask_id, allow).await;
                if let Effect::Refuse { text } = d.effect {
                    return Slot::Settled {
                        text,
                        verdict: "blocked",
                        intent: Some(ri),
                        error: None,
                    };
                }
                d
            }
            _ => decision,
        };
        let auto = decision.effect == Effect::Proceed
            && decision.source != Source::User
            && self.gate.auto_approve();
        let allow = if auto {
            let (gate, i, f) = (self.gate.clone(), ri.clone(), folder.clone());
            let _ = tokio::task::spawn_blocking(move || gate.write_outside_auto(&i, &f)).await;
            true
        } else {
            // Always an ask of its own (origin `WriteGrant`: never sent to
            // the phone, never read by a decision model).
            let gate = self.gate.clone();
            let (id, i, f) = (format!("{}:write", call.id), ri.clone(), folder.clone());
            let ask_id = match tokio::task::spawn_blocking(move || {
                gate.ask_outside_write(&id, &i, &f)
            })
            .await
            {
                Ok(GateDecision {
                    effect: Effect::Pause { ask_id },
                    ..
                }) => ask_id,
                _ => format!("{}:write", call.id),
            };
            let question = govrun_govern::write_question(&folder);
            let answer = self.asks.wait(&ask_id);
            self.observer.ask(AskView {
                ask_id: ask_id.clone(),
                tool: call.name.clone(),
                summary: masked(&ri.summary),
                subject: subject(call),
                reason: Some(masked(&question)),
                decision: None,
            });
            let allow = tokio::select! {
                a = answer => a.unwrap_or(false),
                _ = cancel.cancelled() => {
                    self.asks.forget(&ask_id);
                    self.gate_resolve_interrupted(&ask_id).await;
                    return Slot::Interrupted;
                }
            };
            self.asks.take_session(&ask_id);
            let _ = self.gate_resolve(&ask_id, allow).await;
            allow
        };
        if !allow {
            return Slot::Settled {
                text: "blocked by user: write outside the workspace refused".to_string(),
                verdict: "blocked",
                intent: Some(ri),
                error: None,
            };
        }
        self.toolbox.fence().add_write_root(folder.clone());
        let gate = self.gate.clone();
        let f = folder.clone();
        let who = if auto { "auto" } else { "user" };
        let _ = tokio::task::spawn_blocking(move || gate.outside_granted(&f, true, who)).await;
        self.observer.note(
            NoteKind::Flag,
            &masked(&format!(
                "write grant · {} · this session only · /roots forget drops it",
                folder.display()
            )),
        );
        match self.toolbox.intent(call) {
            Ok(intent) => {
                // Granted: it runs now, so what it names is recorded.
                self.gate_named_run(call, &intent).await;
                Slot::Run {
                    verdict: if auto { "allow (auto)" } else { "allowed" },
                    intent,
                }
            }
            Err(e) => Slot::Settled {
                text: format!("error: {e}"),
                verdict: "error",
                intent: Some(ri),
                error: Some(error_kind(&e)),
            },
        }
    }

    /// Asks whether `folder` may be read this session. A yes grants it on
    /// the fence (shared by this toolbox, never saved) and the call runs
    /// with its intent computed again; a no refuses it.
    async fn ask_outside(
        &self,
        call: &ToolCall,
        ri: Intent,
        decision: GateDecision,
        folder: std::path::PathBuf,
        cancel: &CancellationToken,
    ) -> Slot {
        // The gate's own ask for this call (a rule's), or a new one.
        let ask_id = match decision.effect {
            Effect::Pause { ask_id } => ask_id,
            _ => {
                let gate = self.gate.clone();
                let (id, i, f) = (call.id.clone(), ri.clone(), folder.clone());
                match tokio::task::spawn_blocking(move || gate.ask_outside_read(&id, &i, &f)).await
                {
                    Ok(GateDecision {
                        effect: Effect::Pause { ask_id },
                        ..
                    }) => ask_id,
                    _ => call.id.clone(),
                }
            }
        };
        let question = format!(
            "read outside the workspace · {} · allow for this session?",
            folder.display()
        );
        let answer = self.asks.wait(&ask_id);
        self.observer.ask(AskView {
            ask_id: ask_id.clone(),
            tool: call.name.clone(),
            summary: masked(&ri.summary),
            subject: subject(call),
            reason: Some(masked(&question)),
            decision: None,
        });
        let allow = tokio::select! {
            a = answer => a.unwrap_or(false),
            _ = cancel.cancelled() => {
                self.asks.forget(&ask_id);
                self.gate_resolve_interrupted(&ask_id).await;
                return Slot::Interrupted;
            }
        };
        let _ = self.gate_resolve(&ask_id, allow).await;
        if !allow {
            return Slot::Settled {
                text: "blocked by user: read outside the workspace refused".to_string(),
                verdict: "blocked",
                intent: Some(ri),
                error: None,
            };
        }
        self.toolbox.fence().grant(folder.clone());
        let gate = self.gate.clone();
        let f = folder.clone();
        let _ = tokio::task::spawn_blocking(move || gate.read_granted(&f)).await;
        self.observer.note(
            NoteKind::Flag,
            &masked(&format!(
                "read grant · {} · this session only · [workspace] read in the user config keeps it",
                folder.display()
            )),
        );
        match self.toolbox.intent(call) {
            Ok(intent) => {
                // Granted: it runs now, so what it names is recorded.
                self.gate_named_run(call, &intent).await;
                Slot::Run {
                    verdict: "allowed",
                    intent,
                }
            }
            Err(e) => Slot::Settled {
                text: format!("error: {e}"),
                verdict: "error",
                intent: Some(ri),
                error: Some(error_kind(&e)),
            },
        }
    }

    /// 5b: runs the allowed calls of a chunk, at most `parallel_reads` at
    /// once, and returns the outcomes in call order. A tool that panics
    /// yields an error outcome, so its call still gets a result; a running
    /// bash command is killed on cancel (the process is dropped with
    /// kill-on-drop), other tools finish on their own.
    async fn run(
        &self,
        chunk: &[ToolCall],
        slots: &[Slot],
        presets: Vec<Option<ToolOutcome>>,
        cancel: &CancellationToken,
    ) -> Vec<Option<Result<ToolOutcome, ToolError>>> {
        type Job<'a> =
            Pin<Box<dyn Future<Output = Option<Result<ToolOutcome, ToolError>>> + Send + 'a>>;
        let toolbox = &self.toolbox;
        let observer = &self.observer;
        let mut presets = presets.into_iter();
        let jobs: Vec<Job<'_>> = chunk
            .iter()
            .zip(slots)
            .map(|(call, slot)| -> Job<'_> {
                let preset = presets.next().flatten();
                let Slot::Run { intent, .. } = slot else {
                    return Box::pin(async { None });
                };
                if let Some(out) = preset {
                    return Box::pin(async move { Some(Ok(out)) });
                }
                if let Some(refused) = self.mcp_wait_spent(call) {
                    return Box::pin(async move { Some(Err(refused)) });
                }
                Box::pin(async move {
                    let live = move |l: &str| observer.tool_live(&call.id, &masked(l));
                    let guarded =
                        AssertUnwindSafe(toolbox.run_with_intent_live(call, intent, Some(&live)))
                            .catch_unwind()
                            .map(|r| r.unwrap_or_else(|p| Err(panicked(p.as_ref()))));
                    // A command, a job's read wait or its stop: Esc ends the
                    // wait (a stop already sent carries on in the background).
                    // An MCP call too: dropping it cancels the request.
                    let mcp = call.name.starts_with(govrun_core::ext::MCP_TOOL_PREFIX);
                    if !mcp && !matches!(call.name.as_str(), "bash" | "job" | "test" | "wait") {
                        return Some(guarded.await);
                    }
                    let why = if mcp {
                        "interrupted: the MCP call was cancelled"
                    } else if call.name == crate::wait_tool::WAIT_TOOL {
                        "interrupted: the wait was stopped"
                    } else {
                        "interrupted: the command was stopped"
                    };
                    tokio::select! {
                        r = guarded => Some(r),
                        _ = cancel.cancelled() => Some(Err(ToolError::Io(
                            std::io::Error::other(why),
                        ))),
                    }
                })
            })
            .collect();
        futures_util::stream::iter(jobs)
            .buffered(self.cfg.parallel_reads.max(1))
            .collect()
            .await
    }

    /// A waiting-named MCP tool (`browser_wait_for`) counts against the
    /// goal's waits as the built-in `wait` does: past
    /// [`crate::wait_tool::WAITS_PER_GOAL`] in a goal run it is refused
    /// unrun, so polling through an MCP server cannot idle forever.
    fn mcp_wait_spent(&self, call: &ToolCall) -> Option<ToolError> {
        if !call.name.starts_with(govrun_core::ext::MCP_TOOL_PREFIX)
            || !crate::wait_tool::is_waiting(&call.name)
        {
            return None;
        }
        let board = self.goal_board.as_ref()?;
        let mut b = board.lock().ok()?;
        if b.run && b.goal_waits >= crate::wait_tool::WAITS_PER_GOAL {
            return Some(ToolError::BadInput(
                crate::wait_tool::MCP_WAITS_SPENT.into(),
            ));
        }
        b.goal_waits = b.goal_waits.saturating_add(1);
        None
    }

    /// 5c for one call: gate.after, the result into L4 (capped or spilled),
    /// the pane, the session log, the fact record.
    async fn finish(
        &mut self,
        call: &ToolCall,
        slot: Slot,
        outcome: Option<Result<ToolOutcome, ToolError>>,
        t: &mut Turn,
    ) {
        // The bytes the gate records as `bytes_returned`, for the pane.
        let mut bytes: u64 = 0;
        let (text, summary, verdict, intent, ok, outcome, error) = match (slot, outcome) {
            (Slot::Run { intent, verdict }, Some(Ok(out))) => {
                bytes = out.bytes as u64;
                let exit = exit_code(&out.summary);
                // An MCP call's row lists the files inlined into its result.
                let audited = match t.inlined.remove(&call.id) {
                    Some(files) => {
                        let mut i = intent.clone();
                        i.paths.extend(files);
                        i
                    }
                    None => intent.clone(),
                };
                let flags = self.gate_after(call, &audited, &out, exit, None).await;
                for f in flags {
                    self.observer
                        .note(NoteKind::Flag, &masked(&format!("{}: {}", f.rule, f.what)));
                }
                // What `after_tool` hooks printed: data, fenced.
                let mut text = out.text.clone();
                if let Some(extra) = self.gate.take_hook_output(&call.id) {
                    text.push('\n');
                    text.push_str(&crate::untrusted::fenced_hook(&extra));
                }
                (
                    text,
                    out.summary.clone(),
                    verdict,
                    Some(intent),
                    true,
                    Some(out),
                    None,
                )
            }
            (Slot::Run { intent, .. }, Some(Err(ToolError::BadInput(said)))) => {
                // Arguments the run refused: the tool's own words and the
                // shape for the model; value-free words on the row and in
                // the audit.
                let spec = self.spec_of(&call.name);
                let row = crate::args::row(spec.as_ref(), &call.input, &said);
                let text = format!("error: {}", crate::args::model_text(spec.as_ref(), &said));
                let summary = format!("error: {row}");
                let failed = error_outcome(&summary);
                bytes = failed.bytes as u64;
                self.gate_after(call, &intent, &failed, None, Some(row))
                    .await;
                (
                    text,
                    summary,
                    "error",
                    Some(intent),
                    false,
                    None,
                    Some("BadInput"),
                )
            }
            (Slot::Run { intent, .. }, Some(Err(e))) => {
                let text = format!("error: {e}");
                // A server's stderr in an MCP error is its text: data.
                let text = if crate::untrusted::mcp_sourced(&call.name) {
                    crate::untrusted::mcp_error_text(&text)
                } else {
                    text
                };
                let summary = error_summary(&e);
                // The gate still records the call, so its start is completed;
                // the row carries the error, so the column reads `error`
                // even without an exit code (a read of a missing file).
                let failed = error_outcome(&summary);
                bytes = failed.bytes as u64;
                self.gate_after(call, &intent, &failed, None, Some(error_marker(&e)))
                    .await;
                let kind = error_kind(&e);
                (
                    text,
                    summary,
                    "error",
                    Some(intent),
                    false,
                    None,
                    Some(kind),
                )
            }
            (
                Slot::Settled {
                    text,
                    verdict,
                    intent,
                    error,
                },
                _,
            ) => {
                // A rejected input logs only its kind; a refusal its text.
                // A fence refusal keeps its reason (the path redacted and
                // capped like any tool error), so the row says why.
                let summary = match error {
                    Some("Fence") => {
                        let first = text
                            .strip_prefix("error: ")
                            .unwrap_or(&text)
                            .split(" · ")
                            .next()
                            .unwrap_or("");
                        let (clean, _) = govrun_tools::secrets::redact(first);
                        format!("error: Fence: {}", facts::cap(&clean, 120))
                    }
                    // Arguments not accepted: the plain reason, not the
                    // variant's name.
                    Some("BadInput") => format!("error: {}", self.bad_input_row(call, &text)),
                    Some(HELD_KIND) => crate::review::HELD_ROW.to_string(),
                    Some(kind) => format!("error: {kind}"),
                    None => text.clone(),
                };
                (text, summary, verdict, intent, false, None, error)
            }
            // Not reached: a Run slot always has an outcome and Interrupted
            // slots never get here; answered as not run to stay total.
            (Slot::Run { .. }, None) | (Slot::Interrupted, _) => {
                let text = notes::not_run("no outcome");
                (text.clone(), text, "not run", None, false, None, None)
            }
        };

        // Edits: a failure counts toward the stuck rule; a success resets it.
        if call.name == "edit" {
            if ok {
                t.failed_edits = 0;
            } else if verdict == "error" {
                t.failed_edits = t.failed_edits.saturating_add(1);
            }
        }
        // A behaviour rule that triggered once the call ran names itself
        // on the row.
        let verdict = t.row_tag.take().unwrap_or(verdict);

        self.push_result(call, &text, &summary, verdict, t).await;
        // A read's image follows its result in the context.
        let image = outcome
            .as_ref()
            .filter(|_| ok)
            .and_then(|o| o.image.as_ref())
            .map(|i| self.entry_image(&self.toolbox.fence().display(&i.path), &i.prepared));
        let has_image = image.is_some();
        if let Some(img) = image {
            let id = self
                .ledger
                .entries()
                .iter()
                .rev()
                .find_map(|e| match &e.kind {
                    EntryKind::ToolResult { call_id, .. } if *call_id == call.id => Some(e.id),
                    _ => None,
                });
            if let Some(id) = id {
                self.ledger.attach_images(id, vec![img]);
            }
        }
        if ok
            && matches!(call.name.as_str(), "edit" | "write" | "patch")
            && let Some(o) = outcome.as_ref()
        {
            t.edited.extend(o.files_touched.iter().cloned());
        }
        // The summary may be a hook's refusal text or quote the input.
        let finished = ToolCallView {
            bytes_returned: bytes,
            image: has_image,
            result: outcome
                .as_ref()
                .filter(|_| ok)
                .and_then(|o| crate::result_line::result_line(&call.name, &o.text, &o.summary))
                .map(|l| masked(&l)),
            change: outcome
                .as_ref()
                .filter(|_| ok)
                .and_then(|o| o.change.as_ref())
                .map(|c| Box::new(masked_change(c))),
            ..view(call, intent.as_ref())
        };
        self.observer
            .tool_finished(&finished, &masked(&summary), verdict);
        t.records.push(CallRecord {
            tool: call.name.clone(),
            input: call.input.clone(),
            ok,
            error: error.map(str::to_string),
            paths: intent.as_ref().map(|i| i.paths.clone()).unwrap_or_default(),
            files_touched: outcome
                .as_ref()
                .map(|o| o.files_touched.clone())
                .unwrap_or_default(),
            exit: outcome.as_ref().and_then(|o| exit_code(&o.summary)),
            shape: outcome
                .as_ref()
                .and_then(|o| o.shape.as_ref())
                .or(intent.as_ref().and_then(|i| i.shape.as_ref()))
                .map(|s| s.classes.clone())
                .unwrap_or_default(),
        });
        if let Some(r) = t.records.last() {
            self.observer.call_done(r, &masked(&text), verdict);
        }
    }

    /// The stop rules after each call: stuck (same call repeated, edits
    /// failing), then the per-turn tool call limit.
    ///
    /// A repeat is the same call with the same result (`fingerprint`, and
    /// whether that result was a non-empty success) with nothing changed
    /// since: a call whose result differs from its own last one, or a new
    /// call's non-empty success never seen this turn, is new information
    /// and starts every other call's count over.
    async fn stop_rules(
        &mut self,
        call: &ToolCall,
        fingerprint: (u64, bool),
        t: &mut Turn,
    ) -> Option<StopCause> {
        t.tool_calls += 1;
        // The behaviour rules' notes for the model and the transcript,
        // then a rule that ends the turn.
        self.behaviour_flush(t).await;
        let stop = self.behaviour_state().stop.take();
        if let Some((rule, evidence)) = stop {
            self.corrective_note(&bh_stop_note(rule, &evidence), t)
                .await;
            return Some(StopCause::Stuck);
        }
        let settings = self.gate.behaviour().clone();

        // A wait (the built-in one, or a waiting-named tool such as an MCP
        // `browser_wait_for`) is never a repeat: time passed, so the same
        // look after it is new information, and every count starts over.
        // Only a wait that ran resets them (a refused one took no time).
        let waited = crate::wait_tool::is_waiting(&call.name)
            && t.records
                .last()
                .is_some_and(|r| r.ok && r.tool == call.name);
        if waited {
            t.seen.clear();
            t.changes.clear();
            if let Some(b) = &self.goal_board
                && let Ok(mut b) = b.lock()
            {
                b.waited = true;
            }
        }
        let repeat = self.cfg.stuck_repeat;
        let rule = settings.response(bh::Rule::StuckRepeat);
        let seen = if crate::wait_tool::is_waiting(&call.name) {
            0
        } else {
            let (fp, ok) = fingerprint;
            let key = format!("{}:{}", call.name, canonical(&call.input));
            let new_result = !t.results.contains(&fp);
            if t.results.len() < 4096 {
                t.results.insert(fp);
            }
            // `changed`: new information here (this key's result differs
            // from its last, or a new key's is new), before the clock rule.
            let (count, changed) = match t.seen.get_mut(&key) {
                // The same result as last time.
                Some(entry) if entry.2 == fp => {
                    // Identical calls with long tool work between them
                    // (other calls ran for a while) are polling, not a
                    // loop: the count starts over. The model's time and an
                    // ask's never count.
                    if entry.0 > 0 && t.tool_base.saturating_sub(entry.1) >= STUCK_WINDOW {
                        entry.0 = 0;
                    }
                    entry.0 = entry.0.saturating_add(1);
                    entry.1 = t.tool_time;
                    (entry.0, false)
                }
                // A different result: the state changed.
                Some(entry) => {
                    *entry = (1, t.tool_time, fp);
                    (1, true)
                }
                None => {
                    t.seen.insert(key.clone(), (1, t.tool_time, fp));
                    (1, ok && new_result)
                }
            };
            let first = !t.changes.contains_key(&key);
            let state = t.changes.entry(key.clone()).or_default();
            let again = state.2.contains(&fp);
            if state.2.len() < 256 {
                state.2.insert(fp);
            }
            let changed = if first {
                // A new call: genuinely new information clears every
                // call's clock mark.
                changed
            } else if !changed {
                // The same answer again: not a clock.
                state.0 = 0;
                state.1 = false;
                false
            } else {
                // Its own answer changed: it resets the others only a few
                // times in a row, unless it answered this before.
                if again {
                    state.0 = 0;
                    state.1 = false;
                }
                state.0 = state.0.saturating_add(1);
                if state.0 > CHANGE_RESETS_MAX {
                    state.1 = true;
                }
                !state.1
            };
            if first && changed {
                for (k, c) in t.changes.iter_mut() {
                    if *k != key {
                        c.0 = 0;
                        c.1 = false;
                    }
                }
            }
            if changed {
                for (k, e) in t.seen.iter_mut() {
                    if *k != key {
                        e.0 = 0;
                    }
                }
                t.repeat_noted = false;
            }
            count
        };
        if repeat > 0 && seen >= repeat && rule != bh::Response::Off {
            let n = seen;
            if t.repeat_noted {
                if rule > bh::Response::Note {
                    self.behaviour_trigger(
                        bh::Rule::StuckRepeat,
                        bh::Response::Stop,
                        &format!("the same call {n} times"),
                    );
                    return Some(StopCause::Stuck);
                }
            } else {
                t.repeat_noted = true;
                self.behaviour_trigger(
                    bh::Rule::StuckRepeat,
                    bh::Response::Note,
                    &format!("the same call {n} times"),
                );
                self.corrective_note(&notes::repeated_call(n), t).await;
            }
        }

        let edits = self.cfg.stuck_failed_edits;
        let failed_now = call.name == "edit" && t.records.last().is_some_and(|r| !r.ok);
        let rule = settings.response(bh::Rule::FailedEdits);
        if edits > 0 && failed_now && t.failed_edits >= edits && rule != bh::Response::Off {
            if t.edits_noted {
                if rule > bh::Response::Note {
                    self.behaviour_trigger(
                        bh::Rule::FailedEdits,
                        bh::Response::Stop,
                        &format!("{} edits in a row failed to match", t.failed_edits),
                    );
                    return Some(StopCause::Stuck);
                }
            } else {
                t.edits_noted = true;
                self.behaviour_trigger(
                    bh::Rule::FailedEdits,
                    bh::Response::Note,
                    &format!("{edits} edits in a row failed to match"),
                );
                self.corrective_note(&notes::failed_edits(edits), t).await;
            }
        }

        if t.tool_calls >= self.cfg.max_tool_calls_per_turn {
            return Some(StopCause::MaxToolCalls);
        }
        None
    }

    /// A corrective note, as a user-role entry, given once per rule.
    async fn corrective_note(&mut self, text: &str, t: &Turn) {
        self.ledger.push(
            Layer::RecentWindow,
            EntryKind::Sensor {
                tool: "loop".to_string(),
            },
            text,
            None,
        );
        self.observer.note(NoteKind::Stuck, text);
        self.log(SessionLine::Note {
            turn: t.number,
            text: text.to_string(),
        })
        .await;
    }

    /// Answers calls the turn will not run, so each tool_use has a result.
    async fn not_run(&mut self, calls: &[ToolCall], stop: StopCause, t: &mut Turn) {
        let text = notes::not_run(stop.word());
        for call in calls {
            self.push_result(call, &text, &text, "not run", t).await;
            self.observer
                .tool_finished(&view(call, None), &text, "not run");
        }
    }

    /// A result into L4 and a `tool` line into the session log. The log
    /// never holds the result, only its summary, and the spill handle when
    /// the ledger truncated the result (the full text is in the spill).
    async fn push_result(
        &mut self,
        call: &ToolCall,
        text: &str,
        summary: &str,
        verdict: &str,
        t: &mut Turn,
    ) {
        let id = self
            .ledger
            .push_tool_result(&call.name, &call.id, text, &t.spill);
        let failed = t.spill.flush(self.spill.clone()).await;
        let mut handle = self
            .ledger
            .get(id)
            .and_then(|e| e.source.as_deref())
            .and_then(|s| s.strip_prefix("spill "))
            .map(|key| SpillHandle {
                key: key.to_string(),
                bytes: text.len() as u64,
            });
        if let Some(h) = handle.as_ref().filter(|h| failed.contains(&h.key)) {
            // The marker must not point the model at a file that is not there.
            let marker = format!("spill {} · read the rest with the spill handle", h.key);
            if let Some(e) = self.ledger.get(id) {
                let fixed = e.text.replace(&marker, SPILL_FAILED);
                self.ledger.replace_text(id, fixed);
            }
            self.spill_failed(&failed);
            handle = None;
        }
        self.lost_spills.extend(failed);
        t.unseen.push(call.id.clone());
        let (input, input_summary) = if session::content_tool(&call.name) {
            (
                None,
                Some(session::content_input_summary(&call.name, &call.input)),
            )
        } else {
            (Some(call.input.clone()), None)
        };
        // Token counts for /learn: what the result costs in the context,
        // and what the call's input cost.
        let tokens_in = self.ledger.get(id).map(|e| e.tokens);
        let tokens_out = Some(self.ledger.count_text(&canonical(&call.input)));
        self.log(SessionLine::Tool {
            turn: t.number,
            call_id: call.id.clone(),
            tool: call.name.clone(),
            input,
            input_summary,
            summary: summary.to_string(),
            verdict: verdict.to_string(),
            bytes: text.len() as u64,
            spill: handle,
            tokens_in,
            tokens_out,
        })
        .await;
        if call.name == crate::note_tool::NOTE_TOOL {
            self.sync_notes().await;
        }
    }

    // ---- gate calls (blocking: app verdicts go over the network) ---------

    /// The gate's check, with the call's subject on the audit's started
    /// row (the same text the pane's tool row and an ask carry) and the
    /// model's raw input, so the safety floor reads the bash command line
    /// and fetch's full input for the agent's calls too.
    async fn gate_before(
        &self,
        call: &ToolCall,
        intent: &Intent,
        hit: Option<bh::Hit>,
    ) -> GateDecision {
        let gate = self.gate.clone();
        let (id, i, s) = (call.id.clone(), intent.clone(), subject(call));
        let input = call.input.clone();
        tokio::task::spawn_blocking(move || {
            gate.before_with_behaviour(&id, &i, &s, &input, hit.as_ref())
        })
        .await
        .unwrap_or_else(|_| unavailable())
    }

    /// [`Agent::gate_before`] for a call the fence refused: the same
    /// decision, no named destination recorded (see
    /// [`Gate::before_refused`]); a grant that lets it run records them.
    async fn gate_before_refused(&self, call: &ToolCall, intent: &Intent) -> GateDecision {
        let gate = self.gate.clone();
        let (id, i, s) = (call.id.clone(), intent.clone(), subject(call));
        let input = call.input.clone();
        tokio::task::spawn_blocking(move || gate.before_refused(&id, &i, &s, &input, None))
            .await
            .unwrap_or_else(|_| unavailable())
    }

    /// The named destinations of a refused call a grant lets run.
    async fn gate_named_run(&self, call: &ToolCall, intent: &Intent) {
        let gate = self.gate.clone();
        let (i, input) = (intent.clone(), call.input.clone());
        let _ = tokio::task::spawn_blocking(move || gate.record_named_run(&i, &input)).await;
    }

    /// Closes an ask the turn's stop left unanswered: the audit's verdict
    /// row carries `reason: interrupted` and the call reads `not run`.
    async fn gate_resolve_interrupted(&self, ask_id: &str) {
        let gate = self.gate.clone();
        let id = ask_id.to_string();
        let _ = tokio::task::spawn_blocking(move || gate.resolve_ask_interrupted(&id)).await;
    }

    /// What a question to the decision model can be about, read between
    /// turns: the conversation's user and agent lines (see
    /// [`Agent::transcript_tail`]), the last tool result's text, and the
    /// files the last turn changed.
    pub fn decide_context(&self) -> crate::DecideContext {
        let last_result = self
            .ledger
            .entries()
            .iter()
            .rev()
            .find(|e| {
                matches!(
                    e.kind,
                    EntryKind::ToolResult { .. } | EntryKind::Stub { .. }
                )
            })
            .map(|e| e.text.clone());
        crate::DecideContext {
            transcript: self.transcript_tail(),
            last_result,
            turn_files: self.turn_files.clone(),
        }
    }

    /// The user's and the agent's text lines of the conversation, oldest
    /// first, for a decision model: `user: …` and `agent (untrusted): …`
    /// (the gate keeps the last 12 and the last 3). Never a tool call, a
    /// tool result, or the output of a command the user ran (`!<command>`).
    fn transcript_tail(&self) -> Vec<String> {
        use govrun_govern::decide::{AGENT_PREFIX, USER_PREFIX};
        let mut lines = Vec::new();
        for e in self.ledger.entries() {
            let who = match e.kind {
                EntryKind::UserTurn => USER_PREFIX,
                EntryKind::AssistantTurn => AGENT_PREFIX,
                _ => continue,
            };
            let mut fenced = false;
            for line in e.text.lines() {
                if line.trim() == crate::user_run::OUTPUT_OPEN {
                    fenced = true;
                    continue;
                }
                if line.trim() == crate::user_run::OUTPUT_CLOSE {
                    fenced = false;
                    continue;
                }
                if fenced || line.trim().is_empty() {
                    continue;
                }
                lines.push(format!("{who}{}", masked(line.trim())));
            }
        }
        // Enough of each for the gate's pick.
        let start = lines.len().saturating_sub(200);
        lines.split_off(start)
    }

    /// Asks the session's decision model about pending ask `ask_id` (see
    /// [`govrun_govern::decide`]). A stop while it answers interrupts it.
    async fn route_ask(&self, ask_id: &str, cancel: &CancellationToken) -> AskRoute {
        let gate = self.gate.clone();
        let lines = self.transcript_tail();
        let id = ask_id.to_string();
        let plan = match tokio::task::spawn_blocking(move || gate.decision_plan(&id, &lines)).await
        {
            Ok(Some(p)) => p,
            _ => return AskRoute::Skip,
        };
        // The client holds its own deadline; this one is a backstop.
        let wait = govrun_provider::DECISION_DEADLINE + std::time::Duration::from_secs(1);
        let result = tokio::select! {
            r = tokio::time::timeout(wait, plan.model.decide(&plan.request)) => match r {
                Ok(Ok(resp)) => Ok(resp),
                Ok(Err(e)) => {
                    if let Some(line) = self.gate.decision_routing().failed(&e) {
                        self.observer.note(NoteKind::Decision, &line);
                    }
                    Err(e.to_string())
                }
                Err(_) => {
                    if let Some(line) = self.gate.decision_routing().timed_out() {
                        self.observer.note(NoteKind::Decision, &line);
                    }
                    Err("no answer within the deadline".to_string())
                }
            },
            _ = cancel.cancelled() => return AskRoute::Interrupted,
        };
        if let Ok(resp) = &result {
            self.observer.decision_call(
                &format!("{}{ask_id}", govrun_govern::decide::ASK_PURPOSE_PREFIX),
                &resp.audit_answers(),
                resp.cost_usd.unwrap_or(0.0),
                resp.latency_ms,
            );
        }
        let gate = self.gate.clone();
        match tokio::task::spawn_blocking(move || gate.decision_settle(&plan, result)).await {
            Ok(r) => AskRoute::Done(r),
            Err(_) => AskRoute::Skip,
        }
    }

    async fn gate_resolve(&self, ask_id: &str, allow: bool) -> GateDecision {
        let gate = self.gate.clone();
        let id = ask_id.to_string();
        let answer = if allow {
            AskAnswer::Allow
        } else {
            AskAnswer::Deny
        };
        // Who answered, when it was no person (an unattended run).
        let reason = self.asks.take_reason(ask_id);
        match tokio::task::spawn_blocking(move || gate.resolve_ask_with(&id, answer, reason)).await
        {
            Ok(Ok(d)) => d,
            _ => unavailable(),
        }
    }

    /// Records the call's finish with the gate; `error` is the tool's
    /// error marker (see [`error_marker`]) when it returned one.
    pub(crate) async fn gate_after(
        &self,
        call: &ToolCall,
        intent: &Intent,
        outcome: &ToolOutcome,
        exit: Option<i32>,
        error: Option<String>,
    ) -> Vec<Flag> {
        let gate = self.gate.clone();
        let (id, i, o) = (call.id.clone(), intent.clone(), outcome.clone());
        let name = call.name.clone();
        let command = call
            .input
            .get("command")
            .and_then(|c| c.as_str())
            .map(str::to_string);
        // By the call's own name: a subagent tool shows as a read, and only
        // the built-in reads keep a kept script's grant.
        tokio::task::spawn_blocking(move || match error {
            Some(e) => gate.after_as(&name, &id, &i, &o, None, command.as_deref(), Some(&e)),
            None => gate.after_as(&name, &id, &i, &o, exit, command.as_deref(), None),
        })
        .await
        .unwrap_or_default()
    }

    // ---- step 6 ---------------------------------------------------------

    async fn demote(&mut self, t: &Turn) {
        // Demoting rewrites earlier bytes, which costs the provider's
        // cache everything after the first rewritten result: only once
        // context use reaches the budget's `demote_at_pct`, in batches
        // worth at least DEMOTE_BATCH_TOKENS (a single large result goes
        // at any use).
        // Superseded sensor reports keep their summary line on the same
        // gate as before this threshold existed (seen results worth a
        // batch), whether or not any result is demoted now.
        if self.ledger.demotable_tokens() >= DEMOTE_BATCH_TOKENS {
            self.ledger.demote_sensor_results();
        }
        let report = self.ledger.demote_due(&t.spill, DEMOTE_BATCH_TOKENS);
        if report.demoted == 0 {
            return;
        }
        let failed = t.spill.flush(self.spill.clone()).await;
        if !failed.is_empty() {
            self.spill_failed(&failed);
            self.lost_spills.extend(failed);
        }
        if !self.lost_spills.is_empty() {
            // Stubs whose spill did not land say so instead of naming a path.
            let broken: Vec<(EntryId, String)> = self
                .ledger
                .entries()
                .iter()
                .filter_map(|e| match &e.kind {
                    EntryKind::Stub { handle, .. }
                        if self.lost_spills.contains(&handle.key)
                            && !e.text.contains(SPILL_FAILED) =>
                    {
                        Some((
                            e.id,
                            e.text
                                .replace(&format!("spill {}", handle.key), SPILL_FAILED)
                                // The TOON stub names the spill by its path.
                                .replace(&self.ledger.spill_path(&handle.key), SPILL_FAILED)
                                .replace(
                                    &govrun_context::spill_path(None, &handle.key),
                                    SPILL_FAILED,
                                ),
                        ))
                    }
                    _ => None,
                })
                .collect();
            for (id, text) in broken {
                self.ledger.replace_text(id, text);
            }
        }
        // One note per turn, at its end ([`Agent::note_demoted`]).
        self.demoted.demoted += report.demoted;
        self.demoted.freed = self.demoted.freed.saturating_add(report.freed);
    }

    /// The turn's one demotion note (`demoted 7 results this turn, freed
    /// 12k tokens`; the pane shows it after `compaction: `), when anything
    /// was demoted; resets the count. A subagent's note reaches the parent
    /// under its name.
    fn note_demoted(&mut self) {
        let r = std::mem::take(&mut self.demoted);
        if r.demoted == 0 {
            return;
        }
        let noun = if r.demoted == 1 { "result" } else { "results" };
        self.observer.note(
            NoteKind::Compaction,
            &format!(
                "demoted {} {noun} this turn, freed {} tokens",
                r.demoted,
                govrun_core::tokens::tokens_text(u64::from(r.freed))
            ),
        );
    }

    // ---- step 7 ---------------------------------------------------------

    async fn close(&mut self, t: Turn, stop: StopCause) -> TurnReport {
        let stop = self.behaviour_turn_end(&t, stop).await;
        // The names of the files this turn changed, for the checkpoint.
        let mut files: Vec<String> = Vec::new();
        for r in &t.records {
            for f in &r.files_touched {
                let shown = f
                    .strip_prefix(&self.cfg.workspace)
                    .unwrap_or(f)
                    .display()
                    .to_string();
                if !files.contains(&shown) {
                    files.push(shown);
                }
            }
        }
        self.turn_files = files;
        if self.cfg.reviewer_at_turn_end {
            self.reviewer_hook();
        }
        // A runaway turn cut short spared at least one more call: counted
        // at the session's average input per call.
        if matches!(stop, StopCause::Stuck | StopCause::MaxToolCalls) {
            let c = self.cache;
            if c.responses > 0 {
                // Each part of the average input at its own catalog price.
                let n = u64::from(c.responses);
                let (read, write, plain) = (c.cache_read / n, c.cache_write / n, c.uncached / n);
                let m = &self.model;
                let usd = (plain as f64 * m.input_per_mtok
                    + read as f64 * m.cache_read_per_mtok
                    + write as f64 * m.cache_write_per_mtok)
                    .round() as u64;
                self.count_saving(SavingSource::Runaway, read + write + plain, Some(usd));
            }
        }
        self.flush_savings().await;
        self.note_demoted();
        match stop {
            // The context notes were written where the turn ended.
            StopCause::EndTurn | StopCause::ProviderError | StopCause::ContextWindow => {}
            // The pre-call check's own line already said why.
            StopCause::Budget if t.budget_noted => {}
            StopCause::Budget | StopCause::MaxToolCalls => self
                .observer
                .note(NoteKind::Budget, &format!("turn stopped: {}", stop.word())),
            StopCause::Stuck => self.observer.note(NoteKind::Stuck, "turn stopped: stuck"),
            // One line for an interruption (`turn stopped by you`); the
            // pane adds none of its own. The audit gets its `interrupted`
            // row here, before the session's `task_finished`.
            StopCause::Interrupted => {
                self.observer.note(NoteKind::Error, TURN_STOPPED_BY_YOU);
                let (turn, sent) = (t.number, tokens_sent_estimate(&t));
                let gate = self.gate.clone();
                let _ = tokio::task::spawn_blocking(move || gate.interrupted(turn, sent)).await;
            }
            StopCause::GateRefusedAll => self
                .observer
                .note(NoteKind::Error, &format!("turn stopped: {}", stop.word())),
        }

        let facts = facts::extract(t.number, &self.cfg.workspace, &t.assistant_text, &t.records);
        let memory = self.memory.clone();
        let n = facts.len() as u32;
        let recorded = tokio::task::spawn_blocking(move || memory.record(&facts))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        let facts_recorded = match recorded {
            Ok(()) => n,
            Err(e) => {
                self.observer
                    .note(NoteKind::Error, &format!("memory write failed: {e}"));
                0
            }
        };
        self.log(SessionLine::End {
            turn: t.number,
            stop,
            usage: t.usage,
            cost: t.cost,
        })
        .await;
        // gate.task_finished is the session owner's call, on exit.
        TurnReport {
            stop,
            tool_calls: t.tool_calls,
            usage: t.usage,
            cost: t.cost,
            compactions: t.compactions,
            streamed_output: t.streamed_output,
            facts_recorded,
            duration: t.started.elapsed(),
            cut_input_tokens: t.cut_input,
        }
    }

    pub(crate) fn spill_failed(&self, keys: &[String]) {
        self.observer.note(
            NoteKind::Error,
            &format!(
                "spill failed for {} output(s): {}",
                keys.len(),
                keys.join(", ")
            ),
        );
    }

    /// Where the end-of-turn reviewer pass plugs in (a later release).
    fn reviewer_hook(&self) {}

    /// One session log line, written off the runtime thread.
    pub(crate) async fn log(&self, line: SessionLine) {
        if let Err(e) = self.session.append_async(line).await {
            self.observer
                .note(NoteKind::Error, &format!("session log write failed: {e}"));
        }
    }
}

// ---- /goal: the check command -------------------------------------

/// The lines of a check's output the next turn quotes; more spill.
pub const GOAL_TAIL_LINES: usize = 20;
/// The most characters of a check's output the next turn quotes.
pub const GOAL_TAIL_CHARS: usize = 8_000;

impl Agent {
    /// Runs a goal's check `command` outside a turn, as the agent's own
    /// `bash` call: the same gate (floor, policy, hooks, an ask that waits
    /// for the user or goes to the phone), the same audit rows and the
    /// tool's own per-call timeout. Nothing enters the conversation here:
    /// the harness quotes the end of the output in the next turn, and a
    /// longer output is spilled so the model can read the rest.
    pub async fn run_goal_check(
        &mut self,
        command: &str,
        cancel: &CancellationToken,
    ) -> crate::goal_tool::GoalCheck {
        use crate::goal_tool::GoalCheck;
        use crate::user_run::RunEnd;
        let call = ToolCall {
            id: format!("goal-{}", uuid::Uuid::new_v4().simple()),
            name: "bash".to_string(),
            input: serde_json::json!({ "command": command }),
        };
        let slot = self.check(&call, cancel).await;
        let (end, exit, text) = match slot {
            Slot::Run { intent, verdict } => {
                let run = self.toolbox.run_with_intent(&call, &intent);
                let result = tokio::select! {
                    r = run => r,
                    _ = cancel.cancelled() => Err(ToolError::Io(
                        std::io::Error::other("interrupted: the command was stopped"),
                    )),
                };
                match result {
                    Ok(out) => {
                        let exit = exit_code(&out.summary);
                        let flags = self.gate_after(&call, &intent, &out, exit, None).await;
                        for f in flags {
                            self.observer
                                .note(NoteKind::Flag, &masked(&format!("{}: {}", f.rule, f.what)));
                        }
                        let finished = ToolCallView {
                            bytes_returned: out.bytes as u64,
                            ..view(&call, Some(&intent))
                        };
                        self.observer
                            .tool_finished(&finished, &masked(&out.summary), verdict);
                        (RunEnd::Ran, exit, out.text)
                    }
                    Err(e) => {
                        let summary = error_summary(&e);
                        let failed = error_outcome(&summary);
                        self.gate_after(&call, &intent, &failed, None, Some(error_marker(&e)))
                            .await;
                        self.observer.tool_finished(
                            &view(&call, Some(&intent)),
                            &masked(&summary),
                            "error",
                        );
                        let end = if cancel.is_cancelled() {
                            RunEnd::Stopped
                        } else {
                            RunEnd::NotRun
                        };
                        (end, None, format!("error: {e}"))
                    }
                }
            }
            Slot::Settled {
                text,
                verdict,
                intent,
                error,
            } => {
                let summary = match error {
                    Some(kind) => format!("error: {kind}"),
                    None => text.clone(),
                };
                self.observer.tool_finished(
                    &view(&call, intent.as_ref()),
                    &masked(&summary),
                    verdict,
                );
                (RunEnd::NotRun, None, text)
            }
            Slot::Interrupted => (RunEnd::Stopped, None, String::new()),
        };
        let output = masked(&text);
        let lines = output.lines().count();
        let spill = (lines > GOAL_TAIL_LINES || output.chars().count() > GOAL_TAIL_CHARS)
            .then(|| self.spill.put(&call.id, &output).key);
        GoalCheck {
            end,
            exit,
            output,
            spill,
        }
    }
}

impl Agent {
    /// An enforced arm's mid-task check: the task's check
    /// through the governed `bash` path, its result into the context as
    /// program output. At most [`crate::approach::MID_CHECKS_PER_ATTEMPT`]
    /// an attempt; nothing for `plain`, `repaired` and `lessons`.
    async fn approach_check(&mut self, cancel: &CancellationToken) {
        if !self.cfg.approach.enforced() || !self.approach_state.may_check() {
            return;
        }
        let Some(command) = self.cfg.approach_check.clone() else {
            return;
        };
        self.approach_state.mid_checks += 1;
        let n = self.approach_state.mid_checks;
        let c = self.run_goal_check(&command, cancel).await;
        let note = crate::approach::check_note(&command, c.exit, &c.output, n);
        self.ledger.push(
            Layer::RecentWindow,
            EntryKind::Sensor {
                tool: "check".to_string(),
            },
            note,
            None,
        );
    }

    /// The attempt's tool calls judged by its arm and its mid-task checks.
    pub fn approach_counts(&self) -> (u32, u32) {
        (self.approach_state.steps, self.approach_state.mid_checks)
    }
}

/// The stop note of a behaviour rule: `phantom-path · <evidence> · the
/// turn stops`.
fn bh_stop_note(rule: bh::Rule, evidence: &str) -> String {
    format!("{} · {} · the turn stops", rule.id(), masked(evidence))
}

/// The behaviour rules from the loop's side (see [`crate::behaviour`]).
impl Agent {
    /// Hands the agent the session's goal board: the `no-progress` rule
    /// reads whether a goal or queue run is going, and the last turn's
    /// `no-evidence` and `no-progress` are written to it.
    pub fn set_goal_board(&mut self, board: crate::goal_tool::GoalSlot) {
        self.goal_board = Some(board);
    }

    /// The clock the stuck detector reads: whether identical calls came
    /// close together (tests pass their own).
    pub fn set_clock(&mut self, clock: crate::Clock) {
        self.clock = clock;
    }

    /// Triggers today per rule, by id, for `/behaviour`.
    pub fn behaviour_counts(&self) -> Vec<(&'static str, u32)> {
        let st = self.behaviour_state();
        bh::Rule::ALL
            .iter()
            .map(|r| (r.id(), st.counts.get(r).copied().unwrap_or(0)))
            .collect()
    }

    pub(crate) fn behaviour_state(&self) -> std::sync::MutexGuard<'_, bh::State> {
        self.behaviour.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One trigger the loop handles itself (no gate decision): its audit
    /// row and its count.
    fn behaviour_trigger(&self, rule: bh::Rule, response: bh::Response, evidence: &str) {
        self.gate.behaviour_flag(rule, response, evidence);
        *self.behaviour_state().counts.entry(rule).or_insert(0) += 1;
    }

    /// The rules on a call before the gate: the strictest ask, block or
    /// stop as the gate's hit; the rest are noted.
    /// The spec of the tool `name`, when it has one.
    fn spec_of(&self, name: &str) -> Option<govrun_provider::ToolSpec> {
        self.toolbox.specs().into_iter().find(|s| s.name == name)
    }

    /// The row's value-free line for a call whose arguments were not
    /// accepted.
    fn bad_input_row(&self, call: &ToolCall, text: &str) -> String {
        if let Some(said) = crate::args::said_in(text) {
            return crate::args::row(self.spec_of(&call.name).as_ref(), &call.input, said);
        }
        match corrective_reason(text) {
            Some(why) => format!("{}: {why}", crate::args::NOT_ACCEPTED),
            None => crate::args::NOT_ACCEPTED.to_string(),
        }
    }

    fn behaviour_before(
        &self,
        call: &ToolCall,
        intent: &Intent,
    ) -> (Option<bh::Hit>, Vec<bh::Trigger>) {
        let path = intent.paths.first().map(std::path::PathBuf::as_path);
        // A patch's entries are judged on their fenced paths, as an edit's.
        let triggers = if call.name == "patch" {
            let targets =
                govrun_tools::tools::patch::entry_targets(&call.input, self.toolbox.fence());
            self.behaviour_state()
                .before_patch(&call.input, &targets, &self.cfg.workspace)
        } else {
            self.behaviour_state()
                .before(&call.name, &call.input, path, &self.cfg.workspace)
        };
        let settings = self.gate.behaviour();
        let mut hit: Option<bh::Hit> = None;
        let mut noted = Vec::new();
        for t in triggers {
            let r = match settings.response(t.rule) {
                bh::Response::Ask if !self.cfg.behaviour_asks => bh::Response::Note,
                // Under auto-approve a whole rewrite is noted, not asked:
                // the user asked for the work and every edit is
                // checkpointed. The other asking rules still ask.
                bh::Response::Ask
                    if t.rule == bh::Rule::WholeRewrite && self.gate.auto_approve() =>
                {
                    bh::Response::Note
                }
                r => r,
            };
            match r {
                bh::Response::Off => {}
                bh::Response::Note => noted.push(t),
                _ => {
                    if hit.as_ref().is_none_or(|h| r > h.response) {
                        if let Some(h) = hit.take() {
                            noted.push(bh::Trigger {
                                rule: h.rule,
                                evidence: h.evidence,
                            });
                        }
                        hit = Some(bh::Hit {
                            rule: t.rule,
                            response: r,
                            evidence: t.evidence,
                        });
                    } else {
                        noted.push(t);
                    }
                }
            }
        }
        (hit, noted)
    }

    /// Notes from the rules on a call: audited and counted now, given to
    /// the model and the transcript after the call ([`Agent::behaviour_flush`]).
    fn behaviour_noted(&self, noted: &[bh::Trigger]) {
        for n in noted {
            self.behaviour_trigger(n.rule, bh::Response::Note, &n.evidence);
            self.behaviour_state()
                .pending
                .push((n.rule, n.evidence.clone()));
        }
    }

    /// The rules once a call ran: the row's word when one triggered.
    /// `ask`, `block` and `stop` all end the turn here: the call already ran.
    fn behaviour_after(
        &self,
        call: &ToolCall,
        slot: &Slot,
        outcome: &Option<Result<ToolOutcome, ToolError>>,
    ) -> Option<&'static str> {
        let Slot::Run { intent, .. } = slot else {
            return None;
        };
        let (failed, exit) = match outcome {
            Some(Ok(o)) => {
                let exit = exit_code(&o.summary);
                (exit.is_some_and(|c| c != 0), exit)
            }
            Some(Err(_)) => (true, None),
            None => return None,
        };
        let path = intent.paths.first().map(std::path::PathBuf::as_path);
        let mut triggers = self.behaviour_state().after(
            &call.name,
            &call.input,
            path,
            &self.cfg.workspace,
            failed,
            exit,
        );
        // What a tool returned is untrusted content (never the user's own
        // text): a known injection phrase in it is noted.
        if let Some(Ok(o)) = outcome
            && let Some(t) = bh::injection(&call.name, &o.text)
        {
            triggers.push(t);
        }
        let settings = self.gate.behaviour().clone();
        let mut tag = None;
        // `memory-storm` notes at ten facts and stops the turn at twenty.
        let storm_stop = self.behaviour_state().remembered >= crate::behaviour::MEMORY_STOP;
        for t in triggers {
            let response = match settings.response(t.rule) {
                bh::Response::Note if t.rule == bh::Rule::MemoryStorm && storm_stop => {
                    bh::Response::Stop
                }
                r => r,
            };
            match response {
                bh::Response::Off => {}
                bh::Response::Note => {
                    self.behaviour_noted(std::slice::from_ref(&t));
                    tag = tag.or(Some(t.rule.noted_word()));
                }
                _ => {
                    self.behaviour_trigger(t.rule, bh::Response::Stop, &t.evidence);
                    let mut st = self.behaviour_state();
                    if st.stop.is_none() {
                        st.stop = Some((t.rule, t.evidence));
                    }
                    tag = Some(t.rule.stopped_word(failed));
                }
            }
        }
        tag
    }

    /// Gives the waiting notes: a line the model reads with its next
    /// request, a muted transcript line, a session log line.
    async fn behaviour_flush(&mut self, t: &Turn) {
        let pending = std::mem::take(&mut self.behaviour_state().pending);
        for (rule, evidence) in pending {
            let line = format!("{} · {}", rule.id(), masked(&evidence));
            self.ledger.push(
                Layer::RecentWindow,
                EntryKind::Sensor {
                    tool: "behaviour".to_string(),
                },
                format!("behaviour rule {line}"),
                None,
            );
            self.observer.note(NoteKind::Behaviour, &line);
            self.log(SessionLine::Note {
                turn: t.number,
                text: line,
            })
            .await;
        }
    }

    /// The rules when the turn ends: `no-evidence` on a finished turn,
    /// `no-progress` in a goal or queue run. Returns the turn's stop.
    async fn behaviour_turn_end(&mut self, t: &Turn, stop: StopCause) -> StopCause {
        if stop != StopCause::EndTurn {
            return stop;
        }
        let board = self.goal_board.clone();
        let (run, fresh) = board
            .as_ref()
            .and_then(|b| {
                b.lock()
                    .ok()
                    .map(|mut b| (b.run, std::mem::take(&mut b.fresh_task)))
            })
            .unwrap_or((false, false));
        let last = t.assistant_text.last().cloned().unwrap_or_default();
        let files_changed = t.records.iter().any(|r| !r.files_touched.is_empty());
        let triggers =
            self.behaviour_state()
                .turn_end(&last, t.tool_calls, files_changed, run, fresh);
        let settings = self.gate.behaviour().clone();
        let mut stop = stop;
        for tr in triggers {
            let r = settings.response(tr.rule);
            match (tr.rule, r) {
                (_, bh::Response::Off) => {}
                // At the turn's end there is nothing left to ask about:
                // any other setting notes it, and a goal is not met by it.
                (bh::Rule::NoEvidence, _) => {
                    self.behaviour_trigger(tr.rule, bh::Response::Note, &tr.evidence);
                    self.behaviour_state()
                        .pending
                        .push((tr.rule, bh::NO_EVIDENCE_NOTE.to_string()));
                    self.behaviour_flush(t).await;
                    if let Some(b) = &board
                        && let Ok(mut b) = b.lock()
                    {
                        b.no_evidence = true;
                    }
                }
                (_, bh::Response::Note) => {
                    self.behaviour_trigger(tr.rule, bh::Response::Note, &tr.evidence);
                    self.behaviour_state().pending.push((tr.rule, tr.evidence));
                    self.behaviour_flush(t).await;
                }
                _ => {
                    self.behaviour_trigger(tr.rule, bh::Response::Stop, &tr.evidence);
                    self.corrective_note(&bh_stop_note(tr.rule, &tr.evidence), t)
                        .await;
                    if tr.rule == bh::Rule::NoProgress
                        && let Some(b) = &board
                        && let Ok(mut b) = b.lock()
                    {
                        b.no_progress = true;
                    }
                    stop = StopCause::Stuck;
                }
            }
        }
        stop
    }
}

impl Turn {
    fn new(number: u32) -> Self {
        Turn {
            number,
            started: Instant::now(),
            usage: Usage::default(),
            cost: Cost::default(),
            tool_calls: 0,
            compactions: 0,
            seen: HashMap::new(),
            results: std::collections::HashSet::new(),
            changes: HashMap::new(),
            tool_time: std::time::Duration::ZERO,
            tool_base: std::time::Duration::ZERO,
            ran_wall: None,
            inlined: HashMap::new(),
            repeat_noted: false,
            failed_edits: 0,
            edits_noted: false,
            refused_streak: 0,
            unseen: Vec::new(),
            assistant_text: Vec::new(),
            records: Vec::new(),
            spill: Queued::default(),
            edited: Vec::new(),
            sent_estimate: 0,
            cut_input: 0,
            streamed_output: 0,
            overflow_retried: false,
            budget_noted: false,
            images: 0,
            row_tag: None,
        }
    }
}

/// The transcript's one line for a turn the user stopped (Ctrl-C). The
/// session's word elsewhere is `stopped by you`
/// ([`govrun_core::FinishReason::StoppedByYou`]).
pub const TURN_STOPPED_BY_YOU: &str = "turn stopped by you";

/// Input tokens the turn sent so far, as an estimate: the provider's
/// count for its finished calls plus the request estimate of each call
/// cut mid-stream.
fn tokens_sent_estimate(t: &Turn) -> u64 {
    let measured =
        u64::from(t.usage.input) + u64::from(t.usage.cache_read) + u64::from(t.usage.cache_write);
    measured + u64::from(t.cut_input)
}

/// Streams text deltas to the pane and counts the output as it arrives.
/// `u` within what one call of `model` can use: input (with cache reads
/// and writes) at most the context window, output at most the model's
/// output limit (the window when the catalog has none). True when
/// anything was cut.
pub(crate) fn plausible_usage(u: Usage, model: &ModelInfo) -> (Usage, bool) {
    let window = model.context_window;
    if window == 0 {
        return (u, false);
    }
    let max_out = if model.max_output > 0 {
        model.max_output
    } else {
        window
    };
    let input = u.input.min(window);
    let cache_read = u.cache_read.min(window - input);
    let cache_write = u.cache_write.min(window - input - cache_read);
    let clamped = Usage {
        input,
        output: u.output.min(max_out),
        cache_read,
        cache_write,
    };
    (clamped, clamped != u)
}

struct ObserverSink {
    observer: Arc<dyn TurnObserver>,
    /// Output tokens so far, by the heuristic.
    output: u32,
    /// Attempts whose stream opened and then failed
    /// ([`StreamSink::attempt_failed`]).
    failed_attempts: u32,
}

impl StreamSink for ObserverSink {
    fn attempt_failed(&mut self) {
        self.failed_attempts = self.failed_attempts.saturating_add(1);
    }

    fn retrying(&mut self, retry: u32, of: u32, wait: std::time::Duration) {
        self.observer.rate_limited(retry, of, wait);
    }

    fn event(&mut self, e: StreamEvent) {
        use govrun_context::TokenCounter;
        match e {
            // The name only: the input is still being written and the
            // gate has not seen it.
            StreamEvent::ToolUseStart { name, .. } => self.observer.tool_preparing(&name),
            StreamEvent::TextDelta(s) => {
                self.output = self
                    .output
                    .saturating_add(govrun_context::Heuristic.count(&s));
                self.observer.text_delta(&s);
            }
            StreamEvent::ToolUseInputDelta { partial_json, .. } => {
                self.output = self
                    .output
                    .saturating_add(govrun_context::Heuristic.count(&partial_json));
            }
            _ => {}
        }
    }
}

/// The pane's view of a call. Its subject (the intent summary, or the raw
/// input when the tool rejected it) is secret-redacted; the raw input is
/// redacted whole before it is cut, so a cut never splits a key past the
/// redactor.
pub(crate) fn view(call: &ToolCall, intent: Option<&Intent>) -> ToolCallView {
    ToolCallView {
        call_id: call.id.clone(),
        tool: call.name.clone(),
        summary: match intent {
            Some(i) => masked(&i.summary),
            None => masked(&canonical(&call.input)).chars().take(120).collect(),
        },
        bytes_returned: 0,
        subject: subject(call),
        change: None,
        image: false,
        shown: shown_text(call),
        result: None,
    }
}

/// What a bare heredoc-to-stdout bash call prints, redacted.
fn shown_text(call: &ToolCall) -> Option<String> {
    if call.name != "bash" {
        return None;
    }
    let cmd = call.input.get("command")?.as_str()?;
    crate::shown::stdout_text(cmd).map(|t| masked(&t))
}

/// `c` with secrets redacted from its diff lines, for the observer.
pub(crate) fn masked_change(c: &govrun_tools::FileChange) -> govrun_tools::FileChange {
    govrun_tools::FileChange {
        diff: govrun_tools::redact_diff(&c.diff),
        path: masked(&c.path),
        ..c.clone()
    }
}

/// `text` with secrets replaced by `[redacted:...]`, for the observer.
pub(crate) fn masked(text: &str) -> String {
    govrun_tools::secrets::redact(text).0
}

/// An ask's subject, the same way the tool row's is: the command for
/// bash, the path or pattern for other tools. Redacted whole before it
/// is cut, so a cut never splits a key past the redactor.
pub(crate) fn subject(call: &ToolCall) -> String {
    const FIELDS: [&str; 5] = ["command", "pattern", "path", "file_path", "url"];
    let target = call
        .input
        .as_object()
        .and_then(|o| FIELDS.iter().find_map(|k| o.get(*k)?.as_str()))
        .unwrap_or_default();
    // A job's read, stop or list names its action and id: `read · j1`.
    let job_target;
    let target = if target.is_empty() && call.name == "job" {
        let word = |k: &str| call.input.get(k).and_then(|v| v.as_str()).unwrap_or("");
        job_target = [word("action"), word("id")]
            .into_iter()
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        job_target.as_str()
    } else if target.is_empty() && call.name == "patch" {
        // A patch names its file count: `patch · 3 files`.
        let mut files = govrun_tools::tools::patch::entry_paths(&call.input);
        files.sort_unstable();
        files.dedup();
        job_target = format!(
            "{} file{}",
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        );
        job_target.as_str()
    } else {
        target
    };
    masked(&format!("{} · {target}", call.name))
        .chars()
        .take(120)
        .collect()
}

/// The pane's word for an allowed call.
fn verdict_word(d: &GateDecision) -> &'static str {
    match (d.verdict, d.enforced, d.source) {
        // A command the user ran from the harness input: the row is theirs.
        (_, _, Source::RunByUser) => crate::user_run::YOU,
        (VerdictKind::Allow, _, Source::User) => "allow (user)",
        // Auto-approve answered the ask: `allowed · auto` on the row.
        (VerdictKind::Allow, _, Source::Auto) => "allow (auto)",
        // The session's decision model answered the ask.
        (VerdictKind::Allow, _, Source::Decision) => "allow (decision)",
        // A session-written script run the user kept with `s`.
        (VerdictKind::Allow, _, Source::Session)
            if d.reason.as_deref() == Some(govrun_govern::KEPT_SCRIPT_REASON) =>
        {
            "allow (kept)"
        }
        (VerdictKind::Allow, _, _) => "allow",
        (VerdictKind::Deny, false, _) => "would deny",
        (VerdictKind::Ask, false, _) => "would ask",
        (VerdictKind::Deny, true, _) | (VerdictKind::Ask, true, _) => "allow",
    }
}

/// What raised an ask, in a few words, for the model's refusal when
/// nobody could answer it: the floor's category and reason, a behaviour
/// rule, or the call's shape.
fn what_asks(d: &GateDecision, intent: &Intent) -> String {
    match (d.source, d.reason.as_deref()) {
        (Source::Floor(c), Some(r)) => format!("{} ({r})", c.name()),
        (Source::Behaviour(r), _) => format!("behaviour rule {}", r.id()),
        _ => intent.summary.clone(),
    }
}

/// An ask denied because nobody is at the pane (a headless run): the
/// model's refusal says in one line why it asked.
fn unattended_why(d: &mut GateDecision, why: &str) {
    if let Effect::Refuse { text } = &mut d.effect
        && text.contains("unattended")
    {
        *text = masked(&format!(
            "{text}. {why} asks the user; nobody is at the pane in this run. Tell the user what needs their answer; do not work around it"
        ));
    }
}

/// What came of asking the decision model about a pending ask.
enum AskRoute {
    /// Not asked: no model, or not an ask it may read.
    Skip,
    /// The turn was stopped while it answered.
    Interrupted,
    Done(govrun_govern::Routed),
}

/// A refusal for when the gate could not answer.
fn unavailable() -> GateDecision {
    GateDecision {
        verdict: VerdictKind::Deny,
        source: Source::Default,
        reason: Some(notes::GATE_UNAVAILABLE.to_string()),
        enforced: true,
        effect: Effect::Refuse {
            text: notes::GATE_UNAVAILABLE.to_string(),
        },
    }
}

/// The ToolError variant, for logs and memory (its text can quote files).
/// The model-facing reason an edit, write or patch into `.git` is refused:
/// the hooks are the repository's commit gate; the rest changes through git.
fn git_write_why(p: &std::path::Path) -> &'static str {
    let names: Vec<String> = p
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if names.windows(2).any(|w| w[0] == ".git" && w[1] == "hooks") {
        "the edit tools never write inside .git · \
         .git/hooks is the repository's commit gate: ask the person to change it · \
         git commands still work"
    } else {
        "the edit tools never write inside .git · git commands still work"
    }
}

/// The reason in a repair's corrective text (`the <tool> call was not
/// run: <why>. Call <tool> again …`): built from argument names only.
fn corrective_reason(text: &str) -> Option<String> {
    let t = text.strip_prefix("error: ").unwrap_or(text);
    let (_, rest) = t.split_once(" call was not run: ")?;
    let why = rest.split(". Call ").next().unwrap_or(rest);
    Some(facts::cap(why, 160))
}

fn error_kind(e: &ToolError) -> &'static str {
    match e {
        ToolError::Fence(_) => "Fence",
        ToolError::NotFound(_) => "NotFound",
        ToolError::Ambiguous { .. } => "Ambiguous",
        ToolError::NoMatch { .. } => "NoMatch",
        ToolError::Timeout => "Timeout",
        ToolError::TooLarge { .. } => "TooLarge",
        ToolError::EgressDenied(_) => "EgressDenied",
        ToolError::BadInput(_) => "BadInput",
        ToolError::Io(_) => "Io",
        ToolError::Http(_) => "Http",
        ToolError::Unavailable(_) => "Unavailable",
    }
}

/// The logged line for a failed call: the variant and the first clause of
/// the message (never the closest lines or any file text), redacted.
pub(crate) fn error_summary(e: &ToolError) -> String {
    let kind = error_kind(e);
    if matches!(e, ToolError::NoMatch { .. } | ToolError::Ambiguous { .. }) {
        return format!("error: {kind}");
    }
    let msg = e.to_string();
    let first = msg
        .lines()
        .next()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("");
    let (clean, _) = govrun_tools::secrets::redact(first);
    let clause = facts::cap(&clean, 120);
    // An io error is its message: no `Io: io:` type words on the row.
    if matches!(e, ToolError::Io(_)) {
        return format!("error: {}", plain_error(&format!("{kind}: {clause}")));
    }
    format!("error: {kind}: {clause}")
}

/// An io error's line as people read it: the `Io: io:` type words gone,
/// and a call cut short by Ctrl-C (`interrupted: …`) said plainly:
/// `stopped by you · the MCP call was cancelled`. Other lines unchanged.
pub fn plain_error(line: &str) -> String {
    let rest = line.strip_prefix("Io: ").unwrap_or(line);
    let Some(rest) = rest.strip_prefix("io: ") else {
        return line.to_string();
    };
    match rest.strip_prefix("interrupted: ") {
        Some(why) => format!("stopped by you · {why}"),
        None => rest.to_string(),
    }
}

/// The audit row's error marker for a failed call: the first line of the
/// error's message, cut at its first `;` (never the closest lines an edit
/// found, nor any file text), redacted the way the summary is and capped
/// like it. `not found: /w/repo/main.rs` for a read of a missing file.
pub(crate) fn error_marker(e: &ToolError) -> String {
    let msg = e.to_string();
    let first = msg
        .lines()
        .next()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let line = if first.is_empty() {
        error_kind(e)
    } else {
        first
    };
    facts::cap(&masked(line), 120)
}

/// A caught tool panic as an error outcome.
fn panicked(payload: &(dyn std::any::Any + Send)) -> ToolError {
    let msg = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_string());
    ToolError::Io(std::io::Error::other(format!("tool panicked: {msg}")))
}

/// The outcome the gate records for a call whose tool failed.
pub(crate) fn error_outcome(text: &str) -> ToolOutcome {
    ToolOutcome {
        text: text.to_string(),
        summary: text.to_string(),
        files_touched: Vec::new(),
        bytes: text.len(),
        duration: std::time::Duration::ZERO,
        redactions: 0,
        shape: None,
        redirects: Vec::new(),
        change: None,
        image: None,
    }
}

/// The exit code in a bash summary (`… → exit 0, …`).
pub(crate) fn exit_code(summary: &str) -> Option<i32> {
    let rest = &summary[summary.rfind("→ exit ")? + "→ exit ".len()..];
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

fn add_usage(total: &mut Usage, u: Usage) {
    total.input = total.input.saturating_add(u.input);
    total.output = total.output.saturating_add(u.output);
    total.cache_read = total.cache_read.saturating_add(u.cache_read);
    total.cache_write = total.cache_write.saturating_add(u.cache_write);
}

#[cfg(test)]
mod tests {
    use super::exit_code;

    #[test]
    fn a_huge_result_is_fingerprinted_by_its_head_and_length() {
        let head = "a".repeat(256 * 1024);
        let one = format!("{head}x");
        let two = format!("{head}y");
        assert_eq!(
            super::result_fingerprint(&one, None),
            super::result_fingerprint(&two, None)
        );
        assert_ne!(
            super::result_fingerprint(&one, None),
            super::result_fingerprint(&format!("{one}z"), None)
        );
        assert_ne!(
            super::result_fingerprint("ab", None),
            super::result_fingerprint("ac", None)
        );
    }

    #[test]
    fn a_dropped_images_line_is_one_short_clean_line() {
        let name = format!("a\x1b[31m\nb{}.png", "x".repeat(400));
        let line = crate::render::room_line(&name);
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.chars().count() <= 220, "{}", line.chars().count());
        assert!(line.starts_with("[image dropped to make room: a"), "{line}");
    }

    /// Keeps what the stream sink told the observer, as words.
    #[derive(Default)]
    struct Said(std::sync::Mutex<Vec<String>>);

    impl crate::TurnObserver for Said {
        fn text_delta(&self, s: &str) {
            self.0.lock().unwrap().push(format!("text {s}"));
        }
        fn tool_started(&self, _call: &crate::ToolCallView) {}
        fn tool_finished(&self, _call: &crate::ToolCallView, _o: &str, _v: &str) {}
        fn status(&self, _line: crate::StatusLine) {}
        fn context_line(&self, _line: &str) {}
        fn ask(&self, _ask: crate::AskView) {}
        fn note(&self, _kind: crate::NoteKind, _text: &str) {}
        fn tool_preparing(&self, tool: &str) {
            self.0.lock().unwrap().push(format!("preparing {tool}"));
        }
        fn rate_limited(&self, retry: u32, of: u32, wait: std::time::Duration) {
            self.0
                .lock()
                .unwrap()
                .push(format!("limited {retry}/{of} {}s", wait.as_secs()));
        }
    }

    #[test]
    fn the_sink_names_a_tool_call_as_it_starts_and_never_its_input() {
        use govrun_provider::{StreamEvent, StreamSink};
        let said = std::sync::Arc::new(Said::default());
        let mut sink = super::ObserverSink {
            observer: said.clone(),
            output: 0,
            failed_attempts: 0,
        };
        sink.event(StreamEvent::TextDelta("Let me edit it.".into()));
        sink.event(StreamEvent::ToolUseStart {
            id: "t1".into(),
            name: "edit".into(),
        });
        sink.event(StreamEvent::ToolUseInputDelta {
            id: "t1".into(),
            partial_json: "{\"path\":\"secret.txt\"".into(),
        });
        sink.retrying(1, 3, std::time::Duration::from_secs(12));
        let seen = said.0.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "text Let me edit it.".to_string(),
                "preparing edit".to_string(),
                "limited 1/3 12s".to_string(),
            ]
        );
        assert!(sink.output > 0, "the input still counts as output");
    }

    #[test]
    fn exit_code_from_a_bash_summary() {
        assert_eq!(
            exit_code("bash cargo test → exit 0, 10 bytes, 0 stderr lines"),
            Some(0)
        );
        assert_eq!(
            exit_code("bash false → exit 1, 0 bytes, 0 stderr lines"),
            Some(1)
        );
        assert_eq!(exit_code("bash sleep → exit timeout, timed_out"), None);
        assert_eq!(exit_code("read a.txt"), None);
    }

    #[test]
    fn an_io_error_reads_as_its_message_with_no_type_prefixes() {
        use govrun_tools::ToolError;
        let io = |m: &str| ToolError::Io(std::io::Error::other(m.to_string()));
        assert_eq!(
            super::error_summary(&io("interrupted: the MCP call was cancelled")),
            "error: stopped by you · the MCP call was cancelled"
        );
        assert_eq!(
            super::error_summary(&io("permission denied")),
            "error: permission denied"
        );
        let s = super::error_summary(&io("interrupted: the wait was stopped"));
        assert!(!s.contains("Io:") && !s.contains("io:"), "{s}");
    }

    #[test]
    fn error_marker_is_the_first_clause_redacted() {
        use govrun_tools::ToolError;
        let e = ToolError::NotFound(std::path::PathBuf::from("/w/repo/main.rs"));
        assert_eq!(super::error_marker(&e), "not found: /w/repo/main.rs");
        let e = ToolError::NoMatch {
            closest: vec![govrun_tools::Candidate {
                line: 3,
                text: "private body".into(),
            }],
        };
        assert_eq!(super::error_marker(&e), "old text not found");
        let key = format!("sk-ant-api03-{}", "A".repeat(30));
        let e = ToolError::Http(format!("401 for key {key}\nsecond line"));
        let m = super::error_marker(&e);
        assert!(!m.contains("sk-ant-api03-AAAA"), "{m}");
        assert!(!m.contains("second line"), "{m}");
    }

    #[test]
    fn a_bedrock_access_denied_keeps_aws_own_reason() {
        let raw = "bad request: AWS denied access to model `us.anthropic.claude-haiku-5-5-v1:0` in us-east-1: anthropic.claude-haiku-5-5 is not available for this account, contact AWS Sales · enable access to this model in the Bedrock console (Model access) in us-east-1, or check that your IAM identity may call bedrock:InvokeModelWithResponseStream";
        let s = super::model_error_note(raw);
        assert!(s.contains("not available for this account"), "{s}");
        assert!(s.contains("enable"), "{s}");
        let long = super::model_error_note(&format!("{} tail", "word ".repeat(100)));
        assert!(
            long.chars().count() <= 320 && long.ends_with("word…"),
            "{long}"
        );
    }

    #[test]
    fn provider_errors_are_one_short_redacted_line() {
        let raw = format!(
            "bad request: key sk-ant-api03-{} rejected {}\nsecond line",
            "A".repeat(30),
            "x".repeat(300)
        );
        let s = super::short_error(&raw);
        assert!(!s.contains("sk-ant-api03-AAAA"), "{s}");
        assert!(!s.contains("second line"));
        assert!(s.chars().count() <= 120);
        assert!(s.ends_with('…'));
        assert_eq!(super::short_error("overloaded"), "overloaded");
    }

    #[test]
    fn only_a_leading_overflow_message_triggers_a_refit() {
        use govrun_provider::ProviderError::BadRequest;
        assert!(super::is_context_overflow(&BadRequest(
            "prompt is too long: 210000 tokens > 200000 maximum".into()
        )));
        assert!(super::is_context_overflow(&BadRequest(
            "This model's maximum context length is 128000 tokens".into()
        )));
        assert!(!super::is_context_overflow(&BadRequest(
            "messages.3: invalid text 'the prompt is too long for me'".into()
        )));
        assert!(!super::is_context_overflow(
            &govrun_provider::ProviderError::Overloaded
        ));
    }

    fn priced(input: f64, output: f64, cache_write: f64) -> govrun_provider::ModelInfo {
        let mut m = govrun_provider::Catalog::bundled()
            .get("claude-sonnet-5")
            .unwrap()
            .clone();
        m.input_per_mtok = input;
        m.output_per_mtok = output;
        m.cache_read_per_mtok = input / 10.0;
        m.cache_write_per_mtok = cache_write;
        m
    }

    #[test]
    fn a_call_is_capped_or_stopped_by_what_is_left() {
        use super::{Afford, afford};
        // $2/M in, $2.50/M cache write, $10/M out.
        let m = priced(2.0, 10.0, 2.5);
        // 1000 tokens: 1000 * 1.10 * 2.5 = 2750 micro-USD worst case.
        assert_eq!(afford(&m, 1_000, 16_000, 2_750, 256), Afford::Stop);
        // 2750 + 100 tokens * 10 = 3750.
        assert_eq!(afford(&m, 1_000, 16_000, 3_750, 256), Afford::Stop);
        assert_eq!(
            afford(&m, 1_000, 16_000, 2_750 + 2_560, 256),
            Afford::Send(256)
        );
        assert_eq!(
            afford(&m, 1_000, 16_000, 2_750 + 5_009, 256),
            Afford::Send(500)
        );
        assert_eq!(
            afford(&m, 1_000, 16_000, u64::MAX, 256),
            Afford::Send(16_000)
        );
        // A reply already below the floor that fits is sent as is.
        assert_eq!(
            afford(&m, 1_000, 100, 2_750 + 1_000, 256),
            Afford::Send(100)
        );
        // The uncached price binds when it is the higher one; the 10 %
        // margin rounds up to whole tokens (1 token counts as 2).
        let m = priced(3.0, 15.0, 0.0);
        assert_eq!(afford(&m, 1, 16_000, 6, 1), Afford::Stop);
        assert_eq!(afford(&m, 1, 16_000, 6 + 15, 1), Afford::Send(1));
        // No price: never stopped or capped.
        let free = priced(0.0, 0.0, 0.0);
        assert_eq!(
            afford(&free, 1_000_000, 16_000, 0, 256),
            Afford::Send(16_000)
        );
        // Priced input, free output: only the input is checked.
        let m = priced(2.0, 0.0, 0.0);
        assert_eq!(afford(&m, 1_000, 16_000, 2_201, 256), Afford::Send(16_000));
        assert_eq!(
            afford(&m, u32::MAX, 16_000, u64::MAX - 1, 256),
            Afford::Send(16_000)
        );
    }

    #[test]
    fn a_cap_under_the_providers_minimum_is_not_sent() {
        use super::{Afford, afford};
        let mut m = govrun_provider::Catalog::bundled()
            .iter()
            .find(|m| m.uses_responses())
            .unwrap()
            .clone();
        m.input_per_mtok = 2.0;
        m.output_per_mtok = 10.0;
        m.cache_read_per_mtok = 0.2;
        m.cache_write_per_mtok = 0.0;
        let min = u64::from(m.min_output());
        assert!(min > 16_000);
        // 1000 tokens: 2200 micro-USD of input; the provider sends at
        // least `min` reply tokens whatever is asked.
        assert_eq!(
            afford(&m, 1_000, 16_000, 2_200 + 10 * min, 256),
            Afford::Send(16_000)
        );
        assert_eq!(
            afford(&m, 1_000, 16_000, 2_200 + 10 * min - 10, 256),
            Afford::Stop
        );
        assert_eq!(
            afford(&m, 1_000, 16_000, 2_200 + 10 * 16_000, 256),
            Afford::Stop
        );
    }

    #[test]
    fn an_uncalibrated_estimate_gets_a_wider_margin() {
        use super::{Afford, afford_with_margin};
        let m = priced(2.0, 10.0, 2.5);
        // 1000 tokens at 125 %: 1250 * 2.5 = 3125 micro-USD.
        assert_eq!(
            afford_with_margin(&m, 1_000, 16_000, 3_125, 256, 125),
            Afford::Stop
        );
        assert_eq!(
            afford_with_margin(&m, 1_000, 16_000, 3_125 + 2_560, 256, 125),
            Afford::Send(256)
        );
        assert_eq!(
            afford_with_margin(&m, 1_000, 16_000, 2_750 + 2_560, 256, 110),
            Afford::Send(256)
        );
    }
}
