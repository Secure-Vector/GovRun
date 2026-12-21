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
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl DecisionModel for Fake {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let level = {
            let mut l = self.levels.lock().unwrap();
            if l.len() > 1 {
                l.pop_front().unwrap()
            } else {
                l.front().cloned().unwrap_or_else(|| "partial".into())
            }
        };
        // `mostly@0.41`: the level and its confidence (0.9 by default).
        let (level, confidence) = match level.split_once('@') {
            Some((l, c)) => (l.to_string(), c.parse::<f32>().unwrap()),
            None => (level, 0.9),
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
                        confidence: Some(confidence),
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
    calls: Arc<std::sync::atomic::AtomicUsize>,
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
        calls: Arc::default(),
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
    let (levels, calls) = (r.levels.clone(), r.calls.clone());
    s.decisions = Some(Arc::new(move |info: &DecisionInfo, _var: &str| {
        Ok(Arc::new(Fake {
            id: info.id.clone(),
            levels: levels.clone(),
            calls: calls.clone(),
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
fn goal_done_without_a_check_asks_you_and_only_your_yes_ends_it() {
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
    // The claim alone does not end it: you are asked, and nothing answers
    // for you (auto-approve is on by default).
    let ask = h.pane.ask.clone().expect("goal met? is asked");
    assert_eq!(ask.summary, "goal met? tidy the README");
    assert_eq!(
        ask.reason.as_deref(),
        Some("the agent says: README rewritten")
    );
    let calls = r.seen.lock().unwrap().len();
    h.settle(Duration::from_millis(300));
    assert_eq!(state(&h), Some(State::Running));
    assert_eq!(
        r.seen.lock().unwrap().len(),
        calls,
        "no turn while it waits"
    );
    h.answer(&ask.ask_id, true);
    h.settle(WAIT);
    assert_eq!(state(&h), Some(State::Met));
    assert!(
        has(&h, "goal met · confirmed by you · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    let (events, receipt) = finish(h);
    assert!(
        goal_flags(&events)
            .iter()
            .any(|f| f.contains("end · met · confirmed by you")),
        "{:#?}",
        goal_flags(&events)
    );
    assert!(
        receipt.iter().any(|l| l.contains("met · confirmed by you")),
        "{receipt:#?}"
    );
}

#[test]
fn your_no_sends_the_goal_on_and_an_ongoing_goal_never_ends_on_a_claim() {
    // The owner's case: the agent claims too early while the game goes on.
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            tool(
                "g1",
                "goal_done",
                json!({"evidence": "I asked you for your first move"}),
            ),
            text("Your move."),
        ],
        false,
    );
    slash(&mut h, "/goal play chess with me till checkmate");
    let ask = h.pane.ask.clone().expect("goal met? is asked");
    assert_eq!(ask.summary, "goal met? play chess with me till checkmate");
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    // `what is missing?` follows the no: Esc skips it.
    key(&mut h, crossterm::event::KeyCode::Esc);
    assert_ne!(state(&h), Some(State::Met));
    let seen = r.seen.lock().unwrap().clone();
    let next = seen
        .iter()
        .find(|m| m.contains("not met · you said it is not met yet · continue"))
        .unwrap_or_else(|| panic!("{seen:#?}"));
    // A goal with no check: never steered to the test suite; told it may
    // wait for what it waits on.
    assert!(!next.contains("not met · no-evidence"), "{next}");
    assert!(next.contains("call wait and look again"), "{next}");
}

#[test]
fn a_claim_with_nothing_shown_gets_a_neutral_reason_and_the_audit_keeps_the_note() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            text("Done, it is verified."),
            tool("g1", "goal_done", json!({"evidence": "it works"})),
            text("ok"),
        ],
        false,
    );
    slash(&mut h, "/goal say hello in the chat");
    let seen = r.seen.lock().unwrap().clone();
    let cont: Vec<&String> = seen.iter().filter(|m| m.contains("· not met ·")).collect();
    assert!(
        cont.iter()
            .any(|m| m.contains("not shown yet: say what you observed that proves it")),
        "{seen:#?}"
    );
    assert!(
        cont.iter().all(|m| !m.contains("not met · no-evidence")),
        "{seen:#?}"
    );
    let (events, _) = finish(h);
    // The behaviour rule's note is in the audit, unchanged.
    assert!(
        events.iter().any(|e| matches!(&e.kind, EventKind::Flag { rule, what, .. }
            if rule == "behaviour:no-evidence" && what.contains("with no test or build run this turn"))),
        "no-evidence still noted"
    );
}

#[test]
fn a_confident_top_checkpoint_ends_the_goal_judged_by_the_model() {
    let r = rig(USER_MODEL);
    *r.levels.lock().unwrap() = VecDeque::from(vec!["done".to_string()]);
    let mut h = harness(&r, vec![goal_done("g1"), text("Claimed.")], false);
    slash(&mut h, "/goal tidy the README");
    assert_eq!(state(&h), Some(State::Met), "{:#?}", lines(&h));
    assert!(
        has(&h, "goal met · judged by jev-latest · 1 turn"),
        "{:#?}",
        lines(&h)
    );
    // The decision model judged it: no `goal met?` for you.
    assert!(h.pane.ask.is_none());
    let (events, _) = finish(h);
    assert!(
        goal_flags(&events)
            .iter()
            .any(|f| f.contains("end · met · judged by jev-latest")),
        "{:#?}",
        goal_flags(&events)
    );
}

/// A goal with no check whose claim the checkpoint scores `level`: the
/// harness, after `/goal tidy the README`.
fn claimed_with(level: &str) -> (Rig, Harness) {
    let r = rig(USER_MODEL);
    *r.levels.lock().unwrap() = VecDeque::from(vec![level.to_string()]);
    let h = {
        let mut h = harness(
            &r,
            vec![goal_done("g1"), text("Claimed."), text("Working on it.")],
            false,
        );
        slash(&mut h, "/goal tidy the README");
        h
    };
    (r, h)
}

#[test]
fn a_checkpoint_below_the_top_asks_you_and_only_your_yes_ends_it() {
    // The live run: the game was over, the agent showed it, the decision
    // model scored `mostly` at low confidence each time.
    let (r, mut h) = claimed_with("mostly@0.41");
    assert!(
        has(
            &h,
            "checkpoint: done against the task → mostly (0.41) · low confidence"
        ),
        "{:#?}",
        lines(&h)
    );
    let ask = h.pane.ask.clone().expect("goal met? is asked");
    assert_eq!(ask.summary, "goal met? tidy the README");
    assert_eq!(
        ask.reason.as_deref(),
        Some("jev: mostly 0.41 · low confidence · the agent says: README rewritten")
    );
    assert!(ask.decision.is_none(), "not a gate ask's risk reading");
    // Nothing answers it for you: auto-approve is on, the decision model
    // is not asked again, no turn runs.
    let (calls, asked) = (
        r.seen.lock().unwrap().len(),
        r.calls.load(std::sync::atomic::Ordering::SeqCst),
    );
    h.settle(Duration::from_millis(300));
    assert_eq!(state(&h), Some(State::Running));
    assert_eq!(
        r.seen.lock().unwrap().len(),
        calls,
        "no turn while it waits"
    );
    assert_eq!(
        r.calls.load(std::sync::atomic::Ordering::SeqCst),
        asked,
        "the decision model never answers it"
    );
    assert_eq!(
        h.pane.ask.as_ref().map(|a| a.ask_id.as_str()),
        Some("govrun:goal")
    );
    h.answer(&ask.ask_id, true);
    h.settle(WAIT);
    assert_eq!(state(&h), Some(State::Met));
    assert!(
        has(&h, "goal met · confirmed by you · 1 turn"),
        "{:#?}",
        lines(&h)
    );
}

#[test]
fn your_no_after_a_low_checkpoint_sends_the_goal_on_with_what_is_missing() {
    let (r, mut h) = claimed_with("mostly@0.41");
    let ask = h.pane.ask.clone().expect("goal met? is asked");
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    assert_eq!(
        h.pane.ask.as_ref().map(|a| a.summary.as_str()),
        Some("what is missing?")
    );
    type_text(&mut h, "the result is not on the page yet");
    key(&mut h, crossterm::event::KeyCode::Enter);
    let next = continue_message(&r);
    assert!(next.contains("the result is not on the page yet"), "{next}");
    assert_ne!(state(&h), Some(State::Met));
}

#[test]
fn a_top_checkpoint_with_low_confidence_asks_you_too() {
    let (_r, h) = claimed_with("done@0.6");
    let ask = h.pane.ask.clone().expect("goal met? is asked");
    assert_eq!(
        ask.reason.as_deref(),
        Some("jev: done 0.60 · low confidence · the agent says: README rewritten")
    );
    assert_eq!(state(&h), Some(State::Running));
}

#[test]
fn unattended_two_claims_below_the_bar_stop_the_goal_with_one_line() {
    let r = rig(USER_MODEL);
    *r.levels.lock().unwrap() = VecDeque::from(vec!["mostly@0.41".to_string()]);
    let mut h = harness(
        &r,
        vec![
            goal_done("g1"),
            text("Claimed."),
            goal_done("g2"),
            text("Claimed again."),
            goal_done("g3"),
            text("And again."),
        ],
        false,
    );
    slash(&mut h, "/queue tidy --goal tidy the README");
    slash(&mut h, "/queue start");
    h.settle(WAIT);
    // Nobody is at the keys: never `goal met?`.
    assert!(h.pane.ask.is_none(), "{:?}", h.pane.ask);
    // The first claim goes on, and the agent is told what the checkpoint
    // said.
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|m| m
                .contains("not met · checkpoint scored mostly 0.41 · low confidence · continue")),
        "{seen:#?}"
    );
    // The second stops it, not the turn cap.
    assert_eq!(state(&h), Some(State::Stopped), "{:#?}", lines(&h));
    assert_eq!(h.goal.current.as_ref().unwrap().turns, 2);
    assert!(
        has(&h, govrun_native::goal::UNCONFIRMED),
        "{:#?}",
        lines(&h)
    );
    assert!(govrun_native::goal::UNCONFIRMED.contains("/goal"));
    assert_ne!(h.queue.tasks[0].state, govrun_native::queue::State::Done);
}

#[test]
fn unattended_a_no_evidence_turn_between_two_low_claims_still_stops_it() {
    let r = rig(USER_MODEL);
    *r.levels.lock().unwrap() = VecDeque::from(vec!["mostly@0.41".to_string()]);
    let mut h = harness(
        &r,
        vec![
            goal_done("g1"),
            text("Claimed."),
            // Claimed with nothing shown: turned away before the
            // checkpoint counts it.
            tool("g2", "goal_done", json!({"evidence": "it works"})),
            text("ok"),
            goal_done("g3"),
            text("Claimed again."),
            goal_done("g4"),
            text("And again."),
        ],
        false,
    );
    slash(&mut h, "/queue tidy --goal tidy the README");
    slash(&mut h, "/queue start");
    h.settle(WAIT);
    assert!(h.pane.ask.is_none(), "{:?}", h.pane.ask);
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|m| m.contains("not shown yet: say what you observed that proves it")),
        "{seen:#?}"
    );
    assert_eq!(state(&h), Some(State::Stopped), "{:#?}", lines(&h));
    assert_eq!(
        h.goal.current.as_ref().unwrap().turns,
        3,
        "{:#?}",
        lines(&h)
    );
    assert!(
        has(&h, govrun_native::goal::UNCONFIRMED),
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

/// The owner's case end to end: a goal with no check that goes on while
/// the other side moves. The agent looks, waits, looks again, claims
/// too early, you say no with the game still on, the outside state
/// reaches the end, it claims again, you say yes.
#[test]
fn a_goal_without_a_check_waits_for_the_other_side_and_ends_only_on_your_yes() {
    let r = rig("");
    let board = r.ws.join("board.txt");
    std::fs::write(&board, "move 1 white\n").unwrap();
    let mut h = harness(
        &r,
        vec![
            bash("b1", "cat board.txt"),
            tool("w1", "wait", json!({"seconds": 1})),
            bash("b2", "cat board.txt"),
            tool(
                "g1",
                "goal_done",
                json!({"evidence": "the game is under way"}),
            ),
            text("Your move."),
            // Turn 2, after your no.
            bash("b3", "cat board.txt"),
            tool(
                "g2",
                "goal_done",
                json!({"evidence": "board.txt says checkmate"}),
            ),
            text("Game over."),
        ],
        false,
    );
    // The other player moves while the agent waits.
    let mover = {
        let board = board.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::write(board, "move 2 black\n").unwrap();
        })
    };
    slash(&mut h, "/goal play until the game ends");
    mover.join().unwrap();
    let ask = h.pane.ask.clone().expect("goal met? after the early claim");
    assert_eq!(ask.summary, "goal met? play until the game ends");
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter().any(|m| m.contains("move 2 black")),
        "the second look saw the move: {seen:#?}"
    );
    // The game goes on: no. Then the end condition happens outside.
    std::fs::write(&board, "checkmate\n").unwrap();
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    // `what is missing?` follows the no: Enter alone skips it.
    key(&mut h, crossterm::event::KeyCode::Enter);
    let ask = h
        .pane
        .ask
        .clone()
        .expect("goal met? after the second claim");
    h.answer(&ask.ask_id, true);
    h.settle(WAIT);
    assert_eq!(state(&h), Some(State::Met), "{:#?}", lines(&h));
    assert!(
        has(&h, "goal met · confirmed by you · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    let turns = h.goal.current.as_ref().unwrap().turns;
    assert!(turns <= govrun_native::goal::DEFAULT_MAX_TURNS);
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|m| m.contains("not met · you said it is not met yet · continue")),
        "{seen:#?}"
    );
    let (events, _) = finish(h);
    // No turn ran the project's tests; every command was a look at the
    // board.
    let commands: Vec<String> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ToolCall {
                command: Some(c), ..
            } => Some(c.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(commands.len(), 3, "{commands:#?}");
    assert!(
        commands.iter().all(|c| c == "cat board.txt"),
        "{commands:#?}"
    );
    // Nothing was asked of the gate, so nothing was answered for you.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.kind, EventKind::Ask { .. }))
    );
    // The audit holds each step, in order.
    let flags = goal_flags(&events);
    let order = [
        "user · session · goal · set · play until the game ends",
        "harness · session · goal · asked you: goal met?",
        "user · session · goal · goal met? no",
        "harness · session · goal · continue · turn 2 of 20 · you said it is not met yet",
        "harness · session · goal · asked you: goal met?",
        "user · session · goal · goal met? yes",
        "end · met · confirmed by you",
    ];
    let mut at = 0;
    for want in order {
        let i = flags[at..]
            .iter()
            .position(|f| f.contains(want))
            .unwrap_or_else(|| panic!("{want} after {at} in {flags:#?}"));
        at += i + 1;
    }
}

#[test]
fn wait_never_satisfies_a_check_and_a_checked_goal_never_asks_you() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            tool("w1", "wait", json!({"seconds": 1})),
            text("Waited."),
            text("Still waiting."),
        ],
        false,
    );
    slash(
        &mut h,
        "/goal make done.txt --check \"test -e done.txt\" --max-turns 2",
    );
    assert!(
        h.pane.ask.is_none(),
        "a goal with a check never asks goal met?"
    );
    assert_eq!(state(&h), Some(State::Stopped), "{:#?}", lines(&h));
    assert!(
        has(&h, "goal stopped · max-turns 2 · 2 turns"),
        "{:#?}",
        lines(&h)
    );
    // `goal_done` is not even offered with a check.
    assert!(
        r.tools
            .lock()
            .unwrap()
            .iter()
            .all(|t| !t.iter().any(|n| n == "goal_done"))
    );
}

#[test]
fn arguments_not_accepted_are_plain_on_the_row_for_the_model_and_in_the_audit() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            tool(
                "g1",
                "goal_done",
                json!({"reason": "sk-live-SECRETVALUE1234"}),
            ),
            tool("g2", "goal_done", json!({"evidence": "   "})),
            text("ok"),
        ],
        false,
    );
    slash(&mut h, "/goal finish the game --max-turns 1");
    let rows: Vec<String> = h
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Tool(t) if t.tool == "goal_done" => Some(t.outcome.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 2, "{rows:#?}");
    for r in &rows {
        assert!(r.starts_with("error: arguments not accepted"), "{r}");
        assert!(!r.contains("BadInput") && !r.contains("SECRET"), "{r}");
    }
    assert!(rows[1].contains("evidence is empty"), "{rows:#?}");
    let seen = r.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|m| !m.contains("SECRETVALUE")), "{seen:#?}");
    assert!(seen.iter().any(|m| m.contains("evidence")), "{seen:#?}");
    let (events, _) = finish(h);
    let refused: Vec<(String, String)> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ToolCallRepair {
                tool,
                how,
                repaired: false,
            } => Some((tool.clone(), how.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 2, "both are in the audit: {refused:#?}");
    assert!(
        refused
            .iter()
            .all(|(t, h)| t == "goal_done" && !h.contains("SECRET"))
    );
    assert!(
        refused[1]
            .1
            .starts_with("arguments not accepted: evidence is empty"),
        "{refused:#?}"
    );
}

#[test]
fn a_queued_goal_with_no_check_ends_on_the_agents_word_and_never_hangs_on_a_question() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![text("Tidied."), goal_done("g1"), text("Recorded.")],
        false,
    );
    slash(&mut h, "/queue tidy --goal tidy the README");
    slash(&mut h, "/queue start");
    // Nobody is at the keys in a queue run: no `goal met?`.
    assert!(h.pane.ask.is_none(), "{:?}", h.pane.ask);
    assert_eq!(h.queue.tasks[0].state, govrun_native::queue::State::Done);
    assert!(has(&h, "goal met on the agent's word"), "{:#?}", lines(&h));
    let (events, _) = finish(h);
    assert!(
        goal_flags(&events)
            .iter()
            .any(|f| f.contains("end · met on the agent's word"))
    );
}

#[test]
fn a_refused_argument_value_never_reaches_the_row_or_the_audit_but_the_hint_reaches_the_model() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            tool("c1", "glob", json!({"pattern": "sk-live-X["})),
            tool("c2", "job", json!({"action": "sk-live-Y"})),
            tool("c3", "remember", json!({"kind": "bogus-kind", "text": "x"})),
            text("ok"),
        ],
        false,
    );
    h.act(PaneAction::Submit("look".into()));
    h.settle(WAIT);
    let rows: Vec<String> = h
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            // The error line under the row (a glob's own pattern is its
            // subject, as for every glob, and is not the error).
            Item::Tool(t) => Some(format!("{} {}", t.tool, t.outcome)),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 3, "{rows:#?}");
    for row in &rows {
        assert!(
            !row.contains("sk-live-X") && !row.contains("sk-live-Y"),
            "{row}"
        );
        assert!(row.contains("arguments not accepted"), "{row}");
    }
    // The model gets the tool's own guidance.
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|m| m.contains("use decision, location, gotcha, command or preference")),
        "{seen:#?}"
    );
    assert!(
        seen.iter().any(|m| m.contains("start, read, stop or list")),
        "{seen:#?}"
    );
    let (events, _) = finish(h);
    // The audit's error words: the call rows' errors and the refusals.
    for e in &events {
        let words = match &e.kind {
            EventKind::ToolCall { error: Some(w), .. } => w.clone(),
            EventKind::ToolCallRepair { how, .. } => how.clone(),
            _ => continue,
        };
        assert!(
            !words.contains("sk-live-X") && !words.contains("sk-live-Y"),
            "{words}"
        );
    }
}

#[test]
fn a_goal_turn_that_ended_while_waiting_is_not_a_failure_and_never_stuck() {
    // The chess case: each turn waits and looks, the other player has not
    // moved, and the turn ends. That is not the same failure three times.
    let r = rig("");
    let mut script = Vec::new();
    for i in 0..3 {
        script.push(tool(&format!("w{i}"), "wait", json!({"seconds": 1})));
        script.push(text("White has not moved yet."));
    }
    let mut h = harness(&r, script, false);
    slash(&mut h, "/goal play chess as Black --max-turns 4");
    h.settle(WAIT);
    assert!(
        has(&h, "goal stopped · max-turns 4 · 4 turns"),
        "{:#?}",
        lines(&h)
    );
    assert!(!has(&h, "stuck"), "{:#?}", lines(&h));
    assert!(
        has(&h, "goal 1/4 · still waiting · continue"),
        "{:#?}",
        lines(&h)
    );
    let seen = r.seen.lock().unwrap().clone();
    let next = &seen[2];
    assert!(
        next.contains(
            "goal: play chess as Black · still waiting · that is fine: keep waiting and looking · continue"
        ),
        "{next}"
    );
    assert!(!next.contains("not met"), "{next}");
    assert!(next.contains("call wait and look again"), "{next}");
    assert!(next.contains("one cheap look per wait"), "{next}");
    // A turn that did not wait reads as before.
    assert!(
        seen.iter()
            .all(|m| !m.contains("goal_done not called") || !m.contains("still waiting")),
        "{seen:#?}"
    );
}

#[test]
fn with_review_on_a_claim_is_put_to_the_decision_model_and_you_still_decide() {
    // The checkpoint is off: today you confirm the claim. Review on: the
    // decision model's verdict is shown first; the goal still ends only on
    // your yes.
    let r = rig(&format!("{USER_MODEL}checkpoint = false\nreview = true\n"));
    *r.levels.lock().unwrap() = VecDeque::from(vec!["done".to_string()]);
    let mut h = harness(&r, vec![goal_done("g1"), text("Claimed.")], false);
    slash(&mut h, "/goal tidy the README");
    assert!(
        has(&h, "checkpoint: done against the task → done"),
        "the verdict is shown: {:#?}",
        lines(&h)
    );
    let ask = h.pane.ask.clone().expect("goal met? is still asked");
    assert_eq!(ask.summary, "goal met? tidy the README");
    assert_eq!(
        state(&h),
        Some(State::Running),
        "a top verdict ends nothing"
    );
    h.answer(&ask.ask_id, true);
    h.settle(WAIT);
    assert!(has(&h, "goal met · confirmed by you"), "{:#?}", lines(&h));

    // Review off, checkpoint off: no verdict, as today.
    let r = rig(&format!("{USER_MODEL}checkpoint = false\n"));
    let mut h = harness(&r, vec![goal_done("g1"), text("Claimed.")], false);
    slash(&mut h, "/goal tidy the README");
    assert!(!has(&h, "checkpoint:"), "{:#?}", lines(&h));
    assert!(h.pane.ask.is_some());
}

// ---- after `no`: what is missing ----------------------------------------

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
        let a = h.pane.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(c),
            crossterm::event::KeyModifiers::NONE,
        ));
        h.act(a);
    }
}

/// A goal with no check, its claim answered `no`: the missing prompt.
fn said_no(r: &Rig) -> Harness {
    let mut h = harness(
        r,
        vec![goal_done("g1"), text("Claimed."), text("Working on it.")],
        false,
    );
    slash(&mut h, "/goal tidy the README");
    let ask = h.pane.ask.clone().expect("goal met? is asked");
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    h
}

fn continue_message(r: &Rig) -> String {
    let seen = r.seen.lock().unwrap().clone();
    seen.iter()
        .find(|m| m.contains("not met · you said it is not met yet · continue"))
        .cloned()
        .unwrap_or_else(|| panic!("{seen:#?}"))
}

#[test]
fn after_no_the_line_you_type_goes_into_the_continue_message() {
    let r = rig("");
    let mut h = said_no(&r);
    let ask = h.pane.ask.clone().expect("the missing prompt");
    assert_eq!(ask.summary, "what is missing?");
    let calls = r.seen.lock().unwrap().len();
    h.settle(Duration::from_millis(300));
    assert_eq!(
        r.seen.lock().unwrap().len(),
        calls,
        "nothing runs while it waits"
    );
    type_text(&mut h, "the install section still names the old flag");
    key(&mut h, crossterm::event::KeyCode::Enter);
    assert!(h.pane.ask.is_none());
    let next = continue_message(&r);
    assert!(
        next.contains("the install section still names the old flag"),
        "{next}"
    );
    assert!(next.contains("The user says what is missing:"), "{next}");
    assert_ne!(state(&h), Some(State::Met), "your words never end it");
}

#[test]
fn after_no_enter_alone_skips_and_the_goal_goes_on_as_today() {
    let r = rig("");
    let mut h = said_no(&r);
    assert_eq!(
        h.pane.ask.as_ref().map(|a| a.summary.as_str()),
        Some("what is missing?")
    );
    key(&mut h, crossterm::event::KeyCode::Enter);
    assert!(h.pane.ask.is_none());
    let next = continue_message(&r);
    assert!(!next.contains("what is missing"), "{next}");
    assert!(!next.contains("The user says"), "{next}");
}

#[test]
fn after_no_esc_skips_and_a_long_line_is_capped_and_cleaned() {
    let r = rig("");
    let mut h = said_no(&r);
    key(&mut h, crossterm::event::KeyCode::Esc);
    assert!(h.pane.ask.is_none());
    let next = continue_message(&r);
    assert!(!next.contains("The user says"), "{next}");
    drop(h);

    // Capped at 300 characters, control characters dropped.
    let r = rig("");
    let mut h = said_no(&r);
    let long = format!("{}\u{7}{}", "x".repeat(200), "y".repeat(200));
    type_text(&mut h, &long);
    key(&mut h, crossterm::event::KeyCode::Enter);
    let next = continue_message(&r);
    let line = next
        .split("\\n")
        .find(|l| l.contains("The user says"))
        .unwrap_or_else(|| panic!("{next}"));
    assert!(
        !line.contains('\u{7}') && !line.contains("\\u0007"),
        "{line}"
    );
    assert!(line.matches('y').count() < 200, "{line}");
    assert!(line.contains(&"x".repeat(200)), "{line}");
}

#[test]
fn a_new_turn_ends_the_missing_prompt_and_is_never_taken_as_the_reason() {
    let r = rig("");
    let mut h = said_no(&r);
    assert!(h.pane.ask.is_some());
    // A turn starts some other way (a queued line, the phone): the prompt
    // ends, and that line is a message, not the reason.
    h.submit("also bump the version");
    h.settle(WAIT);
    assert!(
        h.pane
            .ask
            .as_ref()
            .is_none_or(|a| a.summary != "what is missing?"),
        "the prompt is gone"
    );
    let seen = r.seen.lock().unwrap().clone();
    assert!(
        seen.iter().all(|m| !m.contains("The user says")),
        "{seen:#?}"
    );
}

#[test]
fn a_slash_line_at_the_missing_prompt_runs_as_the_command() {
    // `/goal off`: the prompt ends and the goal stops; nothing is sent.
    let r = rig("");
    let mut h = said_no(&r);
    let calls = r.seen.lock().unwrap().len();
    type_text(&mut h, "/goal off");
    key(&mut h, crossterm::event::KeyCode::Enter);
    assert!(h.pane.ask.is_none(), "the prompt is gone");
    assert_ne!(state(&h), Some(State::Running), "{:#?}", lines(&h));
    assert_eq!(r.seen.lock().unwrap().len(), calls, "no continue message");
    drop(h);

    // `/clear`: runs as the command, never reaches the agent as words.
    let r = rig("");
    let mut h = said_no(&r);
    type_text(&mut h, "/clear");
    key(&mut h, crossterm::event::KeyCode::Enter);
    assert!(
        h.pane
            .ask
            .as_ref()
            .is_none_or(|a| a.summary != "what is missing?")
    );
    let seen = r.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|m| !m.contains("/clear")), "{seen:#?}");
    assert!(
        !lines(&h)
            .iter()
            .any(|l| l.contains("\"what is missing?\" → /clear")),
        "{:#?}",
        lines(&h)
    );
}
