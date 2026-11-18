//! The numbers the pane shows agree with the audit and the provider: the
//! context reading (measured after a call, estimated before, never down
//! without a compaction), a finished call's bytes, one `interrupted` line,
//! and the running turn's number from its start.

mod common;

use common::*;
use govrun_agent::{NoteKind, SessionLine, StatusLine, StopCause, TURN_STOPPED_BY_YOU};
use govrun_core::EventKind;
use govrun_provider::{Response, Usage};
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

/// `r` with the provider reporting `input` + `cache_read` + `cache_write`.
fn reporting(mut r: Response, input: u32, cache_read: u32, cache_write: u32) -> Response {
    r.usage = Usage {
        input,
        output: 5,
        cache_read,
        cache_write,
    };
    r
}

fn statuses(rig: &Rig) -> Vec<StatusLine> {
    rig.observer
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Status(l) => Some(l),
            _ => None,
        })
        .collect()
}

fn usage_rows(rig: &Rig) -> Vec<u32> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::ContextUsage { used, .. } => Some(used),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn context_is_estimated_before_the_first_call_and_measured_after() {
    let rig = Rig::new(vec![Ok(reporting(text("Hi."), 120, 900, 30))]);
    let mut agent = rig.agent(Setup::default());
    let (before, estimated) = agent.context_used_tokens();
    assert!(estimated);
    assert_eq!(before, u64::from(agent.ledger().request_tokens()));

    agent.run_turn("hello", go()).await.unwrap();
    assert_eq!(agent.context_used_tokens(), (1050, false));
    // The status line and the audit row carry the same number.
    let last = statuses(&rig).pop().unwrap();
    assert_eq!((last.context_tokens, last.context_estimated), (1050, false));
    assert_eq!(usage_rows(&rig).last(), Some(&1050));
    let shown = format!("{} of", govrun_core::tokens_k(1050));
    assert!(agent.context_line().contains(&shown));
}

/// A provider that names its route (Bedrock: region and credential source)
/// has it in the `ModelCall` row's own `route` field; the `provider` field
/// stays the bare name either way.
#[tokio::test]
async fn the_model_call_row_carries_the_provider_s_route() {
    for route in [None, Some("region us-east-1, credentials sso")] {
        let rig = Rig::new(vec![Ok(reporting(text("Hi."), 120, 900, 30))]);
        *rig.provider.route.lock().unwrap() = route.map(str::to_string);
        let mut agent = rig.agent(Setup::default());
        agent.run_turn("hello", go()).await.unwrap();
        let rows: Vec<(String, Option<String>)> = rig
            .audit
            .kinds()
            .into_iter()
            .filter_map(|k| match k {
                EventKind::ModelCall {
                    provider, route, ..
                } => Some((provider, route)),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            vec![("anthropic".to_string(), route.map(str::to_string))]
        );
    }
}

#[tokio::test]
async fn a_failed_call_ends_the_in_flight_estimate_on_the_status_line() {
    let rig = Rig::new(vec![
        Ok(reporting(text("Hi."), 120, 900, 30)),
        Err(govrun_provider::ProviderError::Transport(
            "connection reset".into(),
        )),
    ]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    let r = agent.run_turn("and again", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::ProviderError);
    let lines = statuses(&rig);
    // The call went out as `~N`, then the failure took the measured
    // number back: the same one the `ContextUsage` row records.
    let in_flight = lines
        .iter()
        .rposition(|l| l.context_estimated)
        .expect("an in-flight line");
    let after = lines.last().unwrap();
    assert!(lines.len() > in_flight + 1, "{lines:?}");
    assert_eq!(
        (after.context_tokens, after.context_estimated),
        (1050, false)
    );
    assert_eq!(usage_rows(&rig).last(), Some(&1050));
}

#[tokio::test]
async fn context_never_goes_down_within_a_turn_without_a_compaction() {
    let rig = Rig::new(vec![
        Ok(reporting(tools("", &[read("r1", "a.txt")]), 3_000, 0, 0)),
        // A provider count that went down (another cache split, say).
        Ok(reporting(text("Done."), 2_000, 0, 0)),
    ]);
    rig.file("a.txt", "alpha\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("read a", go()).await.unwrap();

    let measured: Vec<u64> = statuses(&rig)
        .iter()
        .filter(|l| !l.context_estimated)
        .map(|l| l.context_tokens)
        .collect();
    assert_eq!(measured, [3_000, 3_000]);
    assert!(measured.windows(2).all(|w| w[1] >= w[0]));
    assert_eq!(agent.context_used_tokens(), (3_000, false));
    let rows = usage_rows(&rig);
    assert!(
        rows.iter()
            .skip_while(|&&u| u != 3_000)
            .all(|&u| u >= 3_000)
    );
}

#[tokio::test]
async fn context_drops_to_the_estimate_after_compact_now() {
    let script: Vec<_> = (1..=8)
        .map(|t| Ok(reporting(text(&format!("reply {t}")), 90_000, 0, 0)))
        .collect();
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup {
        budget: govrun_context::Budget {
            soft_cap_pct: 95,
            ..govrun_context::Budget::default()
        },
        ..Setup::default()
    });
    for t in 1..=8 {
        let msg = format!("user{t} {}", "q".repeat(4_000));
        agent.run_turn(&msg, go()).await.unwrap();
    }
    assert_eq!(agent.context_used_tokens(), (90_000, false));

    assert!(agent.compact_now().await);
    let (after, estimated) = agent.context_used_tokens();
    assert!(estimated);
    assert!(after < 90_000);
    assert_eq!(after, u64::from(agent.ledger().request_tokens()));
    assert_eq!(usage_rows(&rig).last(), Some(&(after as u32)));
}

#[tokio::test]
async fn a_finished_read_carries_the_bytes_the_audit_records() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "a.txt")])),
        Ok(text("Read it.")),
    ]);
    rig.file("a.txt", "thirty-three bytes of file body\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("read a", go()).await.unwrap();

    let views = rig.observer.finished.lock().unwrap().clone();
    assert_eq!(views.len(), 1);
    let audited: Vec<u64> = rig
        .audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::ToolCall {
                tool,
                bytes_returned,
                ..
            } if tool == "read" => Some(bytes_returned),
            _ => None,
        })
        .collect();
    assert_eq!(audited.len(), 1);
    assert!(audited[0] > 0);
    assert_eq!(views[0].bytes_returned, audited[0]);
}

#[tokio::test]
async fn an_interrupted_turn_says_stopped_by_you_once_and_is_audited() {
    let rig = Rig::new(vec![Ok(reporting(
        tools("", &[read("r1", "a.txt"), read("r2", "b.txt")]),
        120,
        600,
        24,
    ))]);
    rig.file("a.txt", "a\n");
    rig.file("b.txt", "b\n");
    let cancel = go();
    *rig.observer.cancel_on_finish.lock().unwrap() = Some(cancel.clone());
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("read both", cancel).await.unwrap();

    assert_eq!(r.stop, StopCause::Interrupted);
    assert_eq!(r.cut_input_tokens, 0, "the call finished; nothing was cut");
    let lines: Vec<String> = rig
        .observer
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Note(_, t) if t.contains("stopped") || t.contains("interrupted") => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(lines, [TURN_STOPPED_BY_YOU]);
    assert_eq!(rig.observer.notes(NoteKind::Error), ["turn stopped by you"]);
    // The audit gets one `interrupted` row, last, with the turn and the
    // tokens the turn sent (the provider's count for its one call).
    let kinds = rig.audit.kinds();
    assert!(
        matches!(
            kinds.last(),
            Some(EventKind::Interrupted {
                turn: 1,
                tokens_sent_estimate: 744
            })
        ),
        "{kinds:?}"
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| matches!(k, EventKind::Interrupted { .. }))
            .count(),
        1
    );
    // The log keeps the interrupted outcome.
    let ended = agent.session().lines().unwrap();
    assert!(matches!(
        ended.last(),
        Some(SessionLine::End {
            stop: StopCause::Interrupted,
            ..
        })
    ));
}

/// A provider whose call never answers: the turn can only be stopped.
/// A provider whose call never returns; `1` is told when the call starts.
struct Hanging(
    govrun_provider::ModelInfo,
    std::sync::Arc<tokio::sync::Notify>,
);

#[async_trait::async_trait]
impl govrun_provider::Provider for Hanging {
    fn model(&self) -> &govrun_provider::ModelInfo {
        &self.0
    }
    async fn complete(
        &self,
        _req: &govrun_provider::Request,
        _sink: &mut dyn govrun_provider::StreamSink,
    ) -> Result<Response, govrun_provider::ProviderError> {
        self.1.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_call_cut_mid_stream_counts_its_estimate_as_unpriced() {
    let rig = Rig::new(vec![]);
    let mut deps = rig.deps(&Setup::default());
    let model = govrun_provider::Catalog::bundled()
        .get(MODEL)
        .unwrap()
        .clone();
    let in_flight = std::sync::Arc::new(tokio::sync::Notify::new());
    deps.provider = std::sync::Arc::new(Hanging(model, in_flight.clone()));
    let mut agent = govrun_agent::Agent::from_deps(rig.config(), deps).unwrap();
    let cancel = go();
    let stopper = cancel.clone();
    // Stopped once the call is in flight, however slow the machine.
    tokio::spawn(async move {
        in_flight.notified().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        stopper.cancel();
    });
    let r = agent.run_turn("hello there", cancel).await.unwrap();

    assert_eq!(r.stop, StopCause::Interrupted);
    // Nothing came back: no usage, no cost, but the request's estimate.
    assert_eq!((r.usage.input, r.cost.total()), (0, 0));
    let sent = u64::from(agent.ledger().request_tokens());
    assert!(sent > 0);
    assert_eq!(u64::from(r.cut_input_tokens), sent);
    assert_eq!(agent.unpriced_input_tokens(), sent);
    assert_eq!(agent.session_cost(), 0);
    // The context reading counts what went out, as an estimate (`~`).
    assert_eq!(agent.context_used_tokens(), (sent, true));
    let last = statuses(&rig).pop().unwrap();
    assert_eq!((last.context_tokens, last.context_estimated), (sent, true));
    assert_eq!((last.input_tokens, last.cost_micro_usd), (0, 0));
    // The audit: no model call, one `interrupted` row with the estimate.
    let kinds = rig.audit.kinds();
    assert!(
        !kinds
            .iter()
            .any(|k| matches!(k, EventKind::ModelCall { .. }))
    );
    assert!(
        matches!(
            kinds.last(),
            Some(EventKind::Interrupted { turn: 1, tokens_sent_estimate }) if *tokens_sent_estimate == sent
        ),
        "{kinds:?}"
    );
    assert_eq!(rig.observer.notes(NoteKind::Error), [TURN_STOPPED_BY_YOU]);
}

#[tokio::test]
async fn a_call_in_flight_reads_as_its_estimate_on_the_status_line_and_in_the_audit() {
    let rig = Rig::new(vec![]);
    let mut deps = rig.deps(&Setup::default());
    let model = govrun_provider::Catalog::bundled()
        .get(MODEL)
        .unwrap()
        .clone();
    let in_flight = std::sync::Arc::new(tokio::sync::Notify::new());
    deps.provider = std::sync::Arc::new(Hanging(model, in_flight.clone()));
    let mut agent = govrun_agent::Agent::from_deps(rig.config(), deps).unwrap();
    let cancel = go();
    let stopper = cancel.clone();
    // Stopped once the call is in flight, however slow the machine.
    tokio::spawn(async move {
        in_flight.notified().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        stopper.cancel();
    });
    agent.run_turn("hello there", cancel).await.unwrap();
    let sent = u64::from(agent.ledger().request_tokens());

    // While the call hung, the pane's last word was the request's
    // estimate, flagged as one; after the cut it is the same number.
    let lines = statuses(&rig);
    assert!(lines.len() >= 3, "{lines:?}");
    let in_flight = &lines[lines.len() - 2];
    assert_eq!(
        (in_flight.context_tokens, in_flight.context_estimated),
        (sent, true)
    );
    // The audit carries it once, before the `interrupted` row with the
    // same number.
    let kinds = rig.audit.kinds();
    let started: Vec<u64> = kinds
        .iter()
        .filter_map(|k| match k {
            EventKind::ModelCallStarted { tokens_estimate } => Some(*tokens_estimate),
            _ => None,
        })
        .collect();
    assert_eq!(started, [sent]);
    assert!(
        matches!(
            kinds.last(),
            Some(EventKind::Interrupted { tokens_sent_estimate, .. }) if *tokens_sent_estimate == sent
        ),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn every_model_call_is_announced_before_it_is_measured() {
    let rig = Rig::new(vec![
        Ok(reporting(tools("", &[read("r1", "a.txt")]), 3_000, 0, 0)),
        Ok(reporting(text("Done."), 3_400, 0, 0)),
    ]);
    rig.file("a.txt", "alpha\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("read a", go()).await.unwrap();

    let order: Vec<&str> = rig
        .audit
        .kinds()
        .iter()
        .filter_map(|k| match k {
            EventKind::ModelCallStarted { .. } => Some("started"),
            EventKind::ModelCall { .. } => Some("call"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["started", "call", "started", "call"]);
    // The second call's estimate never reads below the first call's
    // measurement, and the measurement replaces it once usage arrives.
    let second = rig
        .audit
        .kinds()
        .iter()
        .filter_map(|k| match k {
            EventKind::ModelCallStarted { tokens_estimate } => Some(*tokens_estimate),
            _ => None,
        })
        .nth(1)
        .unwrap();
    assert!(second >= 3_000, "{second}");
    let last = statuses(&rig).pop().unwrap();
    assert_eq!(
        (last.context_tokens, last.context_estimated),
        (3_400, false)
    );
}

#[tokio::test]
async fn the_running_turn_is_on_the_status_line_before_text_streams() {
    let rig = Rig::new(vec![Ok(text("Streaming."))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hi", go()).await.unwrap();

    let seen = rig.observer.all();
    let first_text = seen
        .iter()
        .position(|s| matches!(s, Seen::Text(_)))
        .unwrap();
    let first_status = seen
        .iter()
        .position(|s| matches!(s, Seen::Status(_)))
        .unwrap();
    assert!(first_status < first_text);
    let lines = statuses(&rig);
    assert!(lines.iter().all(|l| l.turn == 1));
    assert!(lines[0].context_estimated);
    assert_eq!(lines[0].model, MODEL);
}

#[test]
fn old_status_and_view_records_still_read() {
    let line: StatusLine = serde_json::from_str(
        r#"{"turn":2,"model":"m","tool_calls":1,"input_tokens":3,"output_tokens":4,
            "cost_micro_usd":5,"cache_read_tokens":6,"cache_write_tokens":7}"#,
    )
    .unwrap();
    assert_eq!((line.context_tokens, line.context_estimated), (0, false));
    let view: govrun_agent::ToolCallView =
        serde_json::from_str(r#"{"call_id":"c","tool":"read","summary":"a.txt"}"#).unwrap();
    assert_eq!(view.bytes_returned, 0);
}

#[tokio::test]
async fn a_call_without_a_usage_report_says_its_cost_is_unknown() {
    let mut r = text("Hi.");
    r.usage_reported = false;
    let rig = Rig::new(vec![Ok(r)]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    let kinds = rig.audit.kinds();
    assert_eq!(
        kinds
            .iter()
            .filter(|k| matches!(k, EventKind::UsageMissing { .. }))
            .count(),
        1,
        "{kinds:?}"
    );
    let notes = rig.observer.notes(govrun_agent::NoteKind::Hint);
    assert!(
        notes
            .iter()
            .any(|n| n == "cost unknown · the provider sent no usage"),
        "{notes:?}"
    );
    // A reported call writes neither.
    let rig = Rig::new(vec![Ok(reporting(text("Hi."), 120, 0, 0))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    assert!(
        !rig.audit
            .kinds()
            .iter()
            .any(|k| matches!(k, EventKind::UsageMissing { .. }))
    );
}

/// A provider whose first attempt opens a stream that fails before any
/// output (the provider retries it), then answers.
struct FailsOnce(govrun_provider::ModelInfo, std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl govrun_provider::Provider for FailsOnce {
    fn model(&self) -> &govrun_provider::ModelInfo {
        &self.0
    }
    async fn complete(
        &self,
        _req: &govrun_provider::Request,
        sink: &mut dyn govrun_provider::StreamSink,
    ) -> Result<Response, govrun_provider::ProviderError> {
        if !self.1.swap(true, std::sync::atomic::Ordering::SeqCst) {
            sink.attempt_failed();
        }
        Ok(reporting(text("Hi."), 120, 0, 0))
    }
}

#[tokio::test]
async fn a_stream_that_fails_before_output_leaves_an_unpriced_row() {
    let rig = Rig::new(vec![]);
    let mut deps = rig.deps(&Setup::default());
    let model = govrun_provider::Catalog::bundled()
        .get(MODEL)
        .unwrap()
        .clone();
    deps.provider = std::sync::Arc::new(FailsOnce(model, Default::default()));
    let mut agent = govrun_agent::Agent::from_deps(rig.config(), deps).unwrap();
    agent.run_turn("hello", go()).await.unwrap();
    let kinds = rig.audit.kinds();
    // Two calls reach the vendor: the failed attempt (the request's
    // estimate, no cost, usage unknown) and the answered one.
    let calls: Vec<(u64, f64)> = kinds
        .iter()
        .filter_map(|k| match k {
            EventKind::ModelCall {
                input_tokens,
                cost_usd,
                ..
            } => Some((*input_tokens, *cost_usd)),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 2, "{kinds:?}");
    assert!(calls[0].0 > 0 && calls[0].1 == 0.0, "{calls:?}");
    assert_eq!(calls[1].0, 120);
    assert_eq!(
        kinds
            .iter()
            .filter(|k| matches!(k, EventKind::UsageMissing { .. }))
            .count(),
        1,
        "{kinds:?}"
    );
    // The failed attempt's row comes before the answered call's.
    let first_missing = kinds
        .iter()
        .position(|k| matches!(k, EventKind::UsageMissing { .. }))
        .unwrap();
    let last_call = kinds
        .iter()
        .rposition(|k| matches!(k, EventKind::ModelCall { .. }))
        .unwrap();
    assert!(first_missing < last_call, "{kinds:?}");
}
