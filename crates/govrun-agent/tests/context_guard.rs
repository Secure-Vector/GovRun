//! The context window is always respected: the hard guard fits every
//! request under `window - reserve` by our estimate, the estimate learns
//! from the provider's counts, a provider "prompt too long" is refitted
//! once, and a resumed session is fitted before its first call.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use govrun_agent::render::estimate;
use govrun_agent::{Agent, NoteKind, SessionLine, StopCause};
use govrun_context::{
    Budget, Entry, EntryKind, Heuristic, Layer, StructuredSummary, Summarizer, TokenCounter,
    reserve_for,
};
use govrun_core::EventKind;
use govrun_provider::{
    AnthropicConfig, AnthropicProvider, Block, Catalog, ModelInfo, Provider, ProviderError,
    Request, Response, StreamEvent, StreamSink, Usage,
};
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn heuristic(req: &Request) -> u32 {
    estimate(req, |s| Heuristic.count(s))
}

/// About `tokens` tokens by the heuristic, tagged so it can be found.
fn blob(tag: &str, tokens: u32) -> String {
    let line = format!("{tag} {}", "y".repeat(69 - tag.len()));
    vec![line; (tokens / 20).max(1) as usize].join("\n")
}

/// A summarizer whose summary is large (about 16k tokens) but bounded,
/// so folding saves little and old turns must also be dropped.
struct Verbose;

impl Summarizer for Verbose {
    fn summarize(&self, _: &[&Entry], _: Option<&StructuredSummary>) -> StructuredSummary {
        StructuredSummary {
            goal: blob("goal", 16_000),
            ..StructuredSummary::default()
        }
    }
}

/// A tool that returns about 6k tokens.
struct Big;

#[async_trait::async_trait]
impl Tool for Big {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: "big".into(),
            description: "returns a large output".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: vec![fence.workspace().to_path_buf()],
            writes: false,
            network: None,
            shape: None,
            summary: "big".into(),
        })
    }
    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let text = blob(&format!("out-{}", call.id), 6_000);
        Ok(ToolOutcome {
            summary: "big output".into(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: std::time::Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

fn all_text(req: &Request) -> String {
    let mut s = String::new();
    for m in &req.messages {
        for b in &m.blocks {
            match b {
                Block::Text(t) => s.push_str(t),
                Block::ToolResult { content, .. } => s.push_str(content),
                Block::ToolUse { input, .. } => s.push_str(&input.to_string()),
                Block::Image(_) => {}
            }
            s.push('\n');
        }
    }
    s
}

fn guard_notes(rig: &Rig) -> Vec<String> {
    rig.observer
        .notes(NoteKind::Compaction)
        .into_iter()
        .filter(|n| n.starts_with("context: ") || n.starts_with("auto · context: "))
        .collect()
}

#[tokio::test]
async fn soft_cap_off_the_hard_guard_alone_keeps_thirty_turns_under_the_window() {
    // 50k plus room for the safety floor's conduct block, which every
    // request's system text carries.
    const WINDOW: u32 = 50_300;
    let mut script = Vec::new();
    for t in 1..=30 {
        script.push(Ok(tools("", &[(leak(&format!("b{t}")), "big", json!({}))])));
        script.push(Ok(text(&blob(&format!("answer{t}"), 500))));
    }
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup {
        budget: Budget {
            soft_cap_pct: 100,
            tool_result_cap: 10_000,
            ..Budget::default()
        },
        cfg: Box::new(|c| c.window_override = Some(WINDOW)),
        tools: vec![Arc::new(Big)],
        summarizer: Some(Arc::new(Verbose)),
        ..Setup::default()
    });
    for t in 1..=30 {
        let r = agent
            .run_turn(&blob(&format!("user{t}"), 1_500), go())
            .await
            .unwrap();
        assert_eq!(r.stop, StopCause::EndTurn, "turn {t}");
    }
    let limit = WINDOW - reserve_for(WINDOW, agent.model().max_output);
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 60);
    for (i, req) in reqs.iter().enumerate() {
        let est = heuristic(req);
        assert!(est <= limit, "request {i}: {est} > {limit}");
        // Streaming cannot overrun: max_tokens fits in what is left.
        assert!(est + req.max_output <= WINDOW, "request {i} max_tokens");
        assert_eq!(req.system[0].text, SYSTEM, "L0 intact in request {i}");
    }
    let notes = guard_notes(&rig);
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("auto · context: compacted") && n.contains("folded")),
        "{notes:?}"
    );
    // The verbose summarizer's 16k goal is trimmed to the summary's budget
    // (a quarter of the soft cap), so folding alone now keeps the run under
    // the window; a drop, when one happens, still reads as before (the drop
    // itself is covered in govrun-context's fit tests).
    for drop in notes
        .iter()
        .filter(|n| n.starts_with("context: dropped turn"))
    {
        assert!(drop.contains("(oldest)") && drop.contains(" → "), "{drop}");
    }
    let last = all_text(reqs.last().unwrap());
    assert!(last.contains("user1 "), "first user message lost");
    for t in 27..=30 {
        assert!(last.contains(&format!("user{t} ")), "turn {t} lost");
    }
    // Every fit action is a ContextUsage row, and the drops are counted
    // with the compactions.
    let usage: Vec<(u32, u32)> = rig
        .audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::ContextUsage {
                used, compactions, ..
            } => Some((used, compactions)),
            _ => None,
        })
        .collect();
    assert!(usage.len() >= 60 + notes.len());
    assert!(usage.last().unwrap().1 >= agent.drops());
}

#[tokio::test]
async fn the_reported_usage_the_context_line_and_the_request_agree() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello there", go()).await.unwrap();
    let sent = heuristic(&rig.provider.requests()[0]);
    let used = rig
        .audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::ContextUsage { used, .. } => Some(used),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert_eq!(used, sent);
    let line = rig
        .observer
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Context(l) => Some(l),
            _ => None,
        })
        .next_back()
        .unwrap();
    let shown = if sent < 500 { 0 } else { (sent + 500) / 1000 };
    assert!(line.contains(&format!(" · {shown}k of ")), "{line}");
}

/// Reports 1.4x the plain heuristic count of every request.
struct Scaled {
    model: ModelInfo,
    requests: Mutex<Vec<Request>>,
}

#[async_trait::async_trait]
impl Provider for Scaled {
    fn model(&self) -> &ModelInfo {
        &self.model
    }
    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.requests.lock().unwrap().push(req.clone());
        let input = (f64::from(heuristic(req)) * 1.4) as u32;
        let usage = Usage {
            input,
            output: 3,
            cache_read: 0,
            cache_write: 0,
        };
        sink.event(StreamEvent::TextDelta("fine".into()));
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage,
            ..text("fine")
        })
    }
}

#[tokio::test]
async fn the_estimate_ratio_converges_toward_the_providers_count_and_survives_resume() {
    let rig = Rig::new(Vec::new());
    let mut deps = rig.deps(&Setup::default());
    deps.provider = Arc::new(Scaled {
        model: Catalog::bundled().get(MODEL).unwrap().clone(),
        requests: Mutex::new(Vec::new()),
    });
    let mut agent = Agent::from_deps(rig.config(), deps).unwrap();
    let mut ratios = vec![agent.estimate_ratio()];
    for t in 1..=3 {
        agent
            .run_turn(&blob(&format!("q{t}"), 400), go())
            .await
            .unwrap();
        ratios.push(agent.estimate_ratio());
    }
    assert!(ratios.windows(2).all(|w| w[1] > w[0]), "{ratios:?}");
    let last = *ratios.last().unwrap();
    assert!((last - 1.2628).abs() < 0.02, "{ratios:?}");
    let logged: Vec<f64> = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Calibration { ratio, .. } => Some(ratio),
            _ => None,
        })
        .collect();
    assert_eq!(logged.len(), 3);
    let resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        agent.session().path(),
    )
    .await
    .unwrap();
    assert!((resumed.estimate_ratio() - last).abs() < 1e-9);
}

#[tokio::test]
async fn a_resumed_session_on_a_smaller_window_is_fitted_before_its_first_call() {
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(200_000)),
        ..Setup::default()
    });
    for t in 1..=12 {
        agent
            .run_turn(&blob(&format!("u{t}"), 3_000), go())
            .await
            .unwrap();
    }
    assert!(guard_notes(&rig).is_empty(), "200k needs no fitting");
    let before = rig.provider.requests().len();
    let mut resumed = Agent::resume_rebuild(
        {
            let mut c = rig.config();
            c.window_override = Some(32_000);
            c
        },
        // Soft cap off: the hard guard alone does the fitting.
        rig.deps(&Setup {
            budget: Budget {
                soft_cap_pct: 100,
                ..Budget::default()
            },
            ..Setup::default()
        }),
        agent.session().path(),
    )
    .await
    .unwrap();
    resumed.run_turn("carry on", go()).await.unwrap();
    let first = &rig.provider.requests()[before];
    let limit = 32_000 - reserve_for(32_000, resumed.model().max_output);
    assert!(heuristic(first) <= limit, "{} > {limit}", heuristic(first));
    // At 100% the soft cap is the window itself, so the resumed ledger
    // (over 32k) is compacted by it first; the guard does the rest.
    let notes = rig.observer.notes(NoteKind::Compaction);
    assert!(notes.iter().any(|n| n.contains("compacted")), "{notes:?}");
}

#[tokio::test]
async fn brief_and_guides_over_the_window_end_the_turn_with_a_note_not_a_provider_error() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut deps = rig.deps(&Setup::default());
    deps.ledger.push(
        Layer::StablePrefix,
        EntryKind::Brief,
        blob("brief", 12_000),
        None,
    );
    let mut cfg = rig.config();
    cfg.window_override = Some(4_000);
    let mut agent = Agent::from_deps(cfg, deps).unwrap();
    let r = agent.run_turn("hi", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::ContextWindow);
    assert!(rig.provider.requests().is_empty());
    let errs = rig.observer.notes(NoteKind::Error);
    assert!(
        errs.iter().any(|n| n
            .starts_with("this model's window (4k) is too small for the brief and guides")
            && n.ends_with("pick a larger model with /model")),
        "{errs:?}"
    );
}

const SSE_TEXT: &str = "event: message_start
data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":900,\"output_tokens\":1}}}

event: content_block_start
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}

event: content_block_delta
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Done after the refit.\"}}

event: content_block_stop
data: {\"type\":\"content_block_stop\",\"index\":0}

event: message_delta
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":6}}

event: message_stop
data: {\"type\":\"message_stop\"}

";

fn too_long() -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "prompt is too long: 41000 tokens > 40000 maximum"
        }
    }))
}

async fn anthropic_rig(server: &MockServer) -> (Rig, Agent) {
    let rig = Rig::new(Vec::new());
    // Soft cap off, so only the guard and the refit shrink the request.
    let mut deps = rig.deps(&Setup {
        budget: Budget {
            soft_cap_pct: 100,
            ..Budget::default()
        },
        ..Setup::default()
    });
    let model = Catalog::bundled().get(MODEL).unwrap().clone();
    let cfg = AnthropicConfig::new("sk-ant-test-0000").with_base_url(server.uri());
    deps.provider = Arc::new(AnthropicProvider::new(cfg, model).unwrap());
    let mut cfg = rig.config();
    cfg.window_override = Some(40_000);
    let agent = Agent::from_deps(cfg, deps).unwrap();
    (rig, agent)
}

#[tokio::test]
async fn a_provider_prompt_too_long_is_refitted_at_80_percent_and_retried_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(too_long())
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(SSE_TEXT),
        )
        .with_priority(2)
        .mount(&server)
        .await;
    let (rig, mut agent) = anthropic_rig(&server).await;
    // Fits our estimate at 40k (limit 30k) but not at 80% (limit 24k).
    let r = agent.run_turn(&blob("paste", 26_000), go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1].body.len() < sent[0].body.len() / 2,
        "the retry was not refitted"
    );
    let notes = rig.observer.notes(NoteKind::Compaction);
    assert!(
        notes.iter().any(|n| n.contains("prompt is too long")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("auto · context: compacted") && n.contains("1 spilled")),
        "{notes:?}"
    );
    assert!(
        rig.audit
            .kinds()
            .iter()
            .filter(|k| matches!(k, EventKind::ContextUsage { .. }))
            .count()
            >= 3
    );
}

#[tokio::test]
async fn a_second_prompt_too_long_ends_the_turn_with_the_note() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(too_long())
        .mount(&server)
        .await;
    let (rig, mut agent) = anthropic_rig(&server).await;
    let r = agent.run_turn(&blob("paste", 26_000), go()).await.unwrap();
    assert_eq!(r.stop, StopCause::ContextWindow);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    let errs = rig.observer.notes(NoteKind::Error);
    assert!(
        errs.iter()
            .any(|n| n.contains("still says the prompt is too long")),
        "{errs:?}"
    );
}

#[tokio::test]
async fn a_request_with_no_room_for_a_reply_is_not_sent() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(4_096)),
        ..Setup::default()
    });
    // One message (under the spill size) that fills the window with the
    // tool schemas: nothing older can be shed.
    let r = agent.run_turn(&blob("paste", 3_000), go()).await.unwrap();
    assert_eq!(r.stop, StopCause::ContextWindow);
    assert!(
        rig.provider.requests().is_empty(),
        "the provider was called"
    );
    let errs = rig.observer.notes(NoteKind::Error);
    assert!(
        errs.iter().any(|n| n
            == "this model's window (4k) leaves no room for a reply · pick a larger model with /model"),
        "{errs:?}"
    );
}
