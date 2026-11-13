//! The `ask_user` tool end to end with a scripted provider (no network):
//! the question row, the answer reaching the model, the places no one can
//! answer, `ask-storm`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent};
use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_native::pane::PaneAction;
use govrun_native::{HarnessArgs, ProviderFactory, Setup, Step, run_child_with};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    /// Every tool result the model was shown, in order.
    results: Arc<Mutex<Vec<String>>>,
    /// The system blocks of the first model request, as JSON text.
    system: Arc<Mutex<String>>,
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
        {
            let mut first = self.system.lock().unwrap();
            if first.is_empty() {
                *first = serde_json::to_string(&req.system).unwrap_or_default();
            }
        }
        let mut seen = self.results.lock().unwrap();
        seen.clear();
        for m in &req.messages {
            for b in &m.blocks {
                if let Block::ToolResult { content, .. } = b {
                    seen.push(content.clone());
                }
            }
        }
        drop(seen);
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
        for b in &next.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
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
        blocks: vec![
            Block::Text("Checking.".to_string()),
            Block::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input,
            },
        ],
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    results: Arc<Mutex<Vec<String>>>,
    system: Arc<Mutex<String>>,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    Rig {
        _dir: dir,
        ws,
        audit,
        results: Arc::default(),
        system: Arc::default(),
    }
}

fn factory(r: &Rig, script: Vec<Response>) -> ProviderFactory {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let results = r.results.clone();
    let system = r.system.clone();
    Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
            results: results.clone(),
            system: system.clone(),
        }) as Arc<dyn Provider>)
    })
}

fn setup(r: &Rig, script: Vec<Response>, auto: bool) -> Setup {
    let mut s = Setup::new(
        HarnessArgs {
            cwd: r.ws.clone(),
            auto,
            ..HarnessArgs::default()
        },
        r.audit.clone(),
        factory(r, script),
    );
    s.standalone = true;
    s.version = "0.1.0".to_string();
    s.budget = Some(Default::default());
    s.limit_wait = Some(Default::default());
    s
}

fn key(c: KeyCode) -> Step {
    Step::Key(KeyEvent::from(c))
}

fn ask_input() -> Value {
    json!({"question": "which module?", "options": ["auth", "billing", "search"]})
}

#[test]
fn ask_user_shows_a_question_row_and_the_answer_reaches_the_model() {
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("On it.")];
    let out = run_child_with(
        setup(&r, script, false),
        vec![
            Step::Input("add the flag".into()),
            // The question is on screen and waits.
            key(KeyCode::Char('2')),
        ],
    )
    .unwrap();
    // The inbox keeps it as a question, not as an approval.
    let kept: Vec<String> = out
        .pane
        .resolved
        .iter()
        .map(|x| govrun_native::full::resolved_line(&out.pane, x))
        .collect();
    assert_eq!(
        kept,
        vec!["asked you · \"which module?\" → billing".to_string()],
        "{kept:?}"
    );
    // The next model call saw the pick.
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|c| c.contains("\"answer\":\"billing\"") && c.contains("\"chosen\":1")),
        "{seen:?}"
    );
    // The audit row carries the question and the answer; no approval ask.
    assert!(out.events.iter().any(|e| matches!(&e.kind,
        EventKind::ToolCall { tool, command: Some(c), .. }
            if tool == "ask_user" && c == "asked you · \"which module?\" → billing")));
    assert!(
        !out.events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::Ask { .. }))
    );
}

#[test]
fn options_are_picked_by_number_free_text_by_enter_and_esc_skips_with_the_default() {
    // Free text: typed, then Enter.
    let r = rig();
    let script = vec![
        tool("c1", "ask_user", json!({"question": "name it?"})),
        text("ok"),
    ];
    let mut steps = vec![Step::Input("go".into())];
    steps.extend("api".chars().map(|c| key(KeyCode::Char(c))));
    steps.push(key(KeyCode::Enter));
    run_child_with(setup(&r, script, false), steps).unwrap();
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|c| c.contains("\"answer\":\"api\"") && c.contains("\"chosen\":null")),
        "{seen:?}"
    );

    // Esc with a default: the default, marked skipped.
    let r = rig();
    let mut input = ask_input();
    input["default"] = json!("auth");
    let script = vec![tool("c1", "ask_user", input), text("ok")];
    run_child_with(
        setup(&r, script, false),
        vec![Step::Input("go".into()), key(KeyCode::Esc)],
    )
    .unwrap();
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter().any(|c| c.contains("\"answer\":\"auth\"")
            && c.contains("\"skipped\":true")
            && c.contains("\"chosen\":0")),
        "{seen:?}"
    );

    // Enter alone, no default: skipped, no answer.
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("ok")];
    run_child_with(
        setup(&r, script, false),
        vec![Step::Input("go".into()), key(KeyCode::Enter)],
    )
    .unwrap();
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|c| c.contains("\"answer\":null") && c.contains("\"skipped\":true")),
        "{seen:?}"
    );
}

#[test]
fn headless_queue_child_and_attached_cannot_ask() {
    // A queue run: the same, at once, and the task goes on.
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("ok")];
    let out = govrun_native::run_queue(
        setup(&r, script, false),
        vec!["go".to_string()],
        &|_: &str| {},
    )
    .unwrap();
    assert!(out.all_done);
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|c| c.contains("\"reason\":\"no one to ask\"")),
        "{seen:?}"
    );

    // An attached screen's pick is refused with where picks are made.
    let why = govrun_native::attached_refusal(&PaneAction::Reply {
        ask_id: "q-c1".into(),
        reply: govrun_tools::tools::ask_user::Reply::Pick(0),
    });
    assert_eq!(why.as_deref(), Some("picks are made on the first screen"));
}

#[test]
fn ask_storm_stops_after_three_in_a_row() {
    let r = rig();
    let q = |id: &str| tool(id, "ask_user", json!({"question": format!("{id}?")}));
    let script = vec![q("c1"), q("c2"), q("c3"), text("never reached")];
    let out = run_child_with(
        setup(&r, script, false),
        vec![
            Step::Input("go".into()),
            key(KeyCode::Enter),
            key(KeyCode::Enter),
            key(KeyCode::Enter),
        ],
    )
    .unwrap();
    assert!(
        out.events.iter().any(|e| matches!(&e.kind,
            EventKind::Flag { rule, what, .. }
                if rule == "behaviour:ask-storm"
                    && what.contains("the agent asked three questions in a row · say more and send again"))),
        "{:#?}",
        out.events.iter().map(|e| format!("{:?}", e.kind)).collect::<Vec<_>>()
    );
}

#[test]
fn a_question_reaches_the_screen_when_auto_approve_is_on() {
    // `--auto` answers rule asks only: the person at the screen still
    // sees the model's question, and it waits for them.
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("ok")];
    let out = run_child_with(setup(&r, script, true), vec![Step::Input("go".into())]).unwrap();
    assert!(out.pane.auto_approve);
    assert!(out.pane.ask.is_some());
    let seen = r.results.lock().unwrap().clone();
    assert!(
        !seen.iter().any(|c| c.contains("no one to ask")),
        "{seen:?}"
    );
}

#[test]
fn a_question_is_refused_only_unattended_or_in_a_queue_run() {
    let refused = |r: &Rig| {
        r.results
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("\"reason\":\"no one to ask\""))
    };
    // Unattended (a headless queue): refused at once.
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("ok")];
    govrun_native::run_queue(
        setup(&r, script, false),
        vec!["go".to_string()],
        &|_: &str| {},
    )
    .unwrap();
    assert!(refused(&r));

    // A queue run on the screen: the same.
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("ok")];
    run_child_with(
        setup(&r, script, false),
        vec![
            Step::Input("/queue go".into()),
            Step::Input("/queue start".into()),
        ],
    )
    .unwrap();
    assert!(refused(&r));

    // Neither, auto-approve off: shown and waiting.
    let r = rig();
    let script = vec![tool("c1", "ask_user", ask_input()), text("ok")];
    let out = run_child_with(setup(&r, script, false), vec![Step::Input("go".into())]).unwrap();
    assert!(out.pane.ask.is_some());
    assert!(!refused(&r));
}

#[test]
fn the_first_request_names_the_workspace() {
    let r = rig();
    run_child_with(
        setup(&r, vec![text("Hi.")], false),
        vec![Step::Input("hello".into())],
    )
    .unwrap();
    let sys = r.system.lock().unwrap().clone();
    let note = format!("The workspace is {}.", r.ws.display());
    // The request is JSON: a Windows path's backslashes are escaped there.
    let note = serde_json::to_string(&note).unwrap();
    assert!(sys.contains(note.trim_matches('"')), "{sys}");
}
