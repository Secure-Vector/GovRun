//! What the pane is shown of a tool call is secret-redacted: the call's
//! subject (the intent summary, or the raw input when the tool rejects
//! it), the finished summary, and a hook- or policy-supplied reason.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use govrun_agent::{Agent, AskView, NoteKind, StatusLine, ToolCallView, TurnObserver};
use govrun_govern::Mode;
use serde_json::json;
use tokio_util::sync::CancellationToken;

const ANTHROPIC: &str = "sk-ant-api03-QQQQQQQQQQQQQQQQQQQQQQQQQQ";
const AWS: &str = "AKIAQQQQQQQQQQQQQQQQ";

/// Everything the observer was handed, as text.
#[derive(Default)]
struct Views {
    seen: Mutex<Vec<String>>,
    asks: Mutex<Vec<AskView>>,
}

impl Views {
    fn all(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
    fn assert_clean(&self) {
        for line in self.all() {
            assert!(
                !line.contains(ANTHROPIC) && !line.contains(AWS) && !line.contains("QQQQQQQQ"),
                "{line}"
            );
        }
    }
}

impl TurnObserver for Views {
    fn text_delta(&self, _s: &str) {}
    fn tool_started(&self, call: &ToolCallView) {
        self.seen
            .lock()
            .unwrap()
            .push(format!("started {} | {}", call.tool, call.summary));
    }
    fn tool_finished(&self, call: &ToolCallView, outcome_summary: &str, verdict: &str) {
        self.seen.lock().unwrap().push(format!(
            "finished {} | {} | {outcome_summary} | {verdict}",
            call.tool, call.summary
        ));
    }
    fn status(&self, _line: StatusLine) {}
    fn context_line(&self, _line: &str) {}
    fn ask(&self, ask: AskView) {
        self.seen.lock().unwrap().push(format!(
            "ask {} | {} | {} | {}",
            ask.tool,
            ask.summary,
            ask.subject,
            ask.reason.clone().unwrap_or_default()
        ));
        self.asks.lock().unwrap().push(ask);
    }
    fn note(&self, _kind: NoteKind, text: &str) {
        self.seen.lock().unwrap().push(format!("note {text}"));
    }
}

fn agent(rig: &Rig, s: Setup, views: &Arc<Views>) -> Agent {
    let mut cfg = rig.config();
    (s.cfg)(&mut cfg);
    let mut deps = rig.deps(&s);
    deps.observer = views.clone();
    Agent::from_deps(cfg, deps).unwrap()
}

fn fetch(id: &str, url: &str) -> (&'static str, &'static str, serde_json::Value) {
    (leak(id), "fetch", json!({ "url": url }))
}

fn bash(id: &str, command: &str) -> (&'static str, &'static str, serde_json::Value) {
    (leak(id), "bash", json!({ "command": command }))
}

#[tokio::test]
async fn a_fetch_subject_and_its_finished_summary_are_redacted() {
    // Loopback is refused by the fetch tool itself: no network is used.
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[
                fetch("f1", &format!("http://127.0.0.1/a?key={ANTHROPIC}")),
                fetch("f2", &format!("http://127.0.0.1/b?id={AWS}")),
            ],
        )),
        Ok(text("done")),
    ]);
    let views = Arc::new(Views::default());
    let mut agent = agent(&rig, Setup::default(), &views);
    agent
        .run_turn("fetch them", CancellationToken::new())
        .await
        .unwrap();

    let all = views.all();
    let started: Vec<_> = all.iter().filter(|l| l.starts_with("started")).collect();
    let finished: Vec<_> = all.iter().filter(|l| l.starts_with("finished")).collect();
    assert_eq!(started.len(), 2, "{all:?}");
    assert_eq!(finished.len(), 2, "{all:?}");
    assert!(started[0].contains("[redacted:anthropic]"), "{all:?}");
    assert!(started[1].contains("[redacted:aws]"), "{all:?}");
    assert!(finished[0].contains("[redacted:anthropic]"), "{all:?}");
    assert!(finished[1].contains("[redacted:aws]"), "{all:?}");
    views.assert_clean();
}

#[tokio::test]
async fn a_rejected_input_does_not_leak_its_raw_text() {
    // A non-http scheme fails the tool's intent: the pane gets the raw input.
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[fetch("f1", &format!("ftp://example.com/{ANTHROPIC}/{AWS}"))],
        )),
        Ok(text("done")),
    ]);
    let views = Arc::new(Views::default());
    let mut agent = agent(&rig, Setup::default(), &views);
    agent
        .run_turn("fetch it", CancellationToken::new())
        .await
        .unwrap();

    let all = views.all();
    assert!(
        all.iter()
            .any(|l| l.starts_with("started fetch") && l.contains("[redacted:")),
        "{all:?}"
    );
    assert!(
        all.iter()
            .any(|l| l.starts_with("finished fetch") && l.contains("| error")),
        "{all:?}"
    );
    views.assert_clean();
}

#[tokio::test]
async fn a_refusal_reason_is_redacted_before_the_pane() {
    let rig = Rig::new(vec![
        Ok(tools("", &[fetch("f1", "http://127.0.0.1/c")])),
        Ok(text("okay")),
    ]);
    let views = Arc::new(Views::default());
    let s = Setup {
        mode: Mode::Enforce,
        policy: policy(&format!(
            "[tiers]\nrules = [{{ match = {{ tool = \"fetch\" }}, verdict = \"deny\", reason = \"key {AWS} is burned\" }}]\n"
        )),
        ..Setup::default()
    };
    let mut agent = agent(&rig, s, &views);
    agent
        .run_turn("fetch it", CancellationToken::new())
        .await
        .unwrap();

    let all = views.all();
    assert!(
        all.iter().any(|l| l.starts_with("finished fetch")
            && l.contains("key [redacted:aws] is burned")
            && l.ends_with("| blocked")),
        "{all:?}"
    );
    views.assert_clean();
}

#[tokio::test]
async fn an_ask_shows_a_redacted_subject_and_reason() {
    // A fetch carrying a secret is now blocked by the safety floor before
    // any ask, so the secret rides in a local command instead.
    let rig = Rig::new(vec![
        Ok(tools("", &[bash("b1", &format!("echo {ANTHROPIC}"))])),
        Ok(text("okay")),
    ]);
    let views = Arc::new(Views::default());
    let s = Setup {
        mode: Mode::Enforce,
        policy: policy(&format!(
            "[tiers]\nrules = [{{ match = {{ tool = \"bash\" }}, verdict = \"ask\", reason = \"uses {AWS}\" }}]\n"
        )),
        ..Setup::default()
    };
    let mut agent = agent(&rig, s, &views);
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("fetch it", CancellationToken::new()).await;
        (agent, r)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let ask = loop {
        if let Some(a) = views.asks.lock().unwrap().pop() {
            break a;
        }
        assert!(std::time::Instant::now() < deadline, "no ask within 30 s");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(ask.subject.contains("[redacted:anthropic]"), "{ask:?}");
    assert_eq!(ask.reason.as_deref(), Some("uses [redacted:aws]"));
    handle.answer(&ask.ask_id, false);
    let (_agent, r) = turn.await.unwrap();
    r.unwrap();
    views.assert_clean();
}

#[tokio::test]
async fn an_ask_on_bash_carries_the_commands_subject() {
    let rig = Rig::new(vec![Ok(tools("", &[bash("b1", "ls")])), Ok(text("okay"))]);
    let views = Arc::new(Views::default());
    let s = Setup {
        mode: Mode::Enforce,
        policy: policy("[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"ask\" }]\n"),
        ..Setup::default()
    };
    let mut agent = agent(&rig, s, &views);
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("list it", CancellationToken::new()).await;
        (agent, r)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let ask = loop {
        if let Some(a) = views.asks.lock().unwrap().pop() {
            break a;
        }
        assert!(std::time::Instant::now() < deadline, "no ask within 30 s");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(ask.subject, "bash · ls", "{ask:?}");
    handle.answer(&ask.ask_id, false);
    let (_agent, r) = turn.await.unwrap();
    r.unwrap();
    views.assert_clean();
}

#[tokio::test]
async fn an_ask_subject_redacts_a_command_secret() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[bash("b1", &format!("aws configure --key {AWS}"))],
        )),
        Ok(text("okay")),
    ]);
    let views = Arc::new(Views::default());
    let s = Setup {
        mode: Mode::Enforce,
        policy: policy("[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"ask\" }]\n"),
        ..Setup::default()
    };
    let mut agent = agent(&rig, s, &views);
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("list it", CancellationToken::new()).await;
        (agent, r)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let ask = loop {
        if let Some(a) = views.asks.lock().unwrap().pop() {
            break a;
        }
        assert!(std::time::Instant::now() < deadline, "no ask within 30 s");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(ask.subject.contains("[redacted:aws]"), "{ask:?}");
    handle.answer(&ask.ask_id, false);
    let (_agent, r) = turn.await.unwrap();
    r.unwrap();
    views.assert_clean();
}
