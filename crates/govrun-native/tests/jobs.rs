//! `/jobs` in the pane and a job's end with the session. A
//! scripted LLM starts a job through the `job` tool; nothing reaches the
//! network.
#![cfg(unix)]
#![allow(dead_code)]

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

/// Answers from a script, then `Done.`.
struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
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

fn bash(id: &str, command: &str) -> Response {
    tool(id, "bash", json!({ "command": command }))
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    user: std::path::PathBuf,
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
    }
}

fn harness(r: &Rig, script: Vec<Response>) -> Harness {
    harness_with(r, script, None)
}

/// A harness whose idle limit is `idle` (enforced, so a delete asks).
fn harness_with(r: &Rig, script: Vec<Response>, idle: Option<Duration>) -> Harness {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let providers: ProviderFactory = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
        }) as Arc<dyn Provider>)
    });
    let mut s = Setup::new(
        HarnessArgs {
            cwd: r.ws.clone(),
            enforce: idle.is_some(),
            ..HarnessArgs::default()
        },
        r.audit.clone(),
        providers,
    );
    s.standalone = true;
    s.version = "0.1.0".to_string();
    s.budget = Some(Default::default());
    s.limit_wait = Some(Default::default());
    s.idle_limit = Some(idle);
    s.images = Some(Default::default());
    s.user_config = Some(r.user.clone());
    govrun_native::prepare(s).unwrap()
}

fn submit(h: &mut Harness, line: &str) {
    h.act(PaneAction::Submit(line.into()));
    h.settle(WAIT);
}

fn slash(h: &mut Harness, cmd: &str) {
    h.act(PaneAction::Slash(cmd.into()));
    h.settle(WAIT);
}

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

fn finish(h: Harness) -> (Vec<Event>, Vec<String>) {
    let (events, _, receipt) = h.finish_with_receipt(Finish::Completed, Duration::from_secs(10));
    let lines = receipt
        .map(|r| r.plain(govrun_native::receipt::WIDTH))
        .unwrap_or_default();
    (events, lines)
}

fn job_flags(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "job" => Some(what.clone()),
            _ => None,
        })
        .collect()
}

const TICKER: &str = "while true; do echo tick; sleep 1; done";

fn start_ticker() -> Vec<Response> {
    vec![
        tool(
            "c1",
            "job",
            json!({ "action": "start", "command": TICKER, "name": "ticker" }),
        ),
        text("Started."),
    ]
}

#[test]
fn jobs_command_lists_and_stops_from_the_first_screen_only() {
    let r = rig("");
    let mut h = harness(&r, start_ticker());
    submit(&mut h, "start the ticker");
    slash(&mut h, "/jobs");
    assert!(has(&h, "j1 · ticker · running"), "{:#?}", lines(&h));
    // An attached screen reads the jobs, never stops one.
    for (cmd, refused) in [
        ("/jobs", false),
        ("/jobs read j1", false),
        ("/jobs stop j1", true),
    ] {
        let why = govrun_native::attached_refusal(&PaneAction::Slash(cmd.into()));
        assert_eq!(why.is_some(), refused, "{cmd}: {why:?}");
        if refused {
            assert_eq!(why.unwrap(), "/jobs stop runs on the first screen only");
        }
    }
    // The tail, once a tick is out.
    let until = Instant::now() + WAIT;
    while !has(&h, "  tick") && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
        slash(&mut h, "/jobs read j1");
    }
    assert!(has(&h, "job j1 · last"), "{:#?}", lines(&h));
    assert!(has(&h, "  tick"), "{:#?}", lines(&h));
    slash(&mut h, "/jobs stop j1");
    assert!(has(&h, "jobs: j1 stopped"), "{:#?}", lines(&h));
    slash(&mut h, "/jobs nope");
    assert!(has(&h, "unknown /jobs nope"), "{:#?}", lines(&h));
    let (events, receipt) = finish(h);
    let flags = job_flags(&events);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with("job stopped · user · j1 · while true"),
        "{flags:?}"
    );
    // The start's audit row carries the command and the folder.
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::ToolCall { tool, command: Some(c), paths, .. }
            if tool == "job" && c == TICKER && paths.len() == 1
    )));
    let text = receipt.join("\n");
    assert!(text.contains("jobs"), "{text}");
    assert!(text.contains("1 started · 1 stopped"), "{text}");
    assert!(!text.contains("still running"), "{text}");

    // A job still running when the session ends is stopped and audited.
    let r = rig("");
    let mut h = harness(&r, start_ticker());
    submit(&mut h, "start the ticker");
    let pid = h.pane.jobs.as_ref().unwrap().0.list()[0].pid.unwrap();
    let (events, receipt) = finish(h);
    let flags = job_flags(&events);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with("job stopped · session end · j1"),
        "{flags:?}"
    );
    let text = receipt.join("\n");
    assert!(
        text.contains("1 started · 0 stopped · 1 still running at the end → stopped"),
        "{text}"
    );
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(!alive, "a job outlived the session");
}

#[test]
fn a_running_job_keeps_the_session_from_idle() {
    let r = rig("");
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let ticker = "while true; do echo tick; sleep 0.2; done";
    // Task 1 starts a ticker and asks before a delete nobody answers: the
    // job it started writes, so the turn is not idle.
    let script = vec![
        tool("c1", "job", json!({ "action": "start", "command": ticker })),
        tool("c2", "bash", json!({ "command": "rm -rf build" })),
        text("first done"),
    ];
    // A 5 s limit (a ticker every 0.2 s never comes near it, even with a
    // loaded host's stalls) watched for 6 s, past the limit.
    let mut h = harness_with(&r, script, Some(Duration::from_secs(5)));
    h.set_unattended(true);
    h.queue_add("tick and clean");
    h.queue_start();
    let t0 = Instant::now();
    while h.pane.ask.is_none() && t0.elapsed() < WAIT {
        h.pump_wait(Duration::from_millis(20));
    }
    assert!(h.pane.ask.is_some(), "the task waits on an ask");
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_secs(6) {
        assert!(!h.poll_idle(), "a turn whose job writes is not idle");
        h.pump_wait(Duration::from_millis(50));
    }
    assert_eq!(h.queue.tasks[0].state, govrun_native::queue::State::Running);
    let (events, _) = finish(h);
    assert!(!events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Flag { rule, .. } if rule == "idle"
    )));

    // A job an earlier turn started is not this turn's activity: the
    // second task, waiting on an ask, stops at the limit while the ticker
    // still writes.
    let r = rig("");
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let script = vec![
        tool("c1", "job", json!({ "action": "start", "command": ticker })),
        text("started"),
        tool("c2", "bash", json!({ "command": "rm -rf build" })),
        text("second done"),
    ];
    let mut h = harness_with(&r, script, Some(Duration::from_secs(1)));
    h.set_unattended(true);
    h.queue_add("start the ticker");
    h.queue_add("clean the build");
    h.queue_start();
    let t0 = Instant::now();
    let mut fired = false;
    while t0.elapsed() < Duration::from_secs(20) && !fired {
        h.pump_wait(Duration::from_millis(20));
        fired = h
            .queue
            .tasks
            .get(1)
            .is_some_and(|t| t.state == govrun_native::queue::State::Stopped);
    }
    assert!(fired, "the second task stopped at the idle limit");
    assert_eq!(h.queue.tasks[1].why.as_deref(), Some("no activity for 1 s"));
    finish(h);
}

#[test]
fn a_job_left_by_a_dead_session_is_stopped_at_the_next_start() {
    use std::os::unix::process::CommandExt;
    let r = rig("");
    let dir = govrun_native::jobs_ledger_dir(&r.ws);
    std::fs::create_dir_all(&dir).unwrap();
    let spawn = || {
        std::process::Command::new("sleep")
            .arg("300")
            .process_group(0)
            .spawn()
            .unwrap()
    };
    let alive = |pid: u32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let stamp = |pid: u32| govrun_tools::tools::job::process_start(pid).unwrap();
    // A dead session's job, a pid it listed that now has another start
    // time (reused), and a live session's job.
    let mut left = spawn();
    let mut reused = spawn();
    let mut other = spawn();
    std::fs::write(
        dir.join("dead-1.jobs"),
        format!(
            "{}\t{}\tj1 sleep 300\n{}\tMon Jan  1 00:00:00 2001\tj2 sleep 300\n",
            left.id(),
            stamp(left.id()),
            reused.id()
        ),
    )
    .unwrap();
    let live = govrun_tools::tools::job::Jobs::default();
    live.keep_ledger(&dir, "live-1").unwrap();
    std::fs::write(
        dir.join("live-1.jobs"),
        format!("{}\t{}\tj1 sleep 300\n", other.id(), stamp(other.id())),
    )
    .unwrap();

    let h = harness(&r, vec![]);
    let _ = left.wait();
    assert!(alive(reused.id()), "a reused pid is never touched");
    assert!(alive(other.id()), "a live session's job is its own");
    assert!(!dir.join("dead-1.jobs").exists());
    assert!(dir.join("live-1.jobs").exists());
    assert!(
        has(&h, "jobs: 1 left running by an earlier session, stopped"),
        "{:#?}",
        lines(&h)
    );
    let (events, _) = finish(h);
    let flags = job_flags(&events);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with(&format!(
            "job stopped · left over from session dead-1 · pid {} · j1 sleep 300",
            left.id()
        )),
        "{flags:?}"
    );
    for c in [&mut reused, &mut other] {
        let _ = c.kill();
        let _ = c.wait();
    }
    drop(live);
}
