//! The task queue end to end with a scripted provider (no network):
//! `/queue` commands, a queue run in order with asks and stop, the
//! headless `govrun run --queue`, and the session link on `TaskStarted`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{HarnessArgs, ProviderFactory, Setup, Step, run_child_with};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

/// Answers from a script, then `done`; records the last message of every
/// call.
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
            .push(format!("{:?}", req.messages.last()));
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

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    seen: Arc<Mutex<Vec<String>>>,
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
        seen: Arc::default(),
    }
}

fn factory(r: &Rig, script: Vec<Response>) -> ProviderFactory {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let seen = r.seen.clone();
    Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
            seen: seen.clone(),
        }) as Arc<dyn Provider>)
    })
}

fn setup(r: &Rig, script: Vec<Response>, enforce: bool) -> Setup {
    let mut s = Setup::new(
        HarnessArgs {
            cwd: r.ws.clone(),
            enforce,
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

fn infos(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Info(l) => Some(l.clone()),
            _ => None,
        })
        .collect()
}

/// The notices under the status line, oldest first.
fn notices(p: &govrun_native::PaneState) -> Vec<String> {
    p.notices.iter().map(|n| n.text.clone()).collect()
}

fn queue_flags(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "queue" => Some(what.clone()),
            _ => None,
        })
        .collect()
}

fn input(s: &str) -> Step {
    Step::Input(s.to_string())
}

#[test]
fn queue_add_list_drop_and_clear_are_shown_and_audited() {
    let r = rig();
    let out = run_child_with(
        setup(&r, vec![], false),
        vec![
            input("/queue"),
            input("/queue fix the parser"),
            input("/queue write the docs"),
            input("/queue bump the version"),
            input("/queue"),
            input("/queue drop 2"),
            input("/queue drop 7"),
            input("/queue"),
            input("/queue clear"),
            input("/queue"),
        ],
    )
    .unwrap();
    let info = infos(&out.pane.items);
    let want = [
        "queue: added task 1 · /queue start runs the queue",
        "queue: added task 3 · /queue start runs the queue",
        "queue · 3 tasks · idle",
        "   1  waiting  fix the parser",
        "   2  waiting  write the docs",
        "   3  waiting  bump the version",
        "queue: dropped task 2",
        "queue: no task 7",
        "queue · 2 tasks · idle",
        "   2  waiting  bump the version",
        "queue: cleared 2 tasks",
    ];
    for w in want {
        assert!(info.iter().any(|l| l == w), "{w:?} not in {info:#?}");
    }
    // An empty queue is a notice, twice (before the adds, after the
    // clear), never a transcript line.
    let said = notices(&out.pane);
    assert_eq!(
        said.iter()
            .filter(|l| *l == "queue: empty · /queue <task> adds one")
            .count(),
        2,
        "{said:#?}"
    );
    assert!(
        !info.iter().any(|l| l.starts_with("queue: empty")),
        "{info:#?}"
    );
    assert_eq!(
        queue_flags(&out.events),
        vec![
            "user · session · queue · added task 1",
            "user · session · queue · added task 2",
            "user · session · queue · added task 3",
            "user · session · queue · dropped task 2",
            "user · session · queue · cleared 2",
        ]
    );
    // No turn ran.
    assert!(r.seen.lock().unwrap().is_empty());
}

#[test]
fn start_runs_each_task_as_its_own_turn_in_order_and_shows_the_receipt() {
    let r = rig();
    let out = run_child_with(
        setup(
            &r,
            vec![text("A done"), text("B done"), text("C done")],
            false,
        ),
        vec![
            input("/queue first task alpha"),
            input("/queue second task beta"),
            input("/queue third task gamma"),
            input("/queue start"),
        ],
    )
    .unwrap();
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:#?}");
    for (i, word) in ["alpha", "beta", "gamma"].iter().enumerate() {
        assert!(seen[i].contains(word), "{i}: {}", seen[i]);
    }
    // Three turns: one model call each.
    let calls = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ModelCall { .. }))
        .count();
    assert_eq!(calls, 3);
    let info = infos(&out.pane.items);
    for l in [
        "queue: started · 3 waiting · /queue stop stops after the current task",
        "queue · task 1 of 3 · first task alpha",
        "queue · task 1 of 3 done",
        "queue · task 3 of 3 done",
    ] {
        assert!(info.iter().any(|x| x == l), "{l:?} not in {info:#?}");
    }
    // The run's end is a notice; the receipt says the rest.
    assert!(
        notices(&out.pane)
            .iter()
            .any(|x| x == "queue: finished · 3 done")
    );
    assert!(
        out.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::Receipt(..))),
        "the receipt is shown at the end of the queue"
    );
    assert!(queue_flags(&out.events).contains(&"user · session · queue · started".to_string()));
    // The quit receipt carries the queue section before `learned`.
    let lines = out.receipt.unwrap().plain(govrun_native::receipt::WIDTH);
    let at = lines
        .iter()
        .position(|l| l == "queue")
        .expect("a queue section");
    for (k, word) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let row = &lines[at + 1 + k];
        assert!(
            row.starts_with(&format!("   {}  done     ", k + 1)) && row.contains(word),
            "{row:?}"
        );
        assert!(
            row.trim_end().ends_with(|c: char| c.is_ascii_digit()),
            "{row:?}"
        );
        assert!(row.contains("  $"), "{row:?}");
    }
}

#[test]
fn an_ask_pauses_the_queue_and_stop_ends_it_after_the_current_task() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let script = vec![
        tool("c1", "bash", json!({ "command": "rm -rf build" })),
        text("Removed."),
        text("never"),
    ];
    let out = run_child_with(
        setup(&r, script, true),
        vec![
            input("/queue clean the build dir"),
            input("/queue then something else"),
            input("/queue start"),
            // The run settled at the ask: the second task has not started.
            input("/queue"),
            input("/queue stop"),
            Step::Answer(true),
        ],
    )
    .unwrap();
    let info = infos(&out.pane.items);
    assert!(
        info.iter()
            .any(|l| l == "   1  running  clean the build dir"),
        "{info:#?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "   2  waiting  then something else"),
        "{info:#?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "queue: stops after the current task")
    );
    assert!(!r.ws.join("build").exists(), "the answered call ran");
    // Two calls of the first task; the second task never ran.
    assert_eq!(r.seen.lock().unwrap().len(), 2);
    assert!(
        info.iter().any(|l| l == "queue · task 1 of 2 done"),
        "{info:#?}"
    );
    assert!(
        notices(&out.pane)
            .iter()
            .any(|l| l == "queue: finished · 1 done · 1 waiting"),
        "{info:#?}"
    );
    assert!(queue_flags(&out.events).contains(&"user · session · queue · stopped".to_string()));
}

#[test]
fn an_attached_screen_may_list_the_queue_but_not_change_it() {
    for cmd in [
        "/queue start",
        "/queue stop",
        "/queue clear",
        "/queue drop 1",
        "/queue fix it",
    ] {
        assert!(
            govrun_native::attached_refusal(&PaneAction::Slash(cmd.into())).is_some(),
            "{cmd}"
        );
    }
    assert!(govrun_native::attached_refusal(&PaneAction::Slash("/queue".into())).is_none());
}

#[test]
fn headless_queue_runs_a_file_in_order_and_prints_the_receipt() {
    let r = rig();
    let file = "# overnight\nfirst task alpha\n\n  # not this\nsecond task beta\n";
    let tasks = govrun_native::queue::parse_file(file);
    assert_eq!(tasks, vec!["first task alpha", "second task beta"]);
    let progress = Mutex::new(Vec::<String>::new());
    let out = govrun_native::run_queue(
        setup(&r, vec![text("A"), text("B")], false),
        tasks,
        &|l: &str| progress.lock().unwrap().push(l.to_string()),
    )
    .unwrap();
    assert!(out.all_done);
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].contains("alpha") && seen[1].contains("beta"));
    let p = progress.lock().unwrap().clone();
    assert!(p.iter().any(|l| l == "queue · task 1 of 2 done"), "{p:#?}");
    assert!(p.iter().any(|l| l == "queue: finished · 2 done"), "{p:#?}");
    assert!(out.lines[0].starts_with("receipt · "), "{:#?}", out.lines);
    let at = out.lines.iter().position(|l| l == "queue").unwrap();
    assert!(out.lines[at + 1].starts_with("   1  done     first task alpha  $"));
    assert!(out.lines[at + 2].starts_with("   2  done     second task beta  $"));
    // Recorded as any session: started, finished, a session log.
    assert!(matches!(
        out.events.first().map(|e| &e.kind),
        Some(EventKind::TaskStarted { .. })
    ));
}

#[test]
fn headless_queue_denies_an_ask_nobody_can_answer() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let script = vec![
        tool("c1", "bash", json!({ "command": "rm -rf build" })),
        text("Could not."),
    ];
    let progress = Mutex::new(Vec::<String>::new());
    let out = govrun_native::run_queue(
        setup(&r, script, true),
        vec!["clean the build dir".to_string()],
        &|l: &str| progress.lock().unwrap().push(l.to_string()),
    )
    .unwrap();
    assert!(r.ws.join("build").exists(), "the denied call never ran");
    let p = progress.lock().unwrap().clone();
    assert!(
        p.iter()
            .any(|l| l.starts_with("ask · ") && l.ends_with(" · denied: nobody to answer")),
        "{p:#?}"
    );
    assert_eq!(out.queue.tasks[0].state, govrun_native::queue::State::Done);
    // The audit records who denied: nobody, not the user.
    assert!(out.events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Verdict { verdict: govrun_core::VerdictKind::Deny, reason: Some(r), .. }
            if r == govrun_core::UNATTENDED_REASON
    )));
    // The receipt's decision row says so, and the denial is not yours.
    assert!(
        out.lines
            .iter()
            .any(|l| l.ends_with("→ denied: nobody to answer")),
        "{:#?}",
        out.lines
    );
    assert!(
        out.lines
            .iter()
            .any(|l| l.contains("no decision was needed")),
        "{:#?}",
        out.lines
    );
}

#[test]
fn a_resumed_run_names_its_session_and_the_receipt_gathers_it() {
    let r = rig();
    let first = run_child_with(
        setup(&r, vec![text("one")], false),
        vec![input("first visit")],
    )
    .unwrap();
    let session = first.events[0].task_id.to_string();
    match &first.events[0].kind {
        EventKind::TaskStarted { session: s, .. } => assert_eq!(s.as_deref(), Some(&*session)),
        other => panic!("{other:?}"),
    }
    let mut again = setup(&r, vec![text("two")], false);
    again.args.resume = Some(session.clone());
    let second = run_child_with(again, vec![input("second visit")]).unwrap();
    let run2 = second.events[0].task_id;
    assert_ne!(run2.to_string(), session);
    match &second.events[0].kind {
        EventKind::TaskStarted { session: s, .. } => assert_eq!(s.as_deref(), Some(&*session)),
        other => panic!("{other:?}"),
    }
    let first_id = uuid::Uuid::parse_str(&session).unwrap();
    let runs = govrun_native::receipt::session_runs(&r.audit, &session, Some(first_id)).unwrap();
    assert_eq!(runs, vec![first_id, run2]);
    // Without the written receipt, `govrun receipt` renders the newest
    // run from the audit.
    let written = govrun_native::receipt::receipt_path(&r.ws, &session).unwrap();
    let _ = std::fs::remove_file(&written);
    let lines = govrun_native::receipt::cli_lines(&r.ws, &r.audit, &session).unwrap();
    assert!(lines[0].starts_with("receipt · "), "{lines:#?}");
    let run2_calls = second
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ModelCall { .. }))
        .count();
    assert_eq!(run2_calls, 1);
    assert!(
        lines.iter().any(|l| l.contains("1 model call")),
        "the newest run alone: {lines:#?}"
    );
}

#[test]
fn the_flag_and_the_config_turn_the_wait_off() {
    use govrun_core::limits::LimitWait;
    let (w, why) = govrun_native::limit_wait_for(Some(LimitWait::default()), Some(false));
    assert!(!w.enabled && why.is_none());
    let (w, _) = govrun_native::limit_wait_for(Some(LimitWait::default()), None);
    assert!(w.enabled);
    let off = LimitWait::from_toml("[limits]\nresume_on_reset = false\n").unwrap();
    let (w, _) = govrun_native::limit_wait_for(Some(off), None);
    assert!(!w.enabled);
    // The flag wins over the config either way.
    let (w, _) = govrun_native::limit_wait_for(Some(off), Some(true));
    assert!(w.enabled);
}

#[test]
fn a_session_child_takes_the_parents_switch_and_cap() {
    use govrun_core::limits::LimitWait;
    use std::time::Duration;
    let own = LimitWait::default();
    let hour = Duration::from_secs(3600);
    // No parent word: its own.
    assert_eq!(govrun_native::child_limit_wait(own, None), own);
    // The parent's cap is smaller: it holds.
    let w = govrun_native::child_limit_wait(own, Some((true, hour)));
    assert!(w.enabled && w.max_wait == hour);
    // A larger parent cap never raises the child's own.
    let w = govrun_native::child_limit_wait(own, Some((true, hour * 100)));
    assert_eq!(w.max_wait, own.max_wait);
    // The parent's wait is off: the child's is off.
    assert!(!govrun_native::child_limit_wait(own, Some((false, hour))).enabled);
    // What the parent puts on the child's command line.
    let off = LimitWait {
        enabled: false,
        max_wait: hour,
        ..LimitWait::default()
    };
    assert_eq!(
        govrun_native::wiring::child_limit_args(&off),
        vec!["--resume-on-reset=false", "--limit-wait-max", "3600"]
    );
}

fn idle_setup(r: &Rig, script: Vec<Response>, enforce: bool, secs: u64) -> Setup {
    let mut s = setup(r, script, enforce);
    s.idle_limit = Some(Some(std::time::Duration::from_secs(secs)));
    s
}

#[test]
fn a_queue_task_with_no_activity_stops_and_the_queue_moves_on() {
    use std::time::{Duration, Instant};
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    // Task 1 asks and nobody answers (an unattended run with a phone
    // that stays silent); task 2 is plain.
    let script = vec![
        tool("c1", "bash", json!({ "command": "rm -rf build" })),
        text("second task done"),
    ];
    let mut h = govrun_native::prepare(idle_setup(&r, script, true, 1)).unwrap();
    h.set_unattended(true);
    h.queue_add("clean the build dir");
    h.queue_add("say done");
    h.queue_start();
    h.settle(Duration::from_secs(10));
    assert!(h.pane.ask.is_some(), "the first task waits on an ask");
    let t0 = Instant::now();
    while h.queue.tasks[0].state == govrun_native::queue::State::Running
        && t0.elapsed() < Duration::from_secs(20)
    {
        h.pump_wait(Duration::from_millis(20));
    }
    assert!(
        t0.elapsed() >= Duration::from_secs(1),
        "not before the limit"
    );
    let t1 = Instant::now();
    while !h.queue.settled() && t1.elapsed() < Duration::from_secs(20) {
        h.settle(Duration::from_millis(200));
    }
    let q = h.queue.clone();
    assert_eq!(q.tasks[0].state, govrun_native::queue::State::Stopped);
    assert_eq!(q.tasks[0].why.as_deref(), Some("no activity for 1 s"));
    assert_eq!(q.tasks[1].state, govrun_native::queue::State::Done);
    let rows = q.receipt_rows();
    assert_eq!(rows[0].1, "stopped: no activity for 1 s");
    assert_eq!(rows[1].1, "done");
    assert!(r.ws.join("build").exists(), "the unanswered call never ran");
    let notes = notices(&h.pane);
    assert!(
        notes
            .iter()
            .any(|n| n == "idle limit reached · no activity for 1 s · /limit idle off"),
        "{notes:#?}"
    );
    let (events, _, _) =
        h.finish_with_receipt(govrun_native::Finish::Completed, Duration::from_secs(10));
    assert!(
        events.iter().any(|e| matches!(
            &e.kind,
            EventKind::Flag { rule, what, .. }
                if rule == "idle" && what == "idle · task 1 stopped: no activity for 1 s"
        )),
        "{events:#?}"
    );
}

#[test]
fn a_busy_task_is_never_stopped_by_the_idle_limit() {
    // Three one-second tool calls under a two-second limit: it keeps
    // working, so it is never idle.
    let r = rig();
    let script = vec![
        tool("c1", "bash", json!({ "command": "sleep 1 && touch a" })),
        tool("c2", "bash", json!({ "command": "sleep 1 && touch b" })),
        tool("c3", "bash", json!({ "command": "sleep 1 && touch c" })),
        text("all three ran"),
    ];
    let out = govrun_native::run_queue(
        idle_setup(&r, script, false, 2),
        vec!["do three things".to_string()],
        &|_: &str| {},
    )
    .unwrap();
    assert_eq!(out.queue.tasks[0].state, govrun_native::queue::State::Done);
    assert!(out.queue.tasks[0].why.is_none());
    for f in ["a", "b", "c"] {
        assert!(r.ws.join(f).exists(), "{f}");
    }
}

#[test]
fn a_silent_long_running_tool_is_not_idle() {
    // One tool call that says nothing for three seconds under a
    // one-second limit: a process still alive is activity.
    let r = rig();
    let script = vec![
        tool("c1", "bash", json!({ "command": "sleep 3 && touch built" })),
        text("built"),
    ];
    let out = govrun_native::run_queue(
        idle_setup(&r, script, false, 1),
        vec!["build it".to_string()],
        &|_: &str| {},
    )
    .unwrap();
    assert_eq!(out.queue.tasks[0].state, govrun_native::queue::State::Done);
    assert!(r.ws.join("built").exists());
}

#[test]
fn slash_limit_idle_sets_and_clears() {
    let r = rig();
    let out = run_child_with(
        setup(&r, vec![], false),
        vec![
            input("/limit"),
            input("/limit idle 20m"),
            input("/limit idle off"),
            input("/limit idle 0m"),
            input("/limit idle 2000m"),
            input("/limit soon"),
        ],
    )
    .unwrap();
    let info = infos(&out.pane.items);
    let has = |s: &str| info.iter().any(|l| l == s);
    assert!(
        has("limit: no idle stop in this session · /limit idle <N>m sets one"),
        "{info:#?}"
    );
    assert!(
        has("limit: idle stop after 20 min with no activity · this session only"),
        "{info:#?}"
    );
    assert!(has("limit: idle stop off · this session only"), "{info:#?}");
    let usage = "limit: /limit idle <N>m (1 to 1440) or /limit idle off";
    assert_eq!(info.iter().filter(|l| *l == usage).count(), 2, "{info:#?}");
    assert!(
        info.iter()
            .any(|l| l.starts_with("limit: /limit idle <N>m (1 to 1440), ")),
        "{info:#?}"
    );
}

/// A loopback app stand-in: answers every request `200 {...}` and keeps
/// each request line.
fn fake_app() -> (u16, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let keep = lines.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = std::io::Read::read_exact(&mut reader, &mut body);
            keep.lock().unwrap().push(format!(
                "{} {}",
                first.trim(),
                String::from_utf8_lossy(&body)
            ));
            let out = r#"{"status":"healthy","total":1,"synced":[{"tool_id":"Edit","effect":"deny","reason":"no edits","source":"user"}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
        }
    });
    (port, lines)
}

fn app_link_states(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::AppLink { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_queue_run_connects_to_the_app_and_sends_each_call() {
    let r = rig();
    std::fs::write(r.ws.join("a.txt"), "alpha\n").unwrap();
    let (port, lines) = fake_app();
    let url = format!("http://127.0.0.1:{port}");
    let script = vec![
        tool("c1", "read", json!({ "path": "a.txt" })),
        tool("c2", "bash", json!({ "command": "ls" })),
        text("done"),
    ];
    let mut s = setup(&r, script, false);
    s.connection = govrun_app::Connection::Connected(govrun_app::AppClient::new(url.clone()));
    s.link = Some(govrun_app::AppLink::live(
        s.connection.clone(),
        &Default::default(),
    ));
    let out = govrun_native::run_queue(s, vec!["look".to_string()], &|_| {}).unwrap();
    assert!(out.all_done);
    assert_eq!(app_link_states(&out.events), ["connected"]);
    let seen = lines.lock().unwrap().clone();
    assert!(
        seen.iter().any(|l| l
            .starts_with("GET /api/tool-permissions/synced-overrides?runtime=govrun&session_id=")),
        "the app was asked for its permission rules: {seen:#?}"
    );
}

/// The call-audit bodies the fake app has seen, once at least `n` arrived.
fn audit_bodies(lines: &Arc<Mutex<Vec<String>>>, n: usize) -> Vec<Value> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let rows: Vec<Value> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("POST /api/tool-permissions/call-audit "))
            .filter_map(|l| serde_json::from_str(&l[l.find('{').unwrap()..]).ok())
            .filter(|v: &Value| !v["tool_id"].as_str().is_some_and(|t| t.starts_with("__")))
            .collect();
        if rows.len() >= n || std::time::Instant::now() > until {
            return rows;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Every call-audit row the fake app has seen, session markers included,
/// once a `__session_end__` row arrived.
fn marker_rows(lines: &Arc<Mutex<Vec<String>>>) -> Vec<Value> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let rows: Vec<Value> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("POST /api/tool-permissions/call-audit "))
            .filter_map(|l| serde_json::from_str(&l[l.find('{').unwrap()..]).ok())
            .collect();
        if rows.iter().any(|v| v["tool_id"] == "__session_end__")
            || std::time::Instant::now() > until
        {
            return rows;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn live_link(url: &str) -> (govrun_app::Connection, govrun_app::AppLink) {
    let c = govrun_app::Connection::Connected(govrun_app::AppClient::new(url.to_string()));
    let l = govrun_app::AppLink::live(c.clone(), &Default::default());
    (c, l)
}

#[test]
fn a_queue_run_posts_start_turn_end_and_session_end_in_order() {
    let r = rig();
    std::fs::write(r.ws.join("a.txt"), "alpha\n").unwrap();
    let (port, lines) = fake_app();
    let script = vec![tool("c1", "read", json!({ "path": "a.txt" })), text("done")];
    let mut s = setup(&r, script, false);
    let (c, l) = live_link(&format!("http://127.0.0.1:{port}"));
    s.connection = c;
    s.link = Some(l);
    let out = govrun_native::run_queue(s, vec!["look".to_string()], &|_| {}).unwrap();
    assert!(out.all_done);
    let ids: Vec<String> = marker_rows(&lines)
        .iter()
        .map(|v| v["tool_id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(ids.first().map(String::as_str), Some("__session_start__"));
    assert_eq!(
        ids.last().map(String::as_str),
        Some("__session_end__"),
        "{ids:?}"
    );
    assert_eq!(
        ids.iter().filter(|i| *i == "__turn_end__").count(),
        1,
        "{ids:?}"
    );
    assert_eq!(
        ids,
        [
            "__session_start__",
            "read",
            "__turn_end__",
            "__session_end__"
        ]
    );
}

#[test]
fn each_call_is_posted_to_the_app_audit_with_runtime_govrun() {
    let r = rig();
    std::fs::write(r.ws.join("a.txt"), "alpha\n").unwrap();
    let (port, lines) = fake_app();
    let script = vec![
        tool("c1", "read", json!({ "path": "a.txt" })),
        tool("c2", "bash", json!({ "command": "ls" })),
        tool(
            "c3",
            "edit",
            json!({ "path": "a.txt", "old": "alpha", "new": "beta" }),
        ),
        text("done"),
    ];
    let mut s = setup(&r, script, false);
    let (c, l) = live_link(&format!("http://127.0.0.1:{port}"));
    s.connection = c;
    s.link = Some(l);
    let out = govrun_native::run_queue(s, vec!["look".to_string()], &|_| {}).unwrap();
    assert!(out.all_done);
    let rows = audit_bodies(&lines, 3);
    assert_eq!(rows.len(), 3, "one row per finished call: {rows:#?}");
    for row in &rows {
        assert_eq!(row["runtime_kind"], "govrun");
        assert!(row["session_id"].as_str().is_some_and(|s| !s.is_empty()));
    }
    assert_eq!(rows[0]["tool_id"], "read");
    assert_eq!(rows[1]["tool_id"], "bash");
    assert_eq!(rows[1]["args_preview"], "ls");
    // The app's rule applied: its deny is the recorded decision.
    assert_eq!(rows[2]["tool_id"], "edit");
    assert_eq!(rows[2]["action"], "block");
}

#[test]
fn app_audit_posts_are_redacted_and_never_block() {
    // Redacted: a secret in the command never reaches the app.
    let r = rig();
    let (port, lines) = fake_app();
    let script = vec![
        tool(
            "c1",
            "bash",
            json!({ "command": "API_TOKEN=hunter2secret true" }),
        ),
        text("done"),
    ];
    let mut s = setup(&r, script, false);
    let (c, l) = live_link(&format!("http://127.0.0.1:{port}"));
    s.connection = c;
    s.link = Some(l);
    let out = govrun_native::run_queue(s, vec!["x".to_string()], &|_| {}).unwrap();
    assert!(out.all_done);
    let rows = audit_bodies(&lines, 1);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert!(
        !rows[0].to_string().contains("hunter2secret"),
        "{:?}",
        rows[0]
    );

    // Never blocks: an app that accepts and never answers.
    let r = rig();
    let hang = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = hang.local_addr().unwrap().port();
    let held: Arc<Mutex<Vec<std::net::TcpStream>>> = Arc::default();
    let keep = held.clone();
    std::thread::spawn(move || {
        for st in hang.incoming().flatten() {
            keep.lock().unwrap().push(st);
        }
    });
    let script = vec![
        tool("c1", "bash", json!({ "command": "true" })),
        tool("c2", "bash", json!({ "command": "true" })),
        text("done"),
    ];
    let mut s = setup(&r, script, false);
    let (c, l) = live_link(&format!("http://127.0.0.1:{port}"));
    s.connection = c;
    s.link = Some(l);
    let started = std::time::Instant::now();
    let out = govrun_native::run_queue(s, vec!["x".to_string()], &|_| {}).unwrap();
    assert!(out.all_done, "the run finishes with a hung app");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_queue_run_without_the_app_runs_and_records_not_found() {
    let r = rig();
    let mut s = setup(&r, vec![text("done")], false);
    s.connection = govrun_app::Connection::NotConnected;
    s.link = Some(govrun_app::AppLink::with_parts(
        govrun_app::Connection::NotConnected,
        || govrun_app::Connection::NotConnected,
        || false,
        std::time::Duration::from_secs(3600),
    ));
    let out = govrun_native::run_queue(s, vec!["look".to_string()], &|_| {}).unwrap();
    assert!(out.all_done, "the run proceeds without the app");
    assert_eq!(app_link_states(&out.events), ["not found"]);
}

#[test]
fn a_queue_run_prints_the_repository_proposal_line() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[model]\nmodel = \"deepseek-v4-pro\"\n",
    )
    .unwrap();
    let progress = Mutex::new(Vec::<String>::new());
    let out = govrun_native::run_queue(
        setup(&r, vec![text("A")], false),
        vec!["first task alpha".to_string()],
        &|l: &str| progress.lock().unwrap().push(l.to_string()),
    )
    .unwrap();
    assert!(out.all_done);
    let p = progress.lock().unwrap().clone();
    assert!(
        p.iter().any(|l| l.starts_with("repository proposes")
            && l.contains("deepseek-v4-pro")
            && l.ends_with("/model confirm")),
        "{p:#?}"
    );
}

/// The cost bodies the fake app has seen, once at least `n` arrived.
fn cost_bodies(lines: &Arc<Mutex<Vec<String>>>, n: usize) -> Vec<Value> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let rows: Vec<Value> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("POST /api/costs/track "))
            .filter_map(|l| serde_json::from_str(&l[l.find('{').unwrap()..]).ok())
            .collect();
        if rows.len() >= n || std::time::Instant::now() > until {
            return rows;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_queue_run_sends_one_cost_record_per_model_call_with_the_cache() {
    let r = rig();
    let (port, lines) = fake_app();
    let url = format!("http://127.0.0.1:{port}");
    let cached = Usage {
        input: 100,
        output: 40,
        cache_read: 3000,
        cache_write: 500,
    };
    let mut first = tool("c1", "bash", json!({ "command": "ls" }));
    first.usage = cached;
    let mut last = text("done");
    last.usage = cached;
    let model = "us.anthropic.claude-haiku-4-5-20251001-v1:0";
    let mut s = setup(&r, vec![first, last], false);
    s.args.model = Some(model.to_string());
    s.connection = govrun_app::Connection::Connected(govrun_app::AppClient::new(url.clone()));
    s.link = Some(govrun_app::AppLink::live(
        s.connection.clone(),
        &Default::default(),
    ));
    let out = govrun_native::run_queue(s, vec!["look".to_string()], &|_| {}).unwrap();
    assert!(out.all_done);
    let calls: Vec<&Event> = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ModelCall { .. }))
        .collect();
    assert!(calls.len() >= 2, "{:#?}", out.events);
    let bodies = cost_bodies(&lines, calls.len());
    assert_eq!(bodies.len(), calls.len(), "{bodies:#?}");
    for (call, body) in calls.iter().zip(&bodies) {
        assert_eq!(body["agent_id"], "govrun");
        assert_eq!(body["provider"], "bedrock");
        assert_eq!(body["model_id"], model);
        assert_eq!(body["session_id"], call.task_id.to_string());
        assert_eq!(body["request_id"], call.id.to_string());
        assert_eq!(body["input_includes_cached"], false);
    }
    // The scripted turn calls carry the cache counts apart from the input.
    let with_cache: Vec<&Value> = bodies
        .iter()
        .filter(|b| b["input_cached_tokens"] == 3000)
        .collect();
    assert_eq!(with_cache.len(), 2, "{bodies:#?}");
    for b in with_cache {
        assert_eq!(b["input_cache_write_tokens"], 500);
        assert_eq!(b["input_tokens"], 100);
        assert_eq!(b["output_tokens"], 40);
    }
    println!("cost body: {}", bodies[0]);
}
