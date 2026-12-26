//! `/learn deep`: one scripted model call over the report, audited, the
//! answer redacted and written under `.govrun/` only.

use std::sync::Mutex;

use govrun_core::EventKind;
use govrun_learn::{
    DEEP_PATH, DEEP_SOURCE, Finding, FindingKind, Proposal, Report, deep, deep_within,
};
use govrun_provider::{
    Block, Catalog, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamSink,
    Usage,
};

struct Scripted {
    model: ModelInfo,
    answer: Result<String, ProviderError>,
    seen: Mutex<Vec<Request>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }
    async fn complete(
        &self,
        req: &Request,
        _sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.seen.lock().unwrap().push(req.clone());
        let text = self.answer.clone()?;
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text(text)],
            stop: StopReason::EndTurn,
            usage: Usage {
                input: 1_200,
                output: 300,
                cache_read: 0,
                cache_write: 0,
            },
            model: self.model.id.clone(),
        })
    }
}

fn model() -> ModelInfo {
    Catalog::bundled().get("claude-sonnet-5").unwrap().clone()
}

fn report() -> Report {
    Report {
        findings: vec![Finding {
            kind: FindingKind::WasteByTool,
            title: "src/big.rs read whole 4×".into(),
            evidence: vec!["session a turn 3 · key sk-ant-api03-ZZZZZZZZZZZZZZZZZZZZZZZZZZ".into()],
            saving_tokens: 12_000,
            proposal: Proposal::BriefRule("read src/big.rs with a range".into()),
        }],
        totals: govrun_learn::Totals {
            sessions: 3,
            ..Default::default()
        },
        ..Report::default()
    }
}

#[tokio::test]
async fn deep_summarises_once_audits_and_writes_under_govrun() {
    let ws = tempfile::tempdir().unwrap();
    let secret = format!("sk-ant-api03-{}", "Q".repeat(30));
    let p = Scripted {
        model: model(),
        answer: Ok(format!(
            "1. accept finding 1: range reads save 12k. key {secret}"
        )),
        seen: Mutex::new(Vec::new()),
    };
    let d = deep(ws.path(), &report(), &p, &model()).await.unwrap();
    let sent = p.seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].tools.is_empty());
    let prompt = format!("{:?}", sent[0].messages);
    assert!(prompt.contains("src/big.rs read whole"), "{prompt}");
    assert!(
        !prompt.contains("sk-ant-api03-ZZZZ"),
        "the report reached the model unredacted"
    );
    assert!(d.summary.starts_with("1. accept finding 1"));
    assert!(!d.summary.contains(&secret));
    let file = std::fs::read_to_string(ws.path().join(DEEP_PATH)).unwrap();
    assert!(file.contains("accept finding 1") && !file.contains(&secret));
    assert!(d.path.ends_with(DEEP_PATH));
    assert!(d.cost.total() > 0);
    assert!(matches!(
        &d.events[0],
        EventKind::ModelCall {
            input_tokens: 1_200,
            output_tokens: 300,
            ..
        }
    ));
    assert!(
        matches!(&d.events[1], EventKind::GuideApplied { source, .. } if source == DEEP_SOURCE)
    );
    // Nothing else was written.
    let written: Vec<_> = std::fs::read_dir(ws.path().join(".govrun"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(written, vec!["learn-deep.md".to_string()]);
}

#[tokio::test]
async fn deep_makes_no_call_on_an_empty_report_and_reports_a_failed_call() {
    let ws = tempfile::tempdir().unwrap();
    let p = Scripted {
        model: model(),
        answer: Err(ProviderError::Overloaded),
        seen: Mutex::new(Vec::new()),
    };
    assert!(
        deep(ws.path(), &Report::default(), &p, &model())
            .await
            .is_err()
    );
    assert!(p.seen.lock().unwrap().is_empty());
    let e = deep(ws.path(), &report(), &p, &model()).await.unwrap_err();
    assert!(
        e.message.starts_with("learn deep: the model call failed"),
        "{e}"
    );
    assert!(!ws.path().join(DEEP_PATH).exists());
    // The failed call is still an audit row: a ModelCall with no tokens.
    assert_eq!(e.events.len(), 1, "{:?}", e.events);
    assert!(matches!(
        &e.events[0],
        EventKind::ModelCall {
            input_tokens: 0,
            output_tokens: 0,
            cost_usd,
            ..
        } if *cost_usd == 0.0
    ));
    // The empty-report refusal made no call, so no row.
    let none = deep(ws.path(), &Report::default(), &p, &model())
        .await
        .unwrap_err();
    assert!(none.events.is_empty());
}

#[tokio::test]
async fn deep_is_not_sent_when_it_could_pass_the_budget() {
    let ws = tempfile::tempdir().unwrap();
    let p = Scripted {
        model: model(),
        answer: Ok("never".into()),
        seen: Mutex::new(Vec::new()),
    };
    let e = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        deep_within(ws.path(), &report(), &p, &model(), Some((
            10,
            "budget: the next call could pass $4.00 · stopped before sending it · /budget raises it"
                .to_string(),
        ))),
    )
    .await
    .expect("within 20 s")
    .unwrap_err();
    assert!(p.seen.lock().unwrap().is_empty(), "the call was sent");
    assert_eq!(
        e.message,
        "budget: the next call could pass $4.00 · stopped before sending it · /budget raises it"
    );
    assert!(e.events.is_empty());
    assert_eq!(e.cost_micro_usd, 0);
    assert!(!ws.path().join(DEEP_PATH).exists());
}

#[tokio::test]
async fn deep_reply_is_capped_to_what_is_left() {
    let ws = tempfile::tempdir().unwrap();
    let p = Scripted {
        model: model(),
        answer: Ok("1. accept finding 1".into()),
        seen: Mutex::new(Vec::new()),
    };
    // A few hundred input tokens; a 2k reply at $10/M is $0.02: $0.012
    // left caps it.
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        deep_within(
            ws.path(),
            &report(),
            &p,
            &model(),
            Some((12_000, String::new())),
        ),
    )
    .await
    .expect("within 20 s")
    .unwrap();
    let sent = p.seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].max_output < 2_000 && sent[0].max_output >= 256,
        "{}",
        sent[0].max_output
    );
}
