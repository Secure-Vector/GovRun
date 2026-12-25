//! `/learn deep`: the offline report, summarised once by the current model
//! into a short, ranked plan. One model call, audited (a `ModelCall` priced
//! like the summariser, and a `GuideApplied { source: "learn:deep" }`),
//! with the report and the answer redacted, and the result written only
//! under `.govrun/`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use govrun_core::EventKind;
use govrun_provider::{
    Block, Cost, Message, ModelInfo, NullSink, Provider, Request, SystemBlock, Usage,
};

use crate::apply::{guard_path, write_atomic};
use crate::input::tokens_of_bytes;
use crate::report::Report;

/// Where the deep summary is written.
pub const DEEP_PATH: &str = ".govrun/learn-deep.md";
/// The audit source of a deep summary.
pub const DEEP_SOURCE: &str = "learn:deep";
/// Output tokens the summary may use.
const DEEP_MAX_OUTPUT: u32 = 2_000;
/// Characters of the answer kept.
const DEEP_MAX_CHARS: usize = 12_000;

const DEEP_INSTRUCTIONS: &str = "You read a report of where a coding agent spent its context tokens in \
one repository, with numbered findings and proposals. Write a short plan: the three changes that \
would save the most tokens per session, in order, each with the finding number, why it helps and \
what to accept. Then one line on anything the report cannot see. Plain text, no preamble.";

/// What a deep summary produced.
#[derive(Debug, Clone)]
pub struct Deep {
    pub summary: String,
    /// `.govrun/learn-deep.md`, absolute.
    pub path: PathBuf,
    pub usage: Usage,
    pub cost: Cost,
    /// For the caller's audit stream: the `ModelCall`, then the
    /// `GuideApplied { source: "learn:deep" }`.
    pub events: Vec<EventKind>,
}

impl Deep {
    /// What the call cost, in micro-dollars.
    pub fn cost_micro_usd(&self) -> u64 {
        self.cost.total()
    }
}

/// A deep summary that did not complete. `events` holds the audit events
/// it still produced: a failed model call is a `ModelCall` row with no
/// tokens and no cost (and its latency); a call that answered but whose
/// answer could not be used keeps its real `ModelCall` row. Empty when no
/// call was made. `cost_micro_usd` is what the call cost (the same
/// figure as its `ModelCall` row): 0 when no call was made or the call
/// failed, the real price when the model answered.
#[derive(Debug, Clone)]
pub struct DeepError {
    /// One line for the user, secret-redacted.
    pub message: String,
    pub events: Vec<EventKind>,
    /// Micro-dollars spent before the summary failed.
    pub cost_micro_usd: u64,
}

impl DeepError {
    fn before_call(message: impl Into<String>) -> DeepError {
        DeepError {
            message: message.into(),
            events: Vec::new(),
            cost_micro_usd: 0,
        }
    }

    /// What the failed summary still cost, in micro-dollars.
    pub fn cost_micro_usd(&self) -> u64 {
        self.cost_micro_usd
    }

    /// Adds [`DeepError::cost_micro_usd`] to a running spend total and
    /// returns the line to show, so a failed summary's spend is not lost.
    pub fn charge(self, total: &AtomicU64) -> String {
        total.fetch_add(self.cost_micro_usd, Ordering::Relaxed);
        self.message
    }
}

impl std::fmt::Display for DeepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DeepError {}

/// The `ModelCall` row of a deep summary's call.
fn model_call(model: &ModelInfo, usage: Usage, cost: Cost, latency_ms: u64) -> EventKind {
    let provider_name = model.provider.clone();
    EventKind::ModelCall {
        cache_read_tokens: u64::from(usage.cache_read),
        cache_write_tokens: u64::from(usage.cache_write),
        provider: provider_name,
        route: None,
        model: model.id.clone(),
        input_tokens: u64::from(usage.input)
            + u64::from(usage.cache_read)
            + u64::from(usage.cache_write),
        output_tokens: u64::from(usage.output),
        cost_usd: cost.total() as f64 / 1_000_000.0,
        latency_ms,
        context_files: vec![DEEP_PATH.to_string()],
    }
}

fn redact(text: &str) -> String {
    govrun_tools::secrets::redact(text).0
}

/// One model call over `report`; the answer is written to
/// `.govrun/learn-deep.md`. An empty report makes no call. Every call is
/// audited: on success the events are in [`Deep::events`], on failure in
/// [`DeepError::events`]; the caller emits them (see [`learn_deep`]).
pub async fn deep(
    workspace: &Path,
    report: &Report,
    provider: &dyn Provider,
    model: &ModelInfo,
) -> Result<Deep, DeepError> {
    deep_within(workspace, report, provider, model, None).await
}

/// [`deep`] under a spend limit: `room` is what may still be spent and
/// the limit that binds (`Agent::budget_room`). A call that could pass it
/// is not sent (the error is the budget note, with no audit row); else
/// its reply is capped to what is left. The estimate is a byte count, so
/// it gets the wider margin of an uncalibrated count.
pub async fn deep_within(
    workspace: &Path,
    report: &Report,
    provider: &dyn Provider,
    model: &ModelInfo,
    room: Option<(u64, u64)>,
) -> Result<Deep, DeepError> {
    if report.is_empty() {
        return Err(DeepError::before_call(
            "learn deep: nothing to summarise yet · /learn finds nothing in this history",
        ));
    }
    let path = guard_path(workspace, DEEP_PATH)
        .map_err(|e| DeepError::before_call(redact(&format!("learn deep: {e}"))))?;
    let body = redact(&report.render_markdown());
    let mut max_output = model.clamp_output(DEEP_MAX_OUTPUT);
    if let Some((left, limit)) = room {
        let input = tokens_of_bytes((DEEP_INSTRUCTIONS.len() + body.len()) as u64);
        match govrun_agent::afford_with_margin(
            model,
            u32::try_from(input).unwrap_or(u32::MAX),
            max_output,
            left,
            govrun_agent::OUTPUT_FLOOR,
            125,
        ) {
            govrun_agent::Afford::Send(n) => max_output = n,
            govrun_agent::Afford::Stop => {
                return Err(DeepError::before_call(format!(
                    "budget: the next call could pass {} · stopped before sending it",
                    govrun_core::savings::usd2(limit)
                )));
            }
        }
    }
    let req = Request {
        system: vec![SystemBlock {
            text: DEEP_INSTRUCTIONS.to_string(),
            cache: false,
            tail: false,
        }],
        messages: vec![Message::user_text(body)],
        tools: Vec::new(),
        max_output,
        effort: None,
        deadline: None,
    };
    let started = std::time::Instant::now();
    let response = match provider.complete(&req, &mut NullSink).await {
        Ok(r) => r,
        Err(e) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            return Err(DeepError {
                message: redact(&format!("learn deep: the model call failed: {e}")),
                events: vec![model_call(
                    model,
                    Usage::default(),
                    Cost::default(),
                    latency_ms,
                )],
                cost_micro_usd: 0,
            });
        }
    };
    let latency_ms = started.elapsed().as_millis() as u64;
    let usage = response.usage;
    let cost = usage.cost(model);
    let call = model_call(model, usage, cost, latency_ms);
    let after_call = |message: String| DeepError {
        message: redact(&message),
        events: vec![call.clone()],
        cost_micro_usd: cost.total(),
    };
    let text: String = response
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut summary = redact(text.trim());
    if summary.is_empty() {
        return Err(after_call("learn deep: the model returned no text".into()));
    }
    if let Some((cut, _)) = summary.char_indices().nth(DEEP_MAX_CHARS) {
        summary.truncate(cut);
    }
    let body = format!("# /learn deep\n\n{summary}\n");
    write_atomic(&path, &body).map_err(|e| after_call(format!("learn deep: {e}")))?;
    let events = vec![
        call,
        EventKind::GuideApplied {
            source: DEEP_SOURCE.to_string(),
            tokens: u32::try_from(tokens_of_bytes(body.len() as u64)).unwrap_or(u32::MAX),
        },
    ];
    Ok(Deep {
        summary,
        path,
        usage,
        cost,
        events,
    })
}

/// `/learn deep` for a running session: [`deep`] over `report` with the
/// agent's workspace, provider and model, then every audit event it
/// produced (success or failure) sent through the agent's gate to its
/// audit sink ([`govrun_agent::Agent::record_events`]). Returns the
/// summary, or the error; both carry the call's cost
/// ([`Deep::cost_micro_usd`], [`DeepError::cost_micro_usd`]) so the
/// caller can add it to the spend on either path.
pub async fn learn_deep(agent: &govrun_agent::Agent, report: &Report) -> Result<Deep, DeepError> {
    let provider = agent.provider();
    let room = agent.budget_room();
    match deep_within(
        agent.workspace(),
        report,
        provider.as_ref(),
        agent.model(),
        room,
    )
    .await
    {
        Ok(d) => {
            agent.record_events(d.events.clone()).await;
            Ok(d)
        }
        Err(e) => {
            agent.record_events(e.events.clone()).await;
            Err(e)
        }
    }
}
