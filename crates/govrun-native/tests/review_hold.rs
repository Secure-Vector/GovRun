//! `/decide review on` end to end: the agent clicks through a fake stdio
//! MCP server without asking, the harness holds the click, the agent asks
//! the (fake) decision model, and the click then runs. Scripted LLM, fake
//! decision client, temporary config; nothing reaches the network.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Finish, Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Answer, AnswerKind, Block, DecisionInfo, DecisionModel, DecisionRequest, DecisionResponse,
    ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent, StreamSink,
    Usage,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);
const CLICK: &str = "mcp__playwright__browser_click";

struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        if req.tools.is_empty() {
            return Ok(text(
                r#"{"goal":"g","done":["x"],"in_progress":[],"decisions":[],"files_touched":[],"open_items":[],"verified_commands":[]}"#,
            ));
        }
        self.seen
            .lock()
            .unwrap()
            .push(serde_json::to_string(&req.messages.last()).unwrap());
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("Done."));
        sink.event(StreamEvent::Done(next.usage));
        Ok(next)
    }
}

fn usage() -> Usage {
    Usage {
        input: 120,
        output: 10,
        cache_read: 0,
        cache_write: 0,
    }
}

fn text(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn tool(id: &str, name: &str, input: Value) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
        }],
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

/// Answers every question yes at 0.9.
struct Fake {
    id: String,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl DecisionModel for Fake {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(DecisionResponse {
            model: self.id.clone(),
            served_model: None,
            answers: req
                .questions
                .iter()
                .map(|q| Answer {
                    id: q.id.clone(),
                    kind: AnswerKind::YesNo { probability: 0.9 },
                })
                .collect(),
            input_tokens: Some(10),
            output_tokens: Some(1),
            cost_usd: Some(0.000_03),
            latency_ms: 3,
        })
    }
    fn model(&self) -> &str {
        &self.id
    }
    fn audit_route(&self) -> &'static str {
        "typesafe systemone"
    }
    fn host(&self) -> Option<String> {
        Some("api.typesafe.ai".to_string())
    }
}

fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn lines(h: &Harness) -> Vec<String> {
    h.pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) | Item::Note(_, t) | Item::Muted(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_click_without_asking_is_held_then_runs_after_the_agent_asks() {
    if !have_python() {
        eprintln!("python3 not found: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let server = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_playwright.py");
    let user = dir.path().join("config.toml");
    std::fs::write(
        &user,
        format!(
            "[decision]\nmodel = \"jev-latest\"\ncheckpoint = false\nreview = true\n\n[mcp.playwright]\ncommand = ['python3', '{}']\n",
            server.display()
        ),
    )
    .unwrap();
    let script = Arc::new(Mutex::new(VecDeque::from(vec![
        // A first turn lets the server start and list its tools.
        text("ready"),
        // The agent clicks without asking: held.
        tool("c1", CLICK, json!({"ref": "e7"})),
        // It asks, then clicks again: the click runs.
        tool(
            "d1",
            "decide",
            json!({"question": "is e7 the best move?", "kind": "yes_no", "state": "board: white to move, e7 is open"}),
        ),
        tool("c2", CLICK, json!({"ref": "e7"})),
        text("Played e7."),
    ])));
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let (s, q) = (script.clone(), seen.clone());
    let providers: ProviderFactory = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: s.clone(),
            seen: q.clone(),
        }) as Arc<dyn Provider>)
    });
    let mut setup = Setup::new(
        HarnessArgs {
            cwd: ws.clone(),
            enforce: false,
            auto: true,
            ..HarnessArgs::default()
        },
        audit.clone(),
        providers,
    );
    setup.standalone = true;
    setup.version = "0.1.0".to_string();
    setup.budget = Some(Default::default());
    setup.limit_wait = Some(Default::default());
    setup.idle_limit = Some(None);
    setup.images = Some(Default::default());
    setup.user_config = Some(user);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    setup.decisions = Some(Arc::new(move |info: &DecisionInfo, _var: &str| {
        Ok(Arc::new(Fake {
            id: info.id.clone(),
            calls: c.clone(),
        }) as Arc<dyn DecisionModel>)
    }));
    let mut h = govrun_native::prepare(setup).unwrap();
    assert!(h.decision_routing().review());
    h.act(PaneAction::Submit("hello".into()));
    h.settle(WAIT);
    h.act(PaneAction::Submit("play e7".into()));
    h.settle(WAIT);

    // One click reached the server: the one after the question.
    let log = std::fs::read_to_string(ws.join(".playwright-mcp/clicks.log")).unwrap_or_default();
    assert_eq!(log.lines().count(), 1, "{log:?} {:#?}", lines(&h));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one consultation");
    // The agent was told why, in the held call's result.
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter().any(|m| m.contains(govrun_agent::review::HELD)),
        "{seen:#?}"
    );
    assert!(
        lines(&h)
            .iter()
            .any(|l| l == "review · held browser_click until the decision model was asked"),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(h.pane.decision_review_counts, (1, 1));
    let task = h.task_id;
    let _ = h.finish(Finish::Completed);
    let rows: Vec<String> = audit
        .read_task(task)
        .unwrap()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "decide" => Some(what.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        rows,
        vec!["harness · session · review · held browser_click until the decision model was asked"]
    );
}
