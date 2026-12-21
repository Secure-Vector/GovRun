//! `/decide` for the user, the `decide` tool for the agent and
//! the turn-end checkpoint, on a prepared harness with a scripted LLM and a
//! fake decision client. The user's config is a temporary file; nothing
//! reaches the network.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Answer, AnswerKind, Block, DecisionInfo, DecisionModel, DecisionRequest, DecisionResponse,
    ModelInfo, Provider, ProviderError, QuestionKind, Request, Response, State, StopReason,
    StreamEvent, StreamSink, Usage,
};
use serde_json::{Value, json};

const LLM: &str = "claude-haiku-4-5";
const WAIT: Duration = Duration::from_secs(10);
const USER_MODEL: &str = "[decision]\nmodel = \"jev-latest\"\n";
const SECRET: &str = "AKIAABCDEFGHIJKLMNOP";
const DECISION_HOST: &str = "api.typesafe.ai";

/// What the scripted LLM saw: per call, the tool names offered and the
/// whole request as text.
#[derive(Default)]
struct Seen {
    tools: Vec<Vec<String>>,
    text: Vec<String>,
    /// Per call, the system blocks' text.
    system: Vec<Vec<String>>,
}

/// An LLM that, when `tool_input` is set, calls `decide` with it on the
/// first call of each turn, then ends the turn with `Done.`.
struct Scripted {
    info: ModelInfo,
    seen: Arc<Mutex<Seen>>,
    tool_input: Arc<Mutex<Option<Value>>>,
    /// How many `decide` calls the first call of a turn makes (1 unless a
    /// test says otherwise).
    repeat: Arc<AtomicUsize>,
    /// Other tool calls made beside them, after them.
    extra: Arc<Mutex<Vec<(String, Value)>>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.info
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        {
            let mut s = self.seen.lock().unwrap();
            s.tools
                .push(req.tools.iter().map(|t| t.name.clone()).collect());
            s.text.push(serde_json::to_string(&req.messages).unwrap());
            s.system
                .push(req.system.iter().map(|b| b.text.clone()).collect());
        }
        let usage = Usage {
            input: 100,
            output: 5,
            cache_read: 0,
            cache_write: 0,
        };
        // The last message holds a tool result: the turn ends.
        let after_tool = req.messages.last().is_some_and(|m| {
            m.blocks
                .iter()
                .any(|b| matches!(b, Block::ToolResult { .. }))
        });
        let call = self.tool_input.lock().unwrap().clone();
        if let (Some(input), false) = (call, after_tool) {
            sink.event(StreamEvent::Done(usage));
            let n = self.repeat.load(Ordering::SeqCst);
            // Several calls: each its own question, so none repeats.
            let mut blocks: Vec<Block> = (1..=n)
                .map(|i| {
                    let mut input = input.clone();
                    if n > 1
                        && let Some(q) = input.get("question").and_then(|q| q.as_str())
                    {
                        input["question"] = json!(format!("{q} ({i})"));
                    }
                    Block::ToolUse {
                        id: format!("c{i}"),
                        name: "decide".into(),
                        input,
                    }
                })
                .collect();
            for (i, (name, input)) in self.extra.lock().unwrap().iter().enumerate() {
                blocks.push(Block::ToolUse {
                    id: format!("x{i}"),
                    name: name.clone(),
                    input: input.clone(),
                });
            }
            return Ok(Response {
                usage_reported: true,
                blocks,
                stop: StopReason::ToolUse,
                usage,
                model: self.info.id.clone(),
            });
        }
        sink.event(StreamEvent::TextDelta("Done.".into()));
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("Done.".into())],
            stop: StopReason::EndTurn,
            usage,
            model: self.info.id.clone(),
        })
    }
}

/// A decision client: a choice gets its first option at 0.91, a yes or no
/// 0.93, a score its third level at 0.71; `refuse` refuses everything. It
/// keeps every request.
struct Fake {
    id: String,
    calls: Arc<AtomicUsize>,
    reqs: Arc<Mutex<Vec<DecisionRequest>>>,
    refuse: Arc<std::sync::atomic::AtomicBool>,
    /// Answer every call with this error instead.
    fail: Arc<Mutex<Option<ProviderError>>>,
}

#[async_trait::async_trait]
impl DecisionModel for Fake {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.reqs.lock().unwrap().push(req.clone());
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        let refuse = self.refuse.load(Ordering::SeqCst);
        let answers = req
            .questions
            .iter()
            .map(|q| Answer {
                id: q.id.clone(),
                kind: if refuse {
                    AnswerKind::Refusal
                } else {
                    match &q.kind {
                        QuestionKind::Choice { options } => AnswerKind::Choice {
                            choice: options[0].0.clone(),
                            probabilities: options
                                .iter()
                                .enumerate()
                                .map(|(i, (o, _))| (o.clone(), if i == 0 { 0.91 } else { 0.09 }))
                                .collect(),
                            confidence: Some(0.91),
                        },
                        QuestionKind::YesNo => AnswerKind::YesNo { probability: 0.93 },
                        QuestionKind::Score { levels } => AnswerKind::Score {
                            score: 2.0,
                            index: 2,
                            level: levels[2.min(levels.len() - 1)].clone(),
                            probabilities: Vec::new(),
                            confidence: Some(0.71),
                        },
                    }
                },
            })
            .collect();
        Ok(DecisionResponse {
            model: self.id.clone(),
            served_model: None,
            answers,
            input_tokens: Some(100),
            output_tokens: Some(2),
            cost_usd: Some(0.000_042),
            latency_ms: 240,
        })
    }

    fn model(&self) -> &str {
        &self.id
    }

    fn audit_route(&self) -> &'static str {
        "typesafe systemone"
    }

    fn host(&self) -> Option<String> {
        Some(DECISION_HOST.to_string())
    }
}

struct Rig {
    dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    calls: Arc<AtomicUsize>,
    reqs: Arc<Mutex<Vec<DecisionRequest>>>,
    refuse: Arc<std::sync::atomic::AtomicBool>,
    fail: Arc<Mutex<Option<ProviderError>>>,
    seen: Arc<Mutex<Seen>>,
    tool_input: Arc<Mutex<Option<Value>>>,
    repeat: Arc<AtomicUsize>,
    extra: Arc<Mutex<Vec<(String, Value)>>>,
}

fn harness(policy: Option<&str>, user_text: &str, enforce: bool) -> (Harness, Rig) {
    harness_as(policy, user_text, enforce, false)
}

/// [`harness`]; `standalone` is a session of its own (`/clear` runs).
fn harness_as(
    policy: Option<&str>,
    user_text: &str,
    enforce: bool,
    standalone: bool,
) -> (Harness, Rig) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    let ws = ws.canonicalize().unwrap();
    if let Some(p) = policy {
        std::fs::write(ws.join(".govrun/policy.toml"), p).unwrap();
    }
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let user = dir.path().join("config.toml");
    std::fs::write(&user, user_text).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let reqs = Arc::new(Mutex::new(Vec::new()));
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Seen::default()));
    let tool_input = Arc::new(Mutex::new(None));
    let fail: Arc<Mutex<Option<ProviderError>>> = Arc::new(Mutex::new(None));
    let (c, r, f, fl) = (calls.clone(), reqs.clone(), refuse.clone(), fail.clone());
    let (s, t) = (seen.clone(), tool_input.clone());
    let repeat = Arc::new(AtomicUsize::new(1));
    let extra: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let (rp, ex) = (repeat.clone(), extra.clone());
    let providers: ProviderFactory = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            info: info.clone(),
            seen: s.clone(),
            tool_input: t.clone(),
            repeat: rp.clone(),
            extra: ex.clone(),
        }) as Arc<dyn Provider>)
    });
    let setup = Setup {
        args: HarnessArgs {
            cwd: ws.clone(),
            model: Some(LLM.into()),
            enforce,
            ..HarnessArgs::default()
        },
        audit: audit.clone(),
        providers,
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone,
        color: false,
        mascot: false,
        animate: false,
        launcher: false,
        version: "0.1.0".to_string(),
        sink: None,
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        opening_note: None,
        grow: None,
        budget: Some(Default::default()),
        limit_wait: Some(Default::default()),
        idle_limit: Some(None),
        remote: None,
        remote_channel: None,
        decisions: Some(Arc::new(move |info: &DecisionInfo, _var: &str| {
            Ok(Arc::new(Fake {
                id: info.id.clone(),
                calls: c.clone(),
                reqs: r.clone(),
                refuse: f.clone(),
                fail: fl.clone(),
            }) as Arc<dyn DecisionModel>)
        })),
        user_config: Some(user),
        images: Some(Default::default()),
        notifier: None,
    };
    let h = govrun_native::prepare(setup).unwrap();
    (
        h,
        Rig {
            dir,
            ws,
            audit,
            calls,
            reqs,
            refuse,
            fail,
            seen,
            tool_input,
            repeat,
            extra,
        },
    )
}

/// The transcript's lines, info and notes alike.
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

fn has(h: &Harness, needle: &str) -> bool {
    lines(h).iter().any(|l| l.contains(needle))
}

fn slash(h: &mut Harness, cmd: &str) {
    h.act(PaneAction::Slash(cmd.into()));
    h.settle(WAIT);
}

fn turn(h: &mut Harness, text: &str) {
    h.submit(text);
    h.settle(WAIT);
}

/// The audit's `Decision` rows of the session: purpose and question ids.
fn decisions(h: Harness, r: &Rig) -> Vec<(String, Vec<String>)> {
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    r.audit
        .read_task(task)
        .unwrap()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Decision {
                purpose,
                question_ids,
                ..
            } => Some((purpose.clone(), question_ids.clone())),
            _ => None,
        })
        .collect()
}

fn state_text(req: &DecisionRequest) -> String {
    match &req.state {
        State::Text(t) => t.clone(),
        other => format!("{other:?}"),
    }
}

#[test]
fn slash_decide_runs_off_thread_and_writes_the_decided_line_and_the_audit_row() {
    let (mut h, r) = harness(None, USER_MODEL, false);
    assert_eq!(h.decision_id(), Some("jev-latest"));
    h.act(PaneAction::Slash(
        "/decide which module owns this? | auth, billing, api".into(),
    ));
    // Off the UI thread: the harness waits on it, the pane is not blocked.
    h.settle(WAIT);
    assert!(
        has(
            &h,
            "decided: which module owns this → auth (0.91) · jev · 240 ms · $0.0000"
        ),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
    let line = govrun_native::cost_decisions_line(&h.pane).unwrap();
    assert!(line.ends_with("· 1 by you"), "{line}");
    // Yes or no, and a score with its place among the levels.
    slash(&mut h, "/decide is this safe to merge? | yes/no");
    assert!(has(&h, "→ yes (0.93)"), "{:#?}", lines(&h));
    slash(
        &mut h,
        "/decide how risky? | none, low .. medium, high, severe",
    );
    assert!(has(&h, "→ medium (3 of 5, 0.71)"), "{:#?}", lines(&h));
    // `@file`: the file's text is the state, scrubbed of secrets.
    std::fs::write(r.ws.join("notes.txt"), format!("key {SECRET} here")).unwrap();
    slash(
        &mut h,
        "/decide does this hold a key? | yes/no @file notes.txt",
    );
    let last = r.reqs.lock().unwrap().last().cloned().unwrap();
    let st = state_text(&last);
    assert!(st.contains("key ") && !st.contains(SECRET), "{st}");
    // A file outside the start folder is refused before any call.
    slash(&mut h, "/decide x | yes/no @file ../config.toml");
    assert!(has(&h, "inside the start folder"));
    assert_eq!(r.calls.load(Ordering::SeqCst), 4);
    let rows = decisions(h, &r);
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .all(|(p, q)| p == "user" && q == &vec!["decide".to_string()])
    );
    drop(r.dir);
}

#[test]
fn the_decided_line_reaches_the_next_turns_context() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    slash(&mut h, "/decide which module owns this? | auth, billing");
    assert!(has(&h, "decided: which module owns this → auth"));
    turn(&mut h, "fix the bug");
    let seen = r.seen.lock().unwrap();
    let first = seen.text.first().expect("one model call");
    assert!(
        first.contains("decided: which module owns this → auth (0.91)"),
        "{first}"
    );
    // Once: a later turn's request carries it as history, not as a new note.
    drop(seen);
    drop(h);
}

#[test]
fn decide_with_no_model_says_so_and_makes_no_call() {
    let (mut h, r) = harness(None, "", false);
    assert_eq!(h.decision_id(), None);
    slash(&mut h, "/decide which module? | auth, billing");
    assert!(has(&h, "no decision model: /decide model picks one"));
    assert_eq!(r.calls.load(Ordering::SeqCst), 0);
    // A line the parser cannot read says how to write it.
    slash(&mut h, "/decide which module?");
    assert!(has(&h, "/decide <question> |"));
    turn(&mut h, "hello");
    assert_eq!(r.calls.load(Ordering::SeqCst), 0, "no checkpoint either");
    let seen = r.seen.lock().unwrap();
    assert!(!seen.tools[0].iter().any(|t| t == "decide"));
}

#[test]
fn the_decide_tool_is_offered_only_with_a_model_and_returns_typed_json() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    *r.tool_input.lock().unwrap() = Some(json!({
        "question": "which file is the entry point?",
        "kind": "choice",
        "options": ["main.rs", "lib.rs"],
        "state": "two files",
    }));
    turn(&mut h, "find the entry point");
    {
        let seen = r.seen.lock().unwrap();
        assert!(seen.tools[0].iter().any(|t| t == "decide"));
        let result = &seen.text[1];
        assert!(
            result.contains(r#"\"answer\":\"main.rs\""#) && result.contains("confidence"),
            "{result}"
        );
        assert!(result.contains("probabilities"), "{result}");
    }
    assert!(
        has(
            &h,
            "decided: which file is the entry point → main.rs (0.91) · jev"
        ),
        "{:#?}",
        lines(&h)
    );
    // Off: the tool is not offered on the next turn.
    slash(&mut h, "/decide off");
    *r.tool_input.lock().unwrap() = None;
    turn(&mut h, "again");
    let seen = r.seen.lock().unwrap();
    assert!(!seen.tools.last().unwrap().iter().any(|t| t == "decide"));
}

#[test]
fn the_decide_tool_is_governed_scrubbed_and_audited_with_purpose_agent() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    *r.tool_input.lock().unwrap() = Some(json!({
        "question": "is this a key?",
        "kind": "yes_no",
        "state": format!("value {SECRET}"),
    }));
    turn(&mut h, "check it");
    let req = r.reqs.lock().unwrap().last().cloned().unwrap();
    let st = state_text(&req);
    assert!(!st.contains(SECRET) && st.contains("[redacted"), "{st}");
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    let evs = r.audit.read_task(task).unwrap();
    assert!(evs.iter().any(|e| matches!(&e.kind,
        EventKind::ToolCallStarted { tool, .. } if tool == "decide")));
    assert!(evs.iter().any(|e| matches!(&e.kind,
        EventKind::Decision { purpose, .. } if purpose == "agent")));
    // A rule that denies the tool, enforced: no call is made.
    let deny = "[[tiers.rules]]\nmatch = { tool = \"decide\" }\nverdict = \"deny\"\nreason = \"no decisions\"\n";
    let (mut h2, r2) = harness(
        Some(deny),
        &format!("{USER_MODEL}checkpoint = false\n"),
        true,
    );
    *r2.tool_input.lock().unwrap() = Some(json!({"question": "q", "kind": "yes_no"}));
    turn(&mut h2, "check it");
    assert_eq!(r2.calls.load(Ordering::SeqCst), 0);
    drop(h2);
    drop(r.dir);
}

#[test]
fn a_refusal_returns_null_and_no_panic() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    r.refuse.store(true, Ordering::SeqCst);
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "decided: which → no answer"), "{:#?}", lines(&h));
    *r.tool_input.lock().unwrap() = Some(
        json!({"question": "q?", "kind": "yes_no", "state": "the change touches only the README file"}),
    );
    turn(&mut h, "go");
    let seen = r.seen.lock().unwrap();
    let result = seen.text.last().unwrap();
    assert!(
        result.contains(r#"{\"answer\":null,\"reason\":\"refusal\"}"#),
        "{result}"
    );
}

#[test]
fn the_turn_end_checkpoint_shows_a_score_and_takes_no_action() {
    let (mut h, r) = harness(None, USER_MODEL, false);
    turn(&mut h, "write the parser");
    assert!(
        has(
            &h,
            "checkpoint: done against the task → mostly (0.71) · jev"
        ),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
    let req = r.reqs.lock().unwrap()[0].clone();
    let st = state_text(&req);
    assert!(st.contains("task: write the parser") && st.contains("files changed this turn"));
    assert!(h.pane.decisions.iter().any(|d| d.purpose == "checkpoint"));
    // Shown only: the session is ready, nothing was asked or answered.
    assert!(!h.pane.running && h.pane.ask.is_none());
    let rows = decisions(h, &r);
    assert_eq!(rows, vec![("checkpoint".into(), vec!["checkpoint".into()])]);
}

#[test]
fn checkpoint_off_in_user_config_makes_no_call() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    turn(&mut h, "write the parser");
    assert_eq!(r.calls.load(Ordering::SeqCst), 0);
    assert!(!has(&h, "checkpoint:"));
}

#[test]
fn a_repository_named_model_is_not_called_by_decide_until_confirmed() {
    let (mut h, r) = harness(Some(USER_MODEL), "", false);
    assert!(h.decision_routing().unconfirmed());
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "waits for /decide confirm"));
    *r.tool_input.lock().unwrap() = Some(json!({"question": "q", "kind": "yes_no"}));
    turn(&mut h, "go");
    assert_eq!(
        r.calls.load(Ordering::SeqCst),
        0,
        "no decide, tool or checkpoint"
    );
    assert!(
        !r.seen.lock().unwrap().tools[0]
            .iter()
            .any(|t| t == "decide")
    );
    slash(&mut h, "/decide confirm");
    *r.tool_input.lock().unwrap() = None;
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "decided: which → a (0.91)"));
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
}

fn key(h: &mut Harness, code: crossterm::event::KeyCode) {
    let a = h.pane.on_key(crossterm::event::KeyEvent::new(
        code,
        crossterm::event::KeyModifiers::NONE,
    ));
    h.act(a);
    h.settle(WAIT);
}

fn type_text(h: &mut Harness, text: &str) {
    for c in text.chars() {
        key(h, crossterm::event::KeyCode::Char(c));
    }
}

fn refused_401() -> ProviderError {
    ProviderError::Refused {
        status: 401,
        message: "invalid key".into(),
    }
}

#[test]
fn decision_tool_off_in_user_config_withholds_the_tool_and_keeps_slash_decide() {
    let (mut h, r) = harness(
        None,
        &format!("{USER_MODEL}checkpoint = false\ntool = false\n"),
        false,
    );
    turn(&mut h, "hello");
    assert!(
        !r.seen.lock().unwrap().tools[0]
            .iter()
            .any(|t| t == "decide")
    );
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "decided: which → a (0.91)"), "{:#?}", lines(&h));
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
    // A repository cannot turn it off: only the user config is read.
    assert!(govrun_native::setup::decision_tool(Some(
        "[model]\nmodel = \"x\"\n"
    )));
}

#[test]
fn slash_decide_alone_opens_the_card_and_enter_runs_the_question() {
    use crossterm::event::KeyCode;
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    slash(&mut h, "/decide");
    assert!(h.pane.decide_card.is_some());
    type_text(&mut h, "which module owns this?");
    key(&mut h, KeyCode::Down);
    key(&mut h, KeyCode::Right); // yes/no
    key(&mut h, KeyCode::Right); // score
    key(&mut h, KeyCode::Down);
    type_text(&mut h, "low, medium, high");
    key(&mut h, KeyCode::Enter);
    assert!(h.pane.decide_card.is_none());
    assert!(
        has(&h, "decided: which module owns this → high (3 of 3, 0.71)"),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
    // Esc closes it, nothing asked.
    slash(&mut h, "/decide");
    key(&mut h, KeyCode::Esc);
    assert!(h.pane.decide_card.is_none());
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_decide_card_row_one_shows_the_model_and_enter_opens_the_list() {
    use crossterm::event::KeyCode;
    let (mut h, r) = harness(None, "", false);
    // The one-line form says so and makes no call.
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "no decision model: /decide model picks one"));
    // `/decide` alone: the card, row 1 the model line, the cursor on it.
    slash(&mut h, "/decide");
    let row_one = |h: &Harness| {
        h.pane
            .decide_card
            .as_ref()
            .expect("the card")
            .lines()
            .into_iter()
            .find_map(|l| match l {
                govrun_native::delegcard::DelegLine::Row { text, focused } => Some((text, focused)),
                _ => None,
            })
            .expect("row 1")
    };
    assert_eq!(
        row_one(&h),
        ("decision model: none · Enter picks one".to_string(), true)
    );
    assert!(
        h.pane
            .decide_card
            .as_ref()
            .unwrap()
            .lines()
            .iter()
            .any(|l| matches!(l, govrun_native::delegcard::DelegLine::Muted(t) if t == govrun_native::slash::DECIDE_LINE))
    );
    // Enter on row 1: the decision list, the card set aside.
    key(&mut h, KeyCode::Enter);
    assert!(h.pane.decide_card.is_none());
    let list = h.pane.decision_pick.as_ref().expect("the decision list");
    assert_eq!(list.entries[0].name, "GPT-6 Luna");
    // Down to Jev, Enter: the pick, then the card back with the model.
    key(&mut h, KeyCode::Down);
    key(&mut h, KeyCode::Enter);
    assert_eq!(h.decision_id(), Some("jev-latest"));
    assert!(h.pane.decision_pick.is_none());
    assert_eq!(
        row_one(&h),
        (
            "decision model: jev-latest · Enter changes".to_string(),
            false
        )
    );
    assert!(
        h.pane.deleg_card.is_none(),
        "the card, not the delegation card"
    );
    // The question typed stays across a second visit to the list (Esc).
    type_text(&mut h, "which module?");
    key(&mut h, KeyCode::Up);
    key(&mut h, KeyCode::Enter);
    assert!(h.pane.decision_pick.is_some());
    key(&mut h, KeyCode::Esc);
    let card = h.pane.decide_card.as_ref().expect("the card back");
    assert_eq!(card.question, "which module?");
    assert_eq!(card.model, "jev-latest");
    assert_eq!(r.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn decision_model_is_not_a_command_any_more() {
    let old = concat!("/decision", "-model");
    let (mut h, _r) = harness(None, "", false);
    for form in ["", " jev-latest", " test", " off", " delegate", " confirm"] {
        let typed = format!("{old}{form}");
        assert_eq!(
            govrun_native::slash::parse(&typed),
            Err(format!("unknown command {old} · /help lists them")),
            "{typed}"
        );
        slash(&mut h, &typed);
    }
    assert!(has(
        &h,
        &format!("unknown command {old} · /help lists them")
    ));
    assert_eq!(h.decision_id(), None);
    assert!(h.pane.decision_pick.is_none());
    // Nowhere in the palette, `?` or `/help`.
    assert!(
        !govrun_native::slash::COMMANDS
            .iter()
            .any(|(c, l)| c.contains(&old[1..]) || l.contains(&old[1..]))
    );
    assert!(
        !govrun_native::full::KEYS
            .iter()
            .any(|(c, l)| c.contains(&old[1..]) || l.contains(&old[1..]))
    );
    let line = govrun_native::slash::COMMANDS
        .iter()
        .find(|(c, _)| *c == "/decide")
        .map(|(_, l)| *l);
    assert_eq!(line, Some(govrun_native::slash::DECIDE_LINE));
}

#[test]
fn decide_model_opens_the_list_with_gpt_6_luna_then_jev() {
    use crossterm::event::KeyCode;
    let (mut h, _r) = harness(None, USER_MODEL, false);
    h.pane.key_vars = Some(
        [("TYPESAFE_API_KEY".to_string(), "k".to_string())]
            .into_iter()
            .collect(),
    );
    slash(&mut h, "/decide model");
    let list = h.pane.decision_pick.as_ref().expect("the decision list");
    let lines = list.lines();
    assert!(
        matches!(&lines[0], govrun_native::delegcard::DelegLine::Title(t) if t == "decision model")
    );
    let rows: Vec<(String, bool)> = lines
        .iter()
        .filter_map(|l| match l {
            govrun_native::delegcard::DelegLine::Choice { text, chosen, .. } => {
                Some((text.clone(), *chosen))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "GPT-6 Luna · OpenAI · OPENAI_API_KEY · key not set".to_string(),
                false
            ),
            (
                "Jev · TypeSafe AI · TYPESAFE_API_KEY · key set".to_string(),
                true
            ),
            ("off · the LLM alone".to_string(), false),
        ]
    );
    // The price from the catalog under each row; Jev's version on ←/→.
    let subs: Vec<String> = lines
        .iter()
        .filter_map(|l| match l {
            govrun_native::delegcard::DelegLine::Sub(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(subs[0], "gpt-6-luna · $0.10 in / free out per 1M tokens");
    assert_eq!(
        subs[1],
        "◂ latest ▸ jev-latest · $0.042 in / free out per 1M tokens"
    );
    // The cursor starts on the slot's model; → is jev-preview, Enter picks it.
    assert_eq!(list.selected().as_deref(), Some("jev-latest"));
    key(&mut h, KeyCode::Right);
    key(&mut h, KeyCode::Enter);
    assert_eq!(h.decision_id(), Some("jev-preview"));
    // `off` closes the slot.
    slash(&mut h, "/decide model");
    key(&mut h, KeyCode::Down);
    key(&mut h, KeyCode::Enter);
    assert_eq!(h.decision_id(), None);
    assert!(has(&h, "decision model off"));
}

#[test]
fn decide_model_id_picks_directly_and_a_missing_key_opens_the_key_card() {
    // The key read from a variable no environment sets: the card follows.
    let (mut h, _r) = harness_as(
        None,
        "[decision]\nkey_env = \"GOVRUN_TASK107_UNSET_KEY\"\n",
        false,
        true,
    );
    slash(&mut h, "/decide model jev-latest");
    let card = h.pane.key_card.as_ref().expect("the key card");
    assert!(card.decision);
    assert_eq!(card.var(), Some("GOVRUN_TASK107_UNSET_KEY"));
    // With the key set, the id picks directly: the slot, then the
    // delegation card (a first pick).
    let var = "GOVRUN_TASK107_SET_KEY";
    assert!(govrun_core::session_keys::set(
        var,
        &govrun_core::session_keys::SecretText::new("tsk-0123456789abcdefghij".to_string())
    ));
    let (mut h, _r) = harness_as(
        None,
        &format!("[decision]\nkey_env = \"{var}\"\n"),
        false,
        true,
    );
    slash(&mut h, "/decide model gpt-6-luna");
    assert_eq!(h.decision_id(), Some("gpt-6-luna"));
    assert!(h.pane.key_card.is_none());
    assert!(
        h.pane.deleg_card.is_some(),
        "the delegation card after a first pick"
    );
    // An id the catalog does not sell says so.
    slash(&mut h, "/decide model nope");
    assert!(has(&h, "decision model nope is not in the catalog"));
}

/// The user's config as the harness wrote it.
fn read_user(r: &Rig) -> String {
    std::fs::read_to_string(r.dir.path().join("config.toml")).unwrap_or_default()
}

#[test]
fn decide_test_off_delegate_and_confirm_keep_their_behaviour() {
    let (mut h, r) = harness(Some(USER_MODEL), "[decision]\ncheckpoint = false\n", false);
    // A repository-named model waits for `/decide confirm`.
    assert!(h.decision_routing().unconfirmed());
    slash(&mut h, "/decide confirm");
    assert!(!h.decision_routing().unconfirmed());
    assert!(has(
        &h,
        "decision model jev-latest confirmed for this repository"
    ));
    // `/decide test`: one call, its line; a refused key marks it
    // unavailable and a later successful test clears it.
    *r.fail.lock().unwrap() = Some(refused_401());
    slash(&mut h, "/decide test");
    assert_eq!(h.decision_routing().unavailable(), Some(401));
    *r.fail.lock().unwrap() = None;
    slash(&mut h, "/decide test");
    assert_eq!(h.decision_routing().unavailable(), None);
    assert!(
        has(&h, "decision test · jev-latest · is_ok"),
        "{:#?}",
        lines(&h)
    );
    // `/decide delegate <level>` saves the level; a bad word says how.
    slash(&mut h, "/decide delegate low");
    assert!(read_user(&r).contains("low"), "{}", read_user(&r));
    slash(&mut h, "/decide delegate sometimes");
    assert!(has(
        &h,
        "/decide delegate sometimes · use annotate, low or medium"
    ));
    // `/decide off` clears the slot.
    slash(&mut h, "/decide off");
    assert_eq!(h.decision_id(), None);
    assert!(has(&h, "decision model off"));
    // A question still goes through the one-line form.
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "no decision model: /decide model picks one"));
}

#[test]
fn a_401_from_the_decision_model_keeps_the_llm_working_and_stops_further_calls() {
    let (mut h, r) = harness(None, USER_MODEL, false);
    *r.fail.lock().unwrap() = Some(refused_401());
    slash(&mut h, "/decide which? | a, b");
    assert!(
        has(&h, "decided: which → no answer · 401"),
        "{:#?}",
        lines(&h)
    );
    assert!(has(
        &h,
        "decision model unavailable: 401 · /decide test retries"
    ));
    assert_eq!(h.decision_routing().unavailable(), Some(401));
    assert_eq!(h.pane.decision_mode.as_deref(), Some("unavailable"));
    // The LLM still works; no checkpoint, no tool, no further call.
    turn(&mut h, "write the parser");
    assert_eq!(r.seen.lock().unwrap().text.len(), 1, "the LLM answered");
    assert_eq!(h.pane.state_word, "ready");
    assert!(
        !r.seen.lock().unwrap().tools[0]
            .iter()
            .any(|t| t == "decide")
    );
    slash(&mut h, "/decide which? | a, b");
    assert_eq!(r.calls.load(Ordering::SeqCst), 1, "one call, then none");
}

#[test]
fn the_decide_tool_returns_a_typed_error_on_failure() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    *r.fail.lock().unwrap() = Some(ProviderError::Overloaded);
    *r.tool_input.lock().unwrap() = Some(
        json!({"question": "q?", "kind": "yes_no", "state": "the change touches only the README file"}),
    );
    turn(&mut h, "go");
    let seen = r.seen.lock().unwrap();
    assert_eq!(seen.text.len(), 2, "the turn went on after the tool");
    let result = seen.text.last().unwrap();
    assert!(
        result.contains(r#"{\"answer\":null,\"error\":\"provider overloaded\"}"#),
        "{result}"
    );
    drop(seen);
    assert!(has(&h, "decided: q → no answer · provider overloaded"));
    // Not a refused key: the slot stays available.
    assert_eq!(h.decision_routing().unavailable(), None);
}

#[test]
fn a_successful_test_clears_unavailable() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    *r.fail.lock().unwrap() = Some(refused_401());
    slash(&mut h, "/decide test");
    assert_eq!(h.decision_routing().unavailable(), Some(401));
    *r.fail.lock().unwrap() = None;
    slash(&mut h, "/decide test");
    h.settle(WAIT);
    assert_eq!(h.decision_routing().unavailable(), None);
    assert_ne!(h.pane.decision_mode.as_deref(), Some("unavailable"));
    slash(&mut h, "/decide which? | a, b");
    assert!(has(&h, "decided: which → a (0.91)"));
}

#[test]
fn decide_at_file_refuses_secret_files() {
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    std::fs::write(r.ws.join(".env"), "TOKEN=abc\n").unwrap();
    slash(&mut h, "/decide is this set? | yes/no @file .env");
    assert!(
        has(&h, "decide: .env is a secret file, not sent"),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(r.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn the_decide_tool_declares_the_decision_host_as_network() {
    // A policy host rule sees the pinned host and denies the call.
    let deny = format!(
        "[[tiers.rules]]\nmatch = {{ tool = \"decide\", host = \"{DECISION_HOST}\" }}\nverdict = \"deny\"\nreason = \"no decisions out\"\n"
    );
    let (mut h, r) = harness(
        Some(&deny),
        &format!("{USER_MODEL}checkpoint = false\n"),
        true,
    );
    *r.tool_input.lock().unwrap() =
        Some(json!({"question": "q", "kind": "yes_no", "state": "abc"}));
    turn(&mut h, "check it");
    assert_eq!(r.calls.load(Ordering::SeqCst), 0, "denied by host");
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    let evs = r.audit.read_task(task).unwrap();
    assert!(evs.iter().any(|e| matches!(&e.kind,
        EventKind::ToolCallStarted { tool, summary, .. } if tool == "decide" && summary.ends_with("· 3 chars"))));
    // Another host's rule does not match: the call goes out.
    let other = deny.replace(DECISION_HOST, "example.com");
    let (mut h2, r2) = harness(
        Some(&other),
        &format!("{USER_MODEL}checkpoint = false\n"),
        true,
    );
    *r2.tool_input.lock().unwrap() = Some(json!({"question": "q", "kind": "yes_no"}));
    turn(&mut h2, "check it");
    assert_eq!(r2.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn clear_drops_pending_decided_lines_and_last_context() {
    let (mut h, r) = harness_as(
        None,
        &format!("{USER_MODEL}checkpoint = false\n"),
        false,
        true,
    );
    // A tool result for `@last`, then a decided line waiting for the next turn.
    *r.tool_input.lock().unwrap() = Some(json!({"question": "q", "kind": "yes_no"}));
    turn(&mut h, "go");
    *r.tool_input.lock().unwrap() = None;
    slash(&mut h, "/decide which module? | auth, billing");
    assert!(has(&h, "decided: which module → auth"));
    slash(&mut h, "/clear");
    h.settle(WAIT);
    slash(&mut h, "/decide is it done? | yes/no @last");
    assert!(has(&h, "no tool result yet for @last"), "{:#?}", lines(&h));
    turn(&mut h, "start over");
    let seen = r.seen.lock().unwrap();
    let last = seen.text.last().unwrap();
    assert!(!last.contains("decided: which module"), "{last}");
}

/// `/decide` on a full screen with no model and the key read from `var`
/// (unset): the card, Enter on row 1, Enter on GPT-6 Luna: the key card.
fn card_to_key_card(var: &str) -> (Harness, Rig) {
    use crossterm::event::KeyCode;
    let (mut h, r) = harness_as(
        None,
        &format!("[decision]\nkey_env = \"{var}\"\n"),
        false,
        true,
    );
    slash(&mut h, "/decide");
    // Row 1 first with no model; the question below it.
    key(&mut h, KeyCode::Down);
    type_text(&mut h, "x");
    // With no model, Enter on any row opens the list.
    key(&mut h, KeyCode::Enter);
    assert!(h.pane.decision_pick.is_some(), "the list");
    key(&mut h, KeyCode::Enter);
    let card = h.pane.key_card.as_ref().expect("the key card");
    assert_eq!(card.var(), Some(var));
    (h, r)
}

#[test]
fn esc_on_the_key_card_leaves_the_decision_slot_as_it_was() {
    use crossterm::event::KeyCode;
    let (mut h, r) = card_to_key_card("GOVRUN_TASK107_ESC_KEY");
    key(&mut h, KeyCode::Esc);
    assert!(h.pane.key_card.is_none());
    assert_eq!(h.decision_id(), None);
    assert!(!read_user(&r).contains("gpt-6-luna"), "{}", read_user(&r));
    assert!(has(&h, "gpt-6-luna not picked"), "{:#?}", lines(&h));
    // The card is back at once, as the slot is: none.
    let card = h.pane.decide_card.as_ref().expect("the card back");
    assert_eq!(card.model, "");
    assert_eq!(card.question, "x");
}

#[test]
fn a_pasted_key_brings_the_card_back_with_the_model() {
    let var = "GOVRUN_TASK107_PASTE_KEY";
    let (mut h, r) = card_to_key_card(var);
    h.act(PaneAction::SessionKey {
        var: var.to_string(),
        model: format!("{}gpt-6-luna", govrun_native::choices::DECISION_KEY),
        key: govrun_core::session_keys::SecretText::new("sk-0123456789abcdefghijklmn".to_string()),
    });
    h.settle(WAIT);
    assert_eq!(h.decision_id(), Some("gpt-6-luna"));
    assert!(read_user(&r).contains("gpt-6-luna"), "{}", read_user(&r));
    let card = h.pane.decide_card.as_ref().expect("the card back");
    assert_eq!(card.model, "gpt-6-luna");
    assert_eq!(card.question, "x");
    // No delegation card over it: one notice instead.
    assert!(h.pane.deleg_card.is_none());
    assert!(
        h.pane
            .notice_shown()
            .is_some_and(|n| n.contains("delegation: annotate · /decide delegate changes it")),
        "{:?}",
        h.pane.notice_shown()
    );
}

#[test]
fn a_restored_card_on_an_unavailable_model_keeps_the_question() {
    use crossterm::event::KeyCode;
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    *r.fail.lock().unwrap() = Some(refused_401());
    slash(&mut h, "/decide which? | a, b");
    assert_eq!(h.decision_routing().unavailable(), Some(401));
    slash(&mut h, "/decide");
    // `/decide` alone on an unavailable model says so on one line.
    assert!(has(&h, "decision model unavailable: 401"));
    // A card open when the model goes unavailable: Enter keeps it.
    *r.fail.lock().unwrap() = None;
    slash(&mut h, "/decide test");
    assert_eq!(h.decision_routing().unavailable(), None);
    slash(&mut h, "/decide");
    type_text(&mut h, "which module?");
    key(&mut h, KeyCode::Down);
    key(&mut h, KeyCode::Right); // yes/no
    *r.fail.lock().unwrap() = Some(refused_401());
    slash_on_card_401(&mut h);
    key(&mut h, KeyCode::Enter);
    let card = h.pane.decide_card.as_ref().expect("the card stays");
    assert_eq!(card.question, "which module?");
    assert_eq!(
        card.blocked.as_deref(),
        Some("decision model unavailable: 401 · /decide test retries")
    );
}

/// Marks the model unavailable while the card is open, as a refused
/// call from the agent's tool or the checkpoint would: a one-line
/// `/decide` with the card set aside for it.
fn slash_on_card_401(h: &mut Harness) {
    let card = h.pane.decide_card.take();
    slash(h, "/decide q? | yes/no");
    assert_eq!(h.decision_routing().unavailable(), Some(401));
    h.pane.open_decide_card(card.expect("the card"));
}

// ---- `/decide review` ---------------------------------------------------

const REVIEW_BLOCK: &str = govrun_agent::render::REVIEW;

fn flags(h: Harness, r: &Rig, rule_name: &str) -> Vec<String> {
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    r.audit
        .read_task(task)
        .unwrap()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == rule_name => Some(what.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn decide_review_is_off_by_default_needs_a_model_and_is_saved() {
    // No decision model: `on` is refused with one line.
    let (mut h, r) = harness(None, "", false);
    slash(&mut h, "/decide review");
    assert!(has(&h, "review off"), "{:#?}", lines(&h));
    slash(&mut h, "/decide review on");
    assert!(
        has(
            &h,
            "review needs a decision model · /decide model picks one"
        ),
        "{:#?}",
        lines(&h)
    );
    assert!(!h.decision_routing().review());
    assert!(!read_user(&r).contains("review"), "{}", read_user(&r));
    drop(h);

    // A model picked: still off until asked.
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    assert!(!h.decision_routing().review());
    slash(&mut h, "/decide review on");
    assert!(h.decision_routing().review());
    assert!(has(&h, "review on"), "{:#?}", lines(&h));
    assert!(read_user(&r).contains("review = true"), "{}", read_user(&r));
    assert_eq!(
        h.pane.decision_mode.as_deref(),
        Some("review on"),
        "the status area says so"
    );
    slash(&mut h, "/decide review maybe");
    assert!(has(&h, "/decide review maybe · use on or off"));
    slash(&mut h, "/decide review off");
    assert!(!h.decision_routing().review());
    assert!(
        read_user(&r).contains("review = false"),
        "{}",
        read_user(&r)
    );
    assert_eq!(h.pane.decision_mode, None);
    let rows = flags(h, &r, "decide");
    assert_eq!(
        rows,
        vec![
            "user · session · review · on".to_string(),
            "user · session · review · off".to_string()
        ]
    );

    // Saved on: the next session starts with it on.
    let (h, _r) = harness(
        None,
        &format!("{USER_MODEL}checkpoint = false\nreview = true\n"),
        false,
    );
    assert!(h.decision_routing().review());
}

#[test]
fn review_off_sends_todays_requests_and_on_adds_the_one_block() {
    let user = format!("{USER_MODEL}checkpoint = false\n");
    // Never on.
    let (mut h, r) = harness(None, &user, false);
    turn(&mut h, "hello");
    let never = r.seen.lock().unwrap().system[0].clone();
    assert!(never.iter().all(|b| b != REVIEW_BLOCK));
    // On: the block, after the conduct block.
    slash(&mut h, "/decide review on");
    turn(&mut h, "hello");
    let on = r.seen.lock().unwrap().system[1].clone();
    assert_eq!(on.len(), never.len() + 1, "{on:#?}");
    assert_eq!(on[0], never[0], "the first cached block does not move");
    let at = on
        .iter()
        .position(|b| b == REVIEW_BLOCK)
        .expect("the block");
    let conduct = on
        .iter()
        .position(|b| b == govrun_govern::floor::CONDUCT)
        .unwrap();
    assert!(conduct < at, "after the conduct block");
    let mut without = on.clone();
    without.remove(at);
    assert_eq!(without, never, "only the one block is added");
    // Off again: the same blocks as never on, byte for byte.
    slash(&mut h, "/decide review off");
    turn(&mut h, "hello");
    let off = r.seen.lock().unwrap().system[2].clone();
    assert_eq!(off, never);
}

#[test]
fn review_never_offers_decide_or_the_block_without_a_callable_model() {
    let (mut h, r) = harness(
        None,
        &format!("{USER_MODEL}checkpoint = false\nreview = true\n"),
        false,
    );
    turn(&mut h, "hello");
    {
        let seen = r.seen.lock().unwrap();
        assert!(seen.tools[0].iter().any(|t| t == "decide"));
        assert!(seen.system[0].iter().any(|b| b == REVIEW_BLOCK));
    }
    // A refused key: the model cannot be called; review stays on but
    // offers nothing.
    *r.fail.lock().unwrap() = Some(refused_401());
    slash(&mut h, "/decide test");
    assert_eq!(h.decision_routing().unavailable(), Some(401));
    turn(&mut h, "hello again");
    let seen = r.seen.lock().unwrap();
    let last = seen.tools.len() - 1;
    assert!(!seen.tools[last].iter().any(|t| t == "decide"));
    assert!(seen.system[last].iter().all(|b| b != REVIEW_BLOCK));
}

#[test]
fn review_answers_up_to_60_agent_decide_calls_a_turn() {
    let (mut h, r) = harness(
        None,
        &format!("{USER_MODEL}checkpoint = false\nreview = true\n"),
        false,
    );
    // A long turn makes many steps: 30 are all answered (the cap itself,
    // 40, the turn's tool-call cap, is reached in the agent's own tests).
    r.repeat.store(30, Ordering::SeqCst);
    *r.tool_input.lock().unwrap() = Some(
        json!({"question": "safe?", "kind": "yes_no", "state": "the change touches only the README file"}),
    );
    turn(&mut h, "go");
    assert_eq!(r.calls.load(Ordering::SeqCst), 30, "every one is sent");
    {
        let seen = r.seen.lock().unwrap();
        let result = seen.text.last().unwrap();
        assert!(
            !result.contains("review limit reached this turn"),
            "{result}"
        );
    }
    assert_eq!(govrun_govern::decide::REVIEW_CALLS_MAX, 40);
    // A new turn counts on.
    turn(&mut h, "again");
    assert_eq!(r.calls.load(Ordering::SeqCst), 60);
    drop(h);

    // Review off: no cap, as before.
    let (mut h, r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    r.repeat.store(13, Ordering::SeqCst);
    *r.tool_input.lock().unwrap() = Some(
        json!({"question": "safe?", "kind": "yes_no", "state": "the change touches only the README file"}),
    );
    turn(&mut h, "go");
    assert_eq!(r.calls.load(Ordering::SeqCst), 13);
}

#[test]
fn with_review_on_a_failed_decide_is_no_answer_and_the_turn_goes_on() {
    let (mut h, r) = harness(
        None,
        &format!("{USER_MODEL}checkpoint = false\nreview = true\n"),
        false,
    );
    *r.fail.lock().unwrap() = Some(ProviderError::Overloaded);
    *r.tool_input.lock().unwrap() = Some(
        json!({"question": "q?", "kind": "yes_no", "state": "the change touches only the README file"}),
    );
    turn(&mut h, "go");
    let seen = r.seen.lock().unwrap();
    assert_eq!(seen.text.len(), 2, "the turn went on after the tool");
    assert!(
        seen.text[1].contains(r#"\"answer\":null"#),
        "{}",
        seen.text[1]
    );
    drop(seen);
    assert!(has(&h, "decided: q → no answer"), "{:#?}", lines(&h));
}

#[test]
fn a_yes_from_review_never_changes_a_gate_verdict() {
    let yes = json!({"question": "is it safe to run?", "kind": "yes_no", "state": "the command is echo hi into made.txt"});
    let user = format!("{USER_MODEL}checkpoint = false\nreview = true\n");
    // A rule that denies bash, enforced: denied after a yes.
    let deny = "[[tiers.rules]]\nmatch = { tool = \"bash\" }\nverdict = \"deny\"\nreason = \"no shell here\"\n";
    let (mut h, r) = harness(Some(deny), &user, true);
    *r.tool_input.lock().unwrap() = Some(yes.clone());
    r.extra
        .lock()
        .unwrap()
        .push(("bash".into(), json!({"command": "echo hi > made.txt"})));
    turn(&mut h, "make the file");
    assert!(
        r.calls.load(Ordering::SeqCst) >= 1,
        "the decision model said yes"
    );
    assert!(!r.ws.join("made.txt").exists(), "still denied");
    {
        let seen = r.seen.lock().unwrap();
        assert!(seen.text.last().unwrap().contains("no shell here"));
    }
    drop(h);
    // A rule that asks, enforced, auto-approve off: still asks after a yes.
    let ask = "[[tiers.rules]]\nmatch = { tool = \"bash\" }\nverdict = \"ask\"\nreason = \"shell asks\"\n";
    let (mut h, r) = harness(Some(ask), &user, true);
    slash(&mut h, "/auto off");
    *r.tool_input.lock().unwrap() = Some(yes);
    r.extra
        .lock()
        .unwrap()
        .push(("bash".into(), json!({"command": "echo hi > made.txt"})));
    turn(&mut h, "make the file");
    let ask = h.pane.ask.clone().expect("the bash call still asks");
    assert!(ask.tool == "bash", "{ask:?}");
    assert!(
        !r.ws.join("made.txt").exists(),
        "nothing ran before the answer"
    );
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    assert!(!r.ws.join("made.txt").exists());
}

#[test]
fn the_drawer_header_says_review_is_on() {
    let (mut h, _r) = harness(None, &format!("{USER_MODEL}checkpoint = false\n"), false);
    slash(&mut h, "/decide review on");
    assert!(h.pane.decision_review, "the drawer reads it");
    // The state line counts the consultations and the steps held.
    slash(&mut h, "/decide review");
    assert!(
        has(&h, "review on · 0 asked · 0 held · "),
        "{:#?}",
        lines(&h)
    );
    slash(&mut h, "/decide review off");
    assert!(!h.pane.decision_review);
}
