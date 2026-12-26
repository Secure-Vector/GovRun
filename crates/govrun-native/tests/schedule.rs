//! `/schedule-task` end to end with a scripted provider (no network):
//! a due schedule sends its prompt as an ordinary user turn when the
//! session is idle, skips ticks while it is busy, never answers an ask,
//! and stops at its limits. Time is driven through the pane's clock
//! override; nothing sleeps for the schedule.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Finish, Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);
/// A script entry that makes the provider fail.
const FAIL: &str = "<fail>";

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
        if next.model == FAIL {
            return Err(ProviderError::BadRequest("scripted failure".into()));
        }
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

fn fail() -> Response {
    Response {
        model: FAIL.to_string(),
        ..text("")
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
    tool(id, "bash", json!({"command": command}))
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    user: std::path::PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    tools: Arc<Mutex<Vec<Vec<String>>>>,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    std::fs::create_dir_all(dir.path().join("other").join(".govrun")).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let user = dir.path().join("config.toml");
    std::fs::write(&user, "").unwrap();
    Rig {
        _dir: dir,
        ws,
        audit,
        user,
        seen: Arc::default(),
        tools: Arc::default(),
    }
}

fn harness(r: &Rig, script: Vec<Response>, enforce: bool) -> Harness {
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
    let mut h = govrun_native::prepare(s).unwrap();
    h.pane.now_override = Some(Instant::now());
    h
}

fn slash(h: &mut Harness, cmd: &str) {
    h.act(PaneAction::Slash(cmd.into()));
    h.settle(WAIT);
}

/// Moves the session's clock on by `secs` and lets it act.
fn later(h: &mut Harness, secs: u64) {
    let now = h.pane.now();
    h.pane.now_override = Some(now + Duration::from_secs(secs));
    h.pump();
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

/// The user turns in the transcript.
fn users(h: &Harness) -> Vec<String> {
    h.pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::User(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn flags(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "schedule" => Some(what.clone()),
            _ => None,
        })
        .collect()
}

fn finish(h: Harness) -> Vec<Event> {
    h.finish_with_receipt(Finish::Completed, Duration::from_secs(10))
        .0
}

fn clock() -> &'static str {
    govrun_tui::glyph("⏱", "sched")
}

fn calls(r: &Rig) -> usize {
    r.seen.lock().unwrap().len()
}

#[test]
fn a_due_schedule_sends_its_prompt_as_a_user_turn_marked_and_audited() {
    let r = rig();
    let mut h = harness(&r, vec![text("Moved e4."), text("Moved d4.")], false);
    slash(&mut h, "/budget 5");
    slash(
        &mut h,
        "/schedule-task every 5s check the board and  make a move",
    );
    assert!(
        has(
            &h,
            "scheduled #1 · every 5s · first run in 5s · stops after 200 runs or at the budget · /schedule-task stop 1"
        ),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(calls(&r), 0, "nothing runs before it is due");
    assert_eq!(
        h.pane.schedule_tag.as_deref(),
        Some(&*format!("{} #1 in 5s", clock()))
    );
    later(&mut h, 4);
    assert_eq!(calls(&r), 0);
    later(&mut h, 1);
    assert_eq!(calls(&r), 1);
    // The user's own text, unchanged, as a user turn, marked before it.
    assert!(r.seen.lock().unwrap()[0].contains("check the board and  make a move"));
    assert_eq!(users(&h), vec!["check the board and  make a move"]);
    assert!(
        has(&h, &format!("{} scheduled #1 · run 1", clock())),
        "{:#?}",
        lines(&h)
    );
    // The interval runs from the end of the turn.
    assert_eq!(
        h.pane.schedule_tag.as_deref(),
        Some(&*format!("{} #1 in 5s", clock()))
    );
    later(&mut h, 5);
    assert_eq!(calls(&r), 2);
    assert!(has(&h, &format!("{} scheduled #1 · run 2", clock())));
    let events = finish(h);
    let f = flags(&events);
    assert!(
        f.iter().any(|w| w.starts_with(
            "user · session · schedule · set #1 · every 5s · max 200 runs · check the board"
        )),
        "{f:#?}"
    );
    for run in [1, 2] {
        let what = format!("harness · session · schedule · #1 · run {run} · every 5s");
        let at = events
            .iter()
            .position(|e| matches!(&e.kind, EventKind::Flag { rule, what: w, .. } if rule == "schedule" && *w == what))
            .unwrap_or_else(|| panic!("{what} in {f:#?}"));
        // The flag comes before the scheduled turn's model call.
        assert!(
            events[at..]
                .iter()
                .any(|e| matches!(e.kind, EventKind::ModelCall { .. })),
            "a model call after {what}"
        );
        // The row reads back as an audit line, by a reader that knows
        // nothing of schedules (an ordinary flag row).
        let line = serde_json::to_string(&events[at]).unwrap();
        let back: Event = serde_json::from_str(&line).unwrap();
        assert!(matches!(back.kind, EventKind::Flag { .. }));
    }
}

#[test]
fn a_busy_tick_is_skipped_and_an_ask_pauses_the_schedule() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let mut h = harness(&r, vec![bash("c1", "rm -rf build"), text("Left it.")], true);
    slash(&mut h, "/schedule-task every 5s look at the board");
    // A typed turn asks; the schedule waits behind it.
    h.act(PaneAction::Submit("clean the build".into()));
    h.settle(WAIT);
    let ask = h.pane.ask.clone().expect("an ask waits");
    let before = calls(&r);
    later(&mut h, 60);
    assert_eq!(calls(&r), before, "no turn while the ask waits");
    assert!(h.pane.ask.is_some(), "nothing answered the ask");
    assert_eq!(
        h.pane.schedule_tag.as_deref(),
        Some(&*format!("{} #1 paused · ask open", clock()))
    );
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    h.pump();
    let after = calls(&r);
    // Skipped, never queued: the next one is 5 s from the last busy look.
    later(&mut h, 4);
    assert_eq!(calls(&r), after);
    later(&mut h, 1);
    assert_eq!(calls(&r), after + 1);
    assert_eq!(users(&h), vec!["clean the build", "look at the board"]);
}

/// The ask a run raises for `rm -rf build`, typed or scheduled.
fn ask_for(scheduled: bool) -> (String, String, String, Option<String>, bool) {
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let mut h = harness(&r, vec![bash("c1", "rm -rf build"), text("ok")], true);
    if scheduled {
        slash(&mut h, "/schedule-task in 5s clean the build");
        later(&mut h, 5);
    } else {
        h.act(PaneAction::Submit("clean the build".into()));
        h.settle(WAIT);
    }
    let ask = h.pane.ask.clone().expect("an ask waits");
    // It keeps waiting: nothing answers it on the schedule's behalf.
    later(&mut h, 30);
    let still = h.pane.ask.as_ref().map(|a| a.ask_id.clone()) == Some(ask.ask_id.clone());
    assert!(r.ws.join("build").exists());
    h.answer(&ask.ask_id, false);
    h.settle(WAIT);
    let events = finish(h);
    let asked = events
        .iter()
        .any(|e| matches!(&e.kind, EventKind::Ask { .. }));
    assert!(asked, "the ask is in the audit");
    (ask.tool, ask.subject, ask.summary, ask.reason, still)
}

#[test]
fn a_scheduled_turns_risky_call_asks_exactly_as_a_typed_one() {
    let typed = ask_for(false);
    let scheduled = ask_for(true);
    assert_eq!(typed, scheduled);
    assert!(scheduled.4, "the ask still waits 30 s later");
}

#[test]
fn ctrl_c_pauses_the_schedule_and_resume_starts_it_again() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let mut h = harness(&r, vec![bash("c1", "rm -rf build")], true);
    slash(&mut h, "/schedule-task every 5s tidy up");
    later(&mut h, 5);
    assert!(h.pane.ask.is_some());
    h.act(PaneAction::Cancel);
    let until = Instant::now() + WAIT;
    while h.pane.running && Instant::now() < until {
        h.pump_wait(Duration::from_millis(20));
    }
    h.settle(WAIT);
    assert!(
        has(
            &h,
            "schedule #1 paused · stopped by you · /schedule-task resume 1 starts it again"
        ),
        "{:#?}",
        lines(&h)
    );
    let n = calls(&r);
    later(&mut h, 60);
    assert_eq!(calls(&r), n, "paused: no more runs");
    assert_eq!(
        h.pane.schedule_tag.as_deref(),
        Some(&*format!("{} #1 paused", clock()))
    );
    slash(&mut h, "/schedule-task resume 1");
    assert!(has(&h, "schedule #1 resumed · next run in 5s"));
    later(&mut h, 5);
    assert_eq!(calls(&r), n + 1);
    let f = flags(&finish(h));
    assert!(
        f.iter().any(|w| w.contains("#1 · paused: stopped by you")),
        "{f:#?}"
    );
    assert!(
        f.iter()
            .any(|w| w == "user · session · schedule · resume #1"),
        "{f:#?}"
    );
}

#[test]
fn a_budget_with_no_room_for_the_next_call_pauses_truthfully() {
    // $0.001 is not reached, but no call fits in it.
    let r = rig();
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/budget 0.001");
    slash(&mut h, "/schedule-task every 5s spend");
    later(&mut h, 5);
    later(&mut h, 5);
    assert!(
        has(
            &h,
            "schedule #1 paused · the budget leaves no room for the next call · /budget <usd>, then /schedule-task resume 1"
        ),
        "{:#?}",
        lines(&h)
    );
    assert_eq!(calls(&r), 0, "no call was sent");
}

#[test]
fn it_pauses_at_the_budget_and_after_three_failed_turns() {
    let r = rig();
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/schedule-task every 5s spend");
    later(&mut h, 5);
    // A run has spent; a limit under that spend is reached (a limit
    // above it that no call fits in pauses with its own words, below).
    assert!(calls(&r) > 0);
    slash(&mut h, "/budget 0.000001");
    later(&mut h, 5);
    later(&mut h, 5);
    assert!(
        has(
            &h,
            "schedule #1 paused · session budget reached · /budget <usd>, then /schedule-task resume 1"
        ),
        "{:#?}",
        lines(&h)
    );
    let n = calls(&r);
    later(&mut h, 60);
    assert_eq!(calls(&r), n);

    let r = rig();
    let mut h = harness(&r, vec![fail(), fail(), fail(), fail()], false);
    slash(&mut h, "/schedule-task every 5s try");
    for _ in 0..3 {
        later(&mut h, 5);
    }
    assert!(
        has(
            &h,
            "schedule #1 paused · 3 failed turns in a row · /schedule-task resume 1 starts it again"
        ),
        "{:#?}",
        lines(&h)
    );
    let n = calls(&r);
    later(&mut h, 60);
    assert_eq!(calls(&r), n);
}

#[test]
fn list_stop_and_the_limits() {
    let r = rig();
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/schedule-task");
    assert!(has(
        &h,
        "schedule: none · /schedule-task every 5m <prompt> adds one"
    ));
    slash(&mut h, "/schedule-task every 4s x");
    assert!(has(&h, "schedule: 4s is too short; the shortest is 5s"));
    slash(&mut h, "/schedule-task whenever x");
    assert!(has(&h, govrun_native::schedule::USAGE));
    slash(&mut h, "/schedule-task every 10m --times 3 look");
    slash(&mut h, "/schedule-task at 07:15 standup");
    assert!(has(&h, "scheduled #2 · once at 07:15 · first run in "));
    slash(&mut h, "/schedule-task list");
    assert!(
        has(&h, "  #1  every 10m  next in 10m  runs 0/3  look"),
        "{:#?}",
        lines(&h)
    );
    assert!(has(&h, "  #2  at 07:15  next in "));
    for i in 3..=5 {
        slash(&mut h, &format!("/schedule-task in 1h t{i}"));
    }
    slash(&mut h, "/schedule-task in 1h t6");
    assert!(has(
        &h,
        "schedule: 5 already, the most a session holds · /schedule-task stop <id> makes room"
    ));
    slash(&mut h, "/schedule-task stop 2");
    assert!(has(&h, "schedule #2 stopped"));
    slash(&mut h, "/schedule-task stop 2");
    assert!(has(
        &h,
        "schedule #2: no such schedule · /schedule-task list"
    ));
    slash(&mut h, "/schedule-task stop all");
    assert!(has(&h, "schedule: 4 stopped"));
    assert_eq!(h.pane.schedule_tag, None);
    later(&mut h, 4000);
    assert_eq!(calls(&r), 0);
}

#[test]
fn clear_and_cd_drop_the_schedules_and_rewind_keeps_them() {
    let r = rig();
    let mut h = harness(&r, vec![text("a")], false);
    slash(&mut h, "/schedule-task every 5s x");
    slash(&mut h, "/clear");
    assert!(h.schedule.list.is_empty());
    assert_eq!(h.pane.schedule_tag, None);
    assert!(
        has(&h, "schedule: 1 dropped with the old session"),
        "{:#?}",
        lines(&h)
    );

    // `/rewind` keeps them (it keeps the session, as it keeps `/goal`).
    let r = rig();
    let mut h = harness(&r, vec![text("a"), text("b")], false);
    h.act(PaneAction::Submit("first".into()));
    h.settle(WAIT);
    slash(&mut h, "/schedule-task every 5s x");
    slash(&mut h, "/rewind 1");
    assert_eq!(h.schedule.list.len(), 1);

    // `/cd` starts a new session: they go.
    let r = rig();
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/schedule-task every 5s x");
    slash(&mut h, "/cd ../other");
    let ask = h.pane.ask.clone().expect("the /cd question");
    h.act(PaneAction::Answer {
        ask_id: ask.ask_id,
        allow: true,
    });
    h.settle(WAIT);
    assert!(h.schedule.list.is_empty());
    assert_eq!(h.pane.schedule_tag, None);
}

fn offered(r: &Rig, call: usize, tool: &str) -> bool {
    r.tools.lock().unwrap()[call].iter().any(|t| t == tool)
}

#[test]
fn the_agent_stops_its_schedule_with_schedule_done_offered_only_then() {
    let r = rig();
    let mut h = harness(
        &r,
        vec![
            text("typed answer"),
            tool(
                "d1",
                "schedule_done",
                json!({"reason": "checkmate, white wins"}),
            ),
            text("Game over."),
        ],
        false,
    );
    h.act(PaneAction::Submit("hello".into()));
    h.settle(WAIT);
    assert!(!offered(&r, 0, "schedule_done"), "not in a typed turn");
    assert!(offered(&r, 0, "wait"));
    slash(&mut h, "/schedule-task every 5s look at the board");
    later(&mut h, 5);
    assert!(
        offered(&r, 1, "schedule_done"),
        "offered in a scheduled turn"
    );
    assert!(
        has(
            &h,
            "scheduled #1 stopped by the agent · checkmate, white wins"
        ),
        "{:#?}",
        lines(&h)
    );
    assert!(h.schedule.list.is_empty());
    assert_eq!(h.pane.schedule_tag, None);
    let n = calls(&r);
    later(&mut h, 60);
    assert_eq!(calls(&r), n);
    // The next typed turn no longer offers it.
    h.act(PaneAction::Submit("again".into()));
    h.settle(WAIT);
    assert!(!offered(&r, n, "schedule_done"));
    let f = flags(&finish(h));
    assert!(
        f.iter().any(|w| w
            == "agent · session · schedule · #1 · stopped by the agent · checkmate, white wins"),
        "{f:#?}"
    );
}

#[test]
fn wait_sleeps_inside_the_turn_is_audited_and_ctrl_c_ends_it_at_once() {
    let r = rig();
    let mut h = harness(
        &r,
        vec![
            tool("w1", "wait", json!({"seconds": 1})),
            text("looked again"),
        ],
        true,
    );
    let t = Instant::now();
    h.act(PaneAction::Submit("wait a moment".into()));
    h.settle(WAIT);
    assert!(t.elapsed() >= Duration::from_secs(1));
    assert!(h.pane.ask.is_none(), "wait never asks");
    let events = finish(h);
    // Recorded like any call: its start (the gate's `todo` kind, named
    // `wait` in the subject) and its finished row.
    let at = events
        .iter()
        .position(|e| matches!(&e.kind, EventKind::ToolCallStarted { summary, subject, .. } if summary == "waiting 1s" && subject.starts_with("wait")))
        .expect("the wait's started row");
    assert!(
        events[at..]
            .iter()
            .any(|e| matches!(&e.kind, EventKind::ToolCall { error: None, .. }))
    );

    let r = rig();
    let mut h = harness(&r, vec![tool("w1", "wait", json!({"seconds": 60}))], false);
    h.act(PaneAction::Submit("wait long".into()));
    let until = Instant::now() + Duration::from_secs(5);
    while !h
        .pane
        .items
        .iter()
        .any(|i| matches!(i, Item::Tool(t) if t.tool == "wait"))
        && Instant::now() < until
    {
        h.pump_wait(Duration::from_millis(20));
    }
    let t = Instant::now();
    h.act(PaneAction::Cancel);
    while h.pane.running && Instant::now() < t + WAIT {
        h.pump_wait(Duration::from_millis(20));
    }
    assert!(
        t.elapsed() < Duration::from_secs(10),
        "Ctrl-C ends the wait"
    );
}

#[test]
fn with_no_budget_the_confirmation_says_so_and_session_end_drops_the_schedules() {
    let r = rig();
    let mut h = harness(&r, vec![], false);
    slash(&mut h, "/schedule-task every 5s look");
    assert!(
        has(
            &h,
            "scheduled #1 · every 5s · first run in 5s · stops after 200 runs · no budget set · /budget <usd> sets one · /schedule-task stop 1"
        ),
        "{:#?}",
        lines(&h)
    );
    let f = flags(&finish(h));
    assert!(
        f.iter()
            .any(|w| w == "harness · session · schedule · dropped 1 · session end"),
        "{f:#?}"
    );
}

#[test]
fn a_scheduled_turn_that_did_not_start_leaves_schedule_done_unoffered() {
    let r = rig();
    let mut h = harness(&r, vec![text("spent"), text("typed")], false);
    // Spend first, then set a budget below what was spent: the budget is
    // reached before the scheduled turn (a budget set first stops the
    // first call before it is sent).
    h.act(PaneAction::Submit("spend it".into()));
    h.settle(WAIT);
    slash(&mut h, "/budget 0.000001");
    slash(&mut h, "/schedule-task in 5s look");
    later(&mut h, 5);
    let n = calls(&r);
    assert_eq!(n, 1, "the budget kept it from starting");
    slash(&mut h, "/budget off");
    h.act(PaneAction::Submit("typed now".into()));
    h.settle(WAIT);
    assert_eq!(calls(&r), 2);
    assert!(
        !offered(&r, 1, "schedule_done"),
        "a typed turn never offers it"
    );
}
