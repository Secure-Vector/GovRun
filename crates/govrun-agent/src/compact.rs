//! `/compact` as a plan: the dry run shows it, `compact` shows and applies
//! it, and the automatic paths (soft cap, hard guard) apply the same plan
//! with an `auto ·` note.

use std::panic::AssertUnwindSafe;
use std::time::Instant;

use govrun_context::{
    CompactOpts, CompactPlan, CompactResult, CompactStepKind, ContextError, SOFT_CAP_MAX,
    SOFT_CAP_MIN,
};
use govrun_provider::{Block, Message, NullSink, Request, SystemBlock, Usage};
use tokio_util::sync::CancellationToken;

use crate::observer::NoteKind;
use crate::spillq::Queued;
use crate::{Agent, DEFAULT_MAX_OUTPUT};

/// Output tokens a focused summary may use.
const FOCUS_MAX_OUTPUT: u32 = 2_000;
/// Bytes of a focused summary kept, at most.
const FOCUS_SUMMARY_MAX_BYTES: usize = 8_000;

/// `text` cut to at most `max` bytes on a character boundary.
fn cap_bytes(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Output tokens assumed when pricing a focused summary before it runs.
const FOCUS_EXPECTED_OUTPUT: u32 = 1_000;

const FOCUS_INSTRUCTIONS: &str = "You compress the earlier part of a coding session so work can continue. \
Write a compact summary of the conversation you are given, focused on the topic named at the top: \
keep every decision, file path, command and open question about that topic, and reduce everything \
else to one line each. Plain text, no preamble.";

/// Runs `f` off the async thread when the runtime allows it (it may block
/// on a model summarizer), catching a panic.
fn blocking<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    let pass = move || std::panic::catch_unwind(AssertUnwindSafe(f));
    let multi = tokio::runtime::Handle::current().runtime_flavor()
        == tokio::runtime::RuntimeFlavor::MultiThread;
    if multi {
        tokio::task::block_in_place(pass)
    } else {
        pass()
    }
}

impl Agent {
    /// The plan `/compact` would apply, with a focused fold priced from
    /// the model's catalog prices. Nothing changes.
    pub fn compact_plan(&self, opts: &CompactOpts) -> CompactPlan {
        let mut plan = self.ledger.plan_compaction(opts);
        for step in plan.steps_mut() {
            if let CompactStepKind::Fold {
                focused: Some(_),
                estimated_cost_micro_usd,
                input_tokens,
                ..
            } = &mut step.kind
            {
                let u = Usage {
                    input: input_tokens.saturating_add(self.ledger.count_text(FOCUS_INSTRUCTIONS)),
                    output: FOCUS_EXPECTED_OUTPUT,
                    cache_read: 0,
                    cache_write: 0,
                };
                *estimated_cost_micro_usd = u.cost(&self.model).total();
            }
        }
        plan
    }

    /// Plans and applies at once (`/compact`, `/compact keep <topic>`).
    /// Returns the plan with what applying it did, so the pane can draw
    /// the card with its receipt line. An empty plan changes nothing.
    pub async fn compact(&mut self, opts: CompactOpts) -> (CompactPlan, CompactResult) {
        self.compact_cancellable(opts, CancellationToken::new())
            .await
    }

    /// [`Agent::compact`]; `cancel` stops a focused summary's model call
    /// (the structured fold runs instead).
    pub async fn compact_cancellable(
        &mut self,
        opts: CompactOpts,
        cancel: CancellationToken,
    ) -> (CompactPlan, CompactResult) {
        let plan = self.compact_plan(&opts);
        let unchanged = CompactResult {
            before: plan.before,
            after: plan.before,
            ..CompactResult::default()
        };
        if plan.is_empty() {
            return (plan, unchanged);
        }
        let mut written = None;
        if let Some(topic) = &opts.focus {
            match self.focused_summary(&plan, topic, &cancel).await {
                Ok(text) => written = Some(text),
                Err(why) => self.observer.note(
                    NoteKind::Compaction,
                    &format!(
                        "focused summary failed ({}): structured summary instead",
                        crate::turn::short_error(&why)
                    ),
                ),
            }
        }
        let spill = Queued::default();
        let Some(result) = self.apply_compaction(&plan, written, &spill).await else {
            return (plan, unchanged);
        };
        if result.folded.is_some() {
            self.compactions_run = self.compactions_run.saturating_add(1);
        }
        // A manual compaction is a moment the prefix may be rebuilt.
        self.prefix_refresh = true;
        self.audit_context_usage().await;
        self.log_compaction(self.ledger.current_turn(), &result, false)
            .await;
        self.flush_savings().await;
        self.observer.context_line(&self.context_line());
        (plan, result)
    }

    /// Applies `plan` (with `written` as a focused summary, or the
    /// session's summarizer), off the async thread, then flushes the spill
    /// writes. `None` when the plan went stale or the summarizer panicked.
    pub(crate) async fn apply_compaction(
        &mut self,
        plan: &CompactPlan,
        written: Option<String>,
        spill: &Queued,
    ) -> Option<CompactResult> {
        let summarizer = self.summarizer.clone();
        let outside = self.outside_other();
        let ledger = &mut self.ledger;
        let result = blocking(move || match written {
            Some(text) => ledger.apply_plan(plan, Some(text), spill),
            None => ledger.apply_plan_with(plan, summarizer.as_ref(), spill),
        });
        self.log_outside_since(outside).await;
        let failed = spill.flush(self.spill.clone()).await;
        if !failed.is_empty() {
            self.spill_failed(&failed);
            self.lost_spills.extend(failed);
        }
        match result {
            Ok(Ok(r)) => {
                if r.folded.is_some() || r.stubs > 0 || r.spilled > 0 {
                    self.context_shrank();
                    self.count_saving(
                        govrun_core::savings::SavingSource::Compaction,
                        u64::from(r.before.saturating_sub(r.after)),
                        None,
                    );
                }
                Some(r)
            }
            Ok(Err(ContextError::StalePlan)) | Ok(Err(_)) => None,
            Err(_) => {
                self.observer.note(
                    NoteKind::Error,
                    "compaction failed: the summarizer panicked",
                );
                None
            }
        }
    }

    /// The session-log line of an applied plan ([`compaction_line`]).
    ///
    /// [`compaction_line`]: crate::session::compaction_line
    pub(crate) async fn log_compaction(&self, turn: u32, r: &CompactResult, auto: bool) {
        self.log(crate::session::compaction_line(
            turn,
            r,
            auto,
            self.ledger.summary(),
        ))
        .await;
    }

    /// One model call for a summary focused on `topic`: audited as a
    /// `ModelCall`, priced into the session cost, cancellable.
    async fn focused_summary(
        &mut self,
        plan: &CompactPlan,
        topic: &str,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        // A model call like any other: none once the budget is reached.
        // The structured fold runs instead, through the session's
        // summarizer: a model summarizer checks the budget itself and
        // falls back to a summary without a model.
        if self.over_budget() {
            return Err("budget reached".to_string());
        }
        let body = self.ledger.fold_text(plan);
        // Never one that could pass the limit: its reply is capped to
        // what is left, or it is not sent (the structured fold runs, as
        // above).
        let input = self
            .ledger
            .count_text(FOCUS_INSTRUCTIONS)
            .saturating_add(self.ledger.count_text(topic))
            .saturating_add(self.ledger.count_text(&body))
            .saturating_add(16);
        let max_output = self.afford_request(
            input,
            self.model
                .clamp_output(FOCUS_MAX_OUTPUT.min(DEFAULT_MAX_OUTPUT)),
        )?;
        let req = Request {
            system: vec![SystemBlock {
                text: FOCUS_INSTRUCTIONS.to_string(),
                cache: false,
                tail: false,
            }],
            messages: vec![Message::user_text(format!("Topic: {topic}\n\n{body}"))],
            tools: Vec::new(),
            max_output,
            // A bounded extraction: no reasoning spend on the summary, as
            // for the automatic summarizer.
            effort: None,
            deadline: None,
        };
        let provider = self.provider.clone();
        let started = Instant::now();
        let mut sink = NullSink;
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                // Sent and cut: a row with the request's estimate,
                // unpriced, as a cut turn call gets one.
                let input = govrun_context::TokenCounter::count(&govrun_context::Heuristic, &body)
                    .saturating_add(govrun_context::TokenCounter::count(
                        &govrun_context::Heuristic,
                        FOCUS_INSTRUCTIONS,
                    ));
                let u = Usage { input, ..Default::default() };
                self.audit_model_call(
                    u,
                    Default::default(),
                    started.elapsed().as_millis() as u64,
                    self.ledger.current_turn(),
                )
                .await;
                let (provider, model) = (self.model.provider.clone(), self.model.id.clone());
                self.audit(move |g| g.usage_missing(&provider, &model)).await;
                return Err("cancelled".to_string());
            }
            r = provider.complete(&req, &mut sink) => r.map_err(|e| e.to_string())?,
        };
        let (usage, _) = crate::turn::plausible_usage(response.usage, &self.model);
        let cost = usage.cost(&self.model);
        self.charge(cost.total());
        self.audit_model_call(
            usage,
            cost,
            started.elapsed().as_millis() as u64,
            self.ledger.current_turn(),
        )
        .await;
        let text: Vec<&str> = response
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text(t) if !t.trim().is_empty() => Some(t.trim()),
                _ => None,
            })
            .collect();
        if text.is_empty() {
            return Err("the model returned no text".to_string());
        }
        // The summary enters L2 and the session log: no secrets, bounded.
        let (clean, _) = govrun_tools::secrets::redact(&text.join("\n"));
        Ok(cap_bytes(clean, FOCUS_SUMMARY_MAX_BYTES))
    }

    /// Sets where automatic compaction starts (10..=95 percent of the
    /// window). Returns the previous value.
    pub fn set_soft_cap(&mut self, pct: u8) -> Result<u8, String> {
        self.ledger.set_soft_cap(pct).ok_or_else(|| {
            format!("auto compaction takes {SOFT_CAP_MIN}–{SOFT_CAP_MAX}%, not {pct}%")
        })
    }

    /// Turns automatic compaction on or off for this session. Off, the
    /// hard guard still compacts once near the window.
    pub fn set_auto_compact(&mut self, on: bool) {
        self.cfg.auto_compact = on;
    }

    /// Where seen large results start moving out, in percent of the window.
    pub fn demote_at_pct(&self) -> u8 {
        self.ledger.budget().demote_at_pct
    }

    /// Whether compaction starts by itself at the soft cap.
    pub fn auto_compact_on(&self) -> bool {
        self.cfg.auto_compact
    }

    /// Where automatic compaction starts, in percent of the window.
    pub fn soft_cap(&self) -> u8 {
        self.ledger.budget().soft_cap_pct
    }
}
