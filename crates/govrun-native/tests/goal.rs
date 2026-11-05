//! `/goal`, the harness keeps taking turns until the goal is met
//! or a limit stops it. A scripted LLM, a fake decision client and a
//! temporary user config; nothing reaches the network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_native::goal::State;
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Finish, Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Answer, AnswerKind, Block, DecisionInfo, DecisionModel, DecisionRequest, DecisionResponse,
    ModelInfo, Provider, ProviderError, QuestionKind, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);
const USER_MODEL: &str = "[decision]\nmodel = \"jev-latest\"\n";

/// Answers from a script, then `Done.`; keeps the last message of every
/// call and the tool names offered.
struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Arc<Mutex<Vec<String>>>,
    tools: Arc<Mutex<Vec<Vec<String>>>>,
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
        self.tools
            .lock()
            .unwrap()
            .push(req.tools.iter().map(|t| t.name.clone()).collect());
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("Done."));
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

fn bash(id: &str, command: &str) -> Response {
    tool(id, "bash", json!({ "command": command }))
}

fn goal_done(id: &str) -> Response {
    tool(
        id,
        "goal_done",
        json!({ "evidence": "README rewritten", "files": ["README.md"] }),
    )
}

/// A decision client whose checkpoint scores follow `levels` (the last
/// one repeats).
struct Fake {
    id: String,
    levels: Arc<Mutex<VecDeque<String>>>,
}

#[async_trait::async_trait]
impl DecisionModel for Fake {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        let level = {
            let mut l = self.levels.lock().unwrap();
            if l.len() > 1 {
                l.pop_front().unwrap()
            } else {
                l.front().cloned().unwrap_or_else(|| "partial".into())
            }
        };
        let answers = req
            .questions
            .iter()
            .map(|q| Answer {
                id: q.id.clone(),
                kind: match &q.kind {
                    QuestionKind::Score { levels } => AnswerKind::Score {
                        score: 0.0,
                        index: levels.iter().position(|x| *x == level).unwrap_or(0),
                        level: level.clone(),
                        probabilities: Vec::new(),
                        confidence: Some(0.9),
                    },
                    _ => AnswerKind::Refusal,
                },
            })
            .collect();
        Ok(DecisionResponse {
            model: self.id.clone(),
            served_model: None,
            answers,
            input_tokens: Some(10),
            output_tokens: Some(1),
            cost_usd: Some(0.000_01),
            latency_ms: 5,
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

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    user: std::path::PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    tools: Arc<Mutex<Vec<Vec<String>>>>,
    levels: Arc<Mutex<VecDeque<String>>>,
}

fn rig(user_text: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let user = dir.path().join("config.toml");
    std::fs::write(&user, user_text).unwrap();
    Rig {
        _dir: dir,
        ws,
        audit,
        user,
        seen: Arc::default(),
        tools: Arc::default(),
        levels: Arc::default(),
    }
}

fn setup(r: &Rig, script: Vec<Response>, enforce: bool, resume: Option<String>) -> Setup {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let (seen, tools) = (r.seen.clone(), r.tools.clone());
    let providers: ProviderFactory = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
            seen: seen.clone(),
            tools: tools.clone(),
        }) as Arc<dyn Provider>)
    });
    let mut s = Setup::new(
        HarnessArgs {
            cwd: r.ws.clone(),
            enforce,
            resume,
            ..HarnessArgs::default()
        },
        r.audit.clone(),
        providers,
    );
    s.standalone = true;
    s.version = "0.1.0".to_string();
    s.budget = Some(Default::default());
    s.limit_wait = Some(Default::default());
    s.idle_limit = Some(None);
    s.images = Some(Default::default());
    s.user_config = Some(r.user.clone());
    let levels = r.levels.clone();
    s.decisions = Some(Arc::new(move |info: &DecisionInfo, _var: &str| {
        Ok(Arc::new(Fake {
            id: info.id.clone(),
            levels: levels.clone(),
        }) as Arc<dyn DecisionModel>)
    }));
    s
}

fn harness(r: &Rig, script: Vec<Response>, enforce: bool) -> Harness {
    govrun_native::prepare(setup(r, script, enforce, None)).unwrap()
}

fn slash(h: &mut Harness, cmd: &str) {
    h.act(PaneAction::Slash(cmd.into()));
    h.settle(WAIT);
}

/// The transcript's lines (info, notes, muted) and the notices.
fn lines(h: &Harness) -> Vec<String> {
    let mut out: Vec<String> = h
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) | Item::Note(_, t) | Item::Muted(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    out.extend(h.pane.notices.iter().map(|n| n.text.clone()));
    out
}

fn has(h: &Harness, needle: &str) -> bool {
    lines(h).iter().any(|l| l.contains(needle))
}

fn goal_flags(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "goal" => Some(what.clone()),
            _ => None,
        })
        .collect()
}

fn finish(h: Harness) -> (Vec<Event>, Vec<String>) {
    let (events, _, receipt) = h.finish_with_receipt(Finish::Completed, Duration::from_secs(10));
    let lines = receipt
        .map(|r| r.plain(govrun_native::receipt::WIDTH))
        .unwrap_or_default();
    (events, lines)
}

fn state(h: &Harness) -> Option<State> {
    h.goal.current.as_ref().map(|g| g.state)
}

#[test]
fn goal_with_a_check_continues_until_the_check_passes() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            text("Working on it. All done."),
            text("Still going."),
            bash("c1", "touch done.txt"),
            text("Created it."),
        ],
        false,
    );
    slash(&mut h, "/goal make the marker --check \"test -f done.txt\"");
    assert!(r.ws.join("done.txt").exists());
    assert_eq!(state(&h), Some(State::Met), "{:#?}", lines(&h));
    let g = h.goal.current.clone().unwrap();
    assert_eq!(g.turns, 3);
    assert!(
        has(&h, "goal met by the check · 3 turns"),
        "{:#?}",
        lines(&h)
    );
    // The harness's own turns are muted lines, never the user's.
    assert!(has(&h, "goal: make the marker · start"));
    assert!(has(&h, "goal 1/20 · not met · check exited 1 · continue"));
    assert!(!h.pane.items.iter().any(|i| matches!(i, Item::User(_))));
    // Saying "done" never counted: the loop went on after turn 1.
    assert_eq!(r.seen.lock().unwrap().len(), 4);
    let (events, receipt) = finish(h);
    let flags = goal_flags(&events);
    assert!(flags[0].starts_with("user · session · goal · set · make the marker"));
    assert_eq!(
        flags
            .iter()
            .filter(|f| f.starts_with("harness · session · goal · continue"))
            .count(),
        2
    );
    assert!(
        flags
            .last()
            .unwrap()
            .starts_with("harness · session · goal · end · met by the check · 3 turns"),
        "{flags:#?}"
    );
    let at = receipt
        .iter()
        .position(|l| l == "goal")
        .expect("a goal section");
    assert!(
        receipt[at + 1].contains("met by the check · 3 turns"),
        "{receipt:#?}"
    );
}

#[test]
fn a_failing_check_sends_the_next_turn_with_the_exit_code_and_tail() {
    let r = rig("");
    let mut h = harness(&r, vec![text("a"), text("b")], false);
    slash(
        &mut h,
        "/goal pass the check --check \"echo first-line; echo key AKIAABCDEFGHIJKLMNOP; echo tail-marker; exit 3\" --max-turns 2",
    );
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:#?}");
    let next = &seen[1];
    assert!(
        next.contains("goal: pass the check · not met · check exited 3 · continue"),
        "{next}"
    );
    assert!(
        next.contains("tail-marker") && next.contains("first-line"),
        "{next}"
    );
    assert!(
        next.contains("program output"),
        "fenced as program output: {next}"
    );
    assert!(!next.contains("AKIAABCDEFGHIJKLMNOP"), "scrubbed: {next}");
    assert!(has(&h, "goal 1/2 · not met · check exited 3 · continue"));
    // The check ran as a bash call through the gate: its tool row shows.
    let rows = h
        .pane
        .items
        .iter()
        .filter(|i| matches!(i, Item::Tool(t) if t.tool == "bash"))
        .count();
    assert_eq!(rows, 2, "one bash row per check");
    assert!(
        has(&h, "goal stopped · max-turns 2 · 2 turns"),
        "{:#?}",
        lines(&h)
    );
}

#[test]
fn goal_done_without_a_decision_model_counts_on_the_agents_word() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            text("The README is done."),
            goal_done("g1"),
            text("Recorded."),
        ],
        false,
    );
    slash(&mut h, "/goal tidy the README");
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen[1].contains("goal: tidy the README · not met · goal_done not called · continue"),
        "{seen:#?}"
    );
    // Offered while the goal runs with no check.
    assert!(r.tools.lock().unwrap()[0].iter().any(|t| t == "goal_done"));
    assert_eq!(state(&h), Some(State::Met));
    assert!(
        has(&h, "goal met on the agent's word · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    let (events, receipt) = finish(h);
    assert!(
        goal_flags(&events)
            .iter()
            .any(|f| f.contains("end · met on the agent's word"))
    );
    assert!(
        receipt
            .iter()
            .any(|l| l.contains("met on the agent's word"))
    );
}

#[test]
fn goal_done_with_a_decision_model_needs_the_top_checkpoint_level() {
    let r = rig(USER_MODEL);
    *r.levels.lock().unwrap() = VecDeque::from(vec!["mostly".to_string(), "done".to_string()]);
    let mut h = harness(
        &r,
        vec![
            goal_done("g1"),
            text("Claimed."),
            goal_done("g2"),
            text("Claimed again."),
        ],
        false,
    );
    slash(&mut h, "/goal tidy the README");
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|s| s.contains("not met · checkpoint scored mostly · continue")),
        "{seen:#?}"
    );
    assert_eq!(state(&h), Some(State::Met), "{:#?}", lines(&h));
    assert!(
        has(&h, "goal met by the agent and the decision model · 2 turns"),
        "{:#?}",
        lines(&h)
    );
}

#[test]
fn the_loop_stops_at_max_turns_budget_and_when_stuck() {
    // Max turns: two failures, two turns.
    let r = rig("");
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/goal never --check \"false\" --max-turns 2");
    assert_eq!(state(&h), Some(State::Stopped));
    assert!(
        has(&h, "goal stopped · max-turns 2 · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(r.seen.lock().unwrap().len(), 2);

    // Stuck: the same failure three times with no file change.
    let r = rig("");
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/goal never --check \"false\"");
    assert!(
        has(
            &h,
            "goal stopped · stuck: the same failure 3 times with no file change · 3 turns"
        ),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(r.seen.lock().unwrap().len(), 3);

    // A file changed in between: not stuck, the next limit stops it.
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            text("a"),
            tool("w1", "write", json!({"path": "a.txt", "content": "x"})),
            text("b"),
        ],
        false,
    );
    slash(&mut h, "/goal never --check \"false\" --max-turns 3");
    assert!(
        has(&h, "goal stopped · max-turns 3 · 3 turns"),
        "{:#?}",
        lines(&h)
    );

    // Spend: --max-usd.
    let r = rig("");
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/goal never --check \"false\" --max-usd 0.000001");
    assert!(
        has(&h, "goal stopped · max-usd $0.00 · 1 turn"),
        "{:#?}",
        lines(&h)
    );

    // The session budget.
    let r = rig("");
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/budget 0.000001");
    slash(&mut h, "/goal never --check \"false\"");
    assert_eq!(state(&h), Some(State::Stopped), "{:#?}", lines(&h));
    assert!(has(&h, "goal stopped · session budget"), "{:#?}", lines(&h));
    let (events, _) = finish(h);
    assert!(
        goal_flags(&events)
            .iter()
            .any(|f| f.contains("end · stopped: session budget"))
    );
}

#[test]
fn an_approval_ask_during_a_continuation_waits_for_the_user() {
    let r = rig("");
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let mut h = harness(
        &r,
        vec![
            text("Looking."),
            bash("c1", "rm -rf build"),
            text("Removed."),
        ],
        true,
    );
    slash(
        &mut h,
        "/goal remove the build dir --check \"test ! -e build\"",
    );
    // The continuation's call waits for the user: nothing answers it.
    let ask = h.pane.ask.clone().expect("an ask waits");
    assert!(ask.subject.contains("rm -rf build"), "{ask:?}");
    h.settle(Duration::from_millis(500));
    assert!(h.pane.ask.is_some() && r.ws.join("build").exists());
    assert_eq!(state(&h), Some(State::Running));
    assert_eq!(r.seen.lock().unwrap().len(), 2);
    h.answer(&ask.ask_id, true);
    h.settle(WAIT);
    while let Some(a) = h.pane.ask.clone() {
        // The check itself may ask too: the user answers it as well.
        h.answer(&a.ask_id, true);
        h.settle(WAIT);
    }
    assert!(!r.ws.join("build").exists());
    assert_eq!(state(&h), Some(State::Met), "{:#?}", lines(&h));
    let (events, _) = finish(h);
    // Answered by the user, not on the goal's behalf.
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::AskResolved { .. }))
    );
}

#[test]
fn goal_off_and_ctrl_c_stop_the_loop_and_the_receipt_records_it() {
    // Ctrl-C during a continuation: the loop stops, the goal stays set.
    let r = rig("");
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let mut h = harness(&r, vec![text("Looking."), bash("c1", "rm -rf build")], true);
    slash(
        &mut h,
        "/goal remove the build dir --check \"test ! -e build\"",
    );
    assert!(h.pane.ask.is_some());
    h.act(PaneAction::Cancel);
    // The ask is still on screen until the turn's end arrives.
    let until = std::time::Instant::now() + WAIT;
    while h.pane.running && std::time::Instant::now() < until {
        h.pump_wait(Duration::from_millis(20));
    }
    h.settle(WAIT);
    assert_eq!(state(&h), Some(State::Stopped), "{:#?}", lines(&h));
    assert!(
        has(&h, "goal stopped · stopped by you · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    assert!(r.ws.join("build").exists());
    slash(&mut h, "/goal");
    assert!(has(
        &h,
        "goal: remove the build dir · check `test ! -e build` · 2 of 20 turns"
    ));
    let (events, receipt) = finish(h);
    assert!(
        goal_flags(&events)
            .iter()
            .any(|f| f.contains("end · stopped: stopped by you"))
    );
    assert!(
        receipt
            .iter()
            .any(|l| l.contains("stopped: stopped by you · 2 turns")),
        "{receipt:#?}"
    );

    // `/goal off` while a continuation waits: the goal is cleared and no
    // turn follows the one running.
    let r = rig("");
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let mut h = harness(&r, vec![text("Looking."), bash("c1", "rm -rf build")], true);
    slash(
        &mut h,
        "/goal remove the build dir --check \"test ! -e build\"",
    );
    let ask = h.pane.ask.clone().expect("an ask waits");
    slash(&mut h, "/goal off");
    assert!(h.goal.current.is_none());
    assert!(has(&h, "goal off · remove the build dir"));
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    assert_eq!(
        r.seen.lock().unwrap().len(),
        3,
        "no turn after the one running"
    );
    assert!(h.pane.goal_tag.is_none() && h.pane.goal_line.is_none());
    let (events, receipt) = finish(h);
    let flags = goal_flags(&events);
    assert!(
        flags.contains(&"user · session · goal · off".to_string()),
        "{flags:#?}"
    );
    assert!(
        receipt.iter().any(|l| l.contains("stopped: /goal off")),
        "{receipt:#?}"
    );
}

#[test]
fn the_goal_survives_resume_and_never_comes_from_the_repository_policy() {
    let r = rig("");
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/goal ship it --check \"false\" --max-turns 1");
    let session = h.pane.info.session.clone();
    assert!(
        r.ws.join(format!(".govrun/sessions/{session}.goal.json"))
            .exists()
    );
    // Never written to the repository policy.
    assert!(!r.ws.join(".govrun/policy.toml").exists());
    let _ = finish(h);

    // Resumed: the goal, its turns and its state come back.
    let mut h = govrun_native::prepare(setup(&r, vec![], false, Some(session.clone()))).unwrap();
    let g = h.goal.current.clone().expect("the goal survives resume");
    assert_eq!(
        (g.spec.text.as_str(), g.turns, g.state),
        ("ship it", 1, State::Stopped)
    );
    slash(&mut h, "/goal");
    assert!(
        has(&h, "goal: ship it · check `false` · 1 of 1 turns"),
        "{:#?}",
        lines(&h)
    );
    let _ = finish(h);

    // A new session in the same repository starts with none, whatever
    // the repository policy says.
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[goal]\ntext = \"from the repository\"\ncheck = \"true\"\n",
    )
    .unwrap();
    if let Ok(mut h) = govrun_native::prepare(setup(&r, vec![], false, None)) {
        assert!(h.goal.current.is_none());
        slash(&mut h, "/goal");
        assert!(has(&h, govrun_native::goal::NONE_LINE), "{:#?}", lines(&h));
        let _ = finish(h);
    }
}

#[test]
fn a_queued_task_carries_its_goal_and_waits_for_it() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            text("one"),
            bash("c1", "touch q.txt"),
            text("two"),
            text("next task"),
        ],
        false,
    );
    slash(
        &mut h,
        "/queue make q --goal q exists --check \"test -f q.txt\"",
    );
    slash(&mut h, "/queue say hi");
    slash(&mut h, "/queue start");
    assert_eq!(h.queue.tasks[0].state, govrun_native::queue::State::Done);
    assert_eq!(h.queue.tasks[1].state, govrun_native::queue::State::Done);
    assert!(
        has(&h, "goal met by the check · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    // The task with no goal clears the one before it.
    assert!(h.goal.current.is_none());
    let _ = finish(h);
}
