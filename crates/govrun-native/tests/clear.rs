//! `/clear` (`/reset`): the session ends cleanly and a fresh one begins in
//! the same pane. Scripted provider, no network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind, FinishReason};
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};
use uuid::Uuid;

type Seen = Arc<Mutex<Vec<String>>>;

/// Answers from a script, then `done`, and keeps every request it saw.
struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Seen,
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
            return Ok(text("{}"));
        }
        self.seen
            .lock()
            .unwrap()
            .push(serde_json::to_string(req).unwrap());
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

fn text(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: Usage {
            input: 120,
            output: 10,
            cache_read: 0,
            cache_write: 0,
        },
        model: "claude-sonnet-5".to_string(),
    }
}

fn tool(id: &str, name: &str, input: Value) -> Response {
    Response {
        blocks: vec![
            Block::Text("Looking.".to_string()),
            Block::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input,
            },
        ],
        stop: StopReason::ToolUse,
        ..text("")
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    seen: Seen,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    std::fs::write(ws.join("notes.txt"), "alpha\nbeta\n").unwrap();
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

fn setup(r: &Rig, script: Vec<Response>, standalone: bool) -> Setup {
    Setup {
        args: HarnessArgs {
            cwd: r.ws.clone(),
            ..HarnessArgs::default()
        },
        audit: r.audit.clone(),
        providers: factory(r, script),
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
        decisions: None,
        user_config: Some(r.ws.parent().unwrap().join("config.toml")),
        images: Some(Default::default()),
        notifier: None,
    }
}

fn tags(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            serde_json::to_value(&e.kind).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn infos(h: &govrun_native::Harness) -> Vec<String> {
    h.pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn wait() -> std::time::Duration {
    std::time::Duration::from_secs(10)
}

fn slash(h: &mut govrun_native::Harness, cmd: &str) {
    h.act(PaneAction::Slash(cmd.to_string()));
    h.settle(wait());
}

/// An earlier session of this workspace that was blocked running
/// `rm -rf build`: the lesson the next session starts with.
fn seed_lesson(r: &Rig) {
    let task = Uuid::new_v4();
    let ev = |kind: Value| -> Event {
        serde_json::from_value(json!({
            "id": Uuid::new_v4(),
            "task_id": task,
            "at": chrono::Utc::now(),
            "kind": kind,
        }))
        .unwrap()
    };
    for e in [
        ev(
            json!({"type": "task_started", "engine": "govrun", "model": "m",
                  "cwd": r.ws.display().to_string()}),
        ),
        ev(json!({"type": "tool_call_started", "tool": "bash",
                  "summary": "rm -rf build", "subject": "bash · rm -rf build"})),
        ev(json!({"type": "verdict", "tool": "bash", "verdict": "deny", "rule": "no-rm"})),
    ] {
        r.audit.append(&e).unwrap();
    }
}

#[test]
fn clear_ends_the_session_and_begins_a_fresh_one_with_the_repository_kept() {
    let r = rig();
    // The lessons come from the audit folder this test points them at (no
    // Setup field carries it). Put back when the test ends, a failure too;
    // meanwhile other tests' harnesses find no lesson for their own
    // workspaces in it.
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: test-only; std's own env lock orders this with reads.
            unsafe {
                match &self.0 {
                    Some(v) => std::env::set_var("GOVRUN_AUDIT_DIR", v),
                    None => std::env::remove_var("GOVRUN_AUDIT_DIR"),
                }
            }
        }
    }
    let _restore = Restore(std::env::var_os("GOVRUN_AUDIT_DIR"));
    // SAFETY: as above.
    unsafe { std::env::set_var("GOVRUN_AUDIT_DIR", r.audit.dir()) };
    seed_lesson(&r);
    // The repository's memory and brief carry over.
    let store = govrun_memory::JournalStore::open(&r.ws, "govrun", "seed").unwrap();
    store
        .append(&[govrun_memory::Fact {
            kind: govrun_memory::FactKind::Preference,
            text: "tabs-never-spaces-zebra".to_string(),
            files: vec![],
            confidence: 0.9,
            source: "test".to_string(),
        }])
        .unwrap();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(r.ws.join(".govrun/brief.md"), "brief-marker-quokka\n").unwrap();

    let script = vec![
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
        ),
        text("Changed."),
        text("second"),
        text("after the clear"),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    let fresh_context = h.pane.totals.context_line.clone();
    let old_task = h.task_id;
    let old_session = h.pane.info.session.clone();
    for t in ["shout the first line", "and once more"] {
        h.act(PaneAction::Submit(t.to_string()));
        h.settle(wait());
    }
    assert_eq!(h.pane.totals.turns, 2);
    assert!(h.pane.totals.cost_micro_usd > 0);
    assert!(h.pane.ctx.is_some(), "the window holds two turns");

    slash(&mut h, "/clear");

    // A new task and session; the pane shows the one row.
    assert_ne!(h.task_id, old_task);
    assert_ne!(h.pane.info.session, old_session);
    let short = h.pane.info.session.chars().take(8).collect::<String>();
    assert_eq!(h.pane.items.len(), 1, "{:#?}", h.pane.items);
    assert_eq!(
        infos(&h),
        vec![format!(
            "context cleared · receipt saved · new session {short}"
        )]
    );
    // The old receipt is on disk, as on quit.
    let receipt =
        r.ws.join(".govrun/sessions")
            .join(format!("{old_session}.receipt.md"));
    assert!(receipt.exists(), "{}", receipt.display());
    // The old task closed `cleared`; the new one began with its own id.
    let old = r.audit.read_task(old_task).unwrap();
    let finished: Vec<_> = old
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::TaskFinished { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(finished, vec![Some(FinishReason::Cleared)]);
    assert_eq!(FinishReason::of(&old), Some(FinishReason::Cleared));
    let new = r.audit.read_task(h.task_id).unwrap();
    assert_eq!(tags(&new)[0], "task_started");
    match &new[0].kind {
        EventKind::TaskStarted { session, model, .. } => {
            assert_eq!(session.as_deref(), Some(h.pane.info.session.as_str()));
            assert_eq!(model, &h.pane.totals.model);
        }
        other => panic!("{other:?}"),
    }
    assert!(tags(&new).iter().any(|t| t == "guide_applied"), "the brief");
    // Counters restart; the ledger is the system block again.
    assert_eq!(h.pane.totals.turns, 0);
    assert_eq!(h.pane.totals.compactions, 0);
    assert_eq!(h.pane.totals.cost_micro_usd, 0);
    assert_eq!(h.pane.turn, 0);
    assert!(h.pane.ctx.is_none());
    assert_eq!(
        h.pane.totals.context_line, fresh_context,
        "window usage is back to the system block"
    );
    // `/undo` and `/checkpoints` start empty; the file stays as edited.
    slash(&mut h, "/checkpoints");
    slash(&mut h, "/undo");
    let said = infos(&h).join("\n");
    assert!(said.contains("no file changes"), "{said}");
    assert_eq!(
        std::fs::read_to_string(r.ws.join("notes.txt")).unwrap(),
        "ALPHA\nbeta\n"
    );

    // Memory, the brief and the lessons are applied on the next turn.
    h.act(PaneAction::Submit("what now".to_string()));
    h.settle(wait());
    let last = r.seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.contains("tabs-never-spaces-zebra"), "memory digest");
    assert!(last.contains("brief-marker-quokka"), "the brief");
    assert!(last.contains("rm -rf"), "the lesson");
    assert!(
        !last.contains("shout the first line"),
        "the old conversation is gone"
    );
    let new_task = h.task_id;
    let (events, _, _) = h.finish_with_receipt(govrun_native::Finish::Completed, wait());
    assert!(tags(&events).iter().any(|t| t == "lessons_applied"));
    assert_eq!(events[0].task_id, new_task);
    // Both receipts exist; the old one is still readable by id.
    assert!(receipt.exists());
    assert!(r.audit.read_task(old_task).unwrap().len() > 5);
}

#[test]
fn reset_is_the_same_command_and_session_permissions_are_dropped() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let set = |h: &govrun_native::Harness| {
        infos(h).iter().any(|l| {
            l.trim_start_matches(['·', ' ']).starts_with("fetch") && l.ends_with("· this session")
        })
    };
    slash(&mut h, "/permissions fetch ask");
    h.pane.items.clear();
    slash(&mut h, "/permissions");
    assert!(set(&h), "the grant is on: {:?}", infos(&h));
    let before = h.task_id;
    slash(&mut h, "/reset");
    assert_ne!(h.task_id, before);
    h.pane.items.clear();
    slash(&mut h, "/permissions");
    assert!(!set(&h), "no session setting survives: {:?}", infos(&h));
    let out = r.audit.read_task(before).unwrap();
    assert_eq!(FinishReason::of(&out), Some(FinishReason::Cleared));
}

#[test]
fn clear_is_refused_mid_turn_in_a_child_and_unattended() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let before = h.task_id;
    // Mid-turn: the turn is on, the loop has not answered yet.
    h.pane.begin_turn("working");
    h.act(PaneAction::Slash("/clear".to_string()));
    assert!(
        infos(&h).contains(&"stop the turn first (Ctrl-C)".to_string()),
        "{:?}",
        infos(&h)
    );
    assert_eq!(h.task_id, before);
    drop(h);

    // A launcher's child (`govrun harness --child`): the launcher records
    // its start and finish, so it never clears; it ends instead.
    let r2 = rig();
    let mut c = govrun_native::prepare(setup(&r2, vec![], false)).unwrap();
    let before = c.task_id;
    slash(&mut c, "/clear");
    assert!(
        infos(&c).contains(
            &"clear: this session is a launcher's child · children end instead".to_string()
        ),
        "{:?}",
        infos(&c)
    );
    assert_eq!(c.task_id, before);
    assert!(
        r2.audit
            .read_task(before)
            .unwrap()
            .iter()
            .all(|e| !matches!(e.kind, EventKind::TaskFinished { .. }))
    );
}

/// The session socket follows `/clear`: bound under the new id before the
/// new `TaskStarted` is written, the old path gone, and the new task names
/// the one it continues.
#[cfg(unix)]
#[test]
fn clear_moves_the_session_socket_to_the_new_id_and_chains_the_tasks() {
    use govrun_engines::screens as wire;
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let tmp = tempfile::Builder::new()
        .prefix("gr")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = tmp.path().join("run");
    let old = h.task_id;
    h.screens = Some(Arc::new(
        govrun_native::screens::Screens::start_in(&dir, old).unwrap(),
    ));
    assert_eq!(wire::scan(&dir).0, vec![old]);
    slash(&mut h, "/clear");
    let new = h.task_id;
    assert_ne!(new, old);
    // `govrun attach` and `govrun doctor` list the new id alone.
    assert_eq!(wire::scan(&dir).0, vec![new]);
    assert!(!wire::exists(&dir, old));
    assert!(wire::connect(&dir, old).is_err());
    assert!(wire::query_screens(&dir, new).is_some());
    let started = r.audit.read_task(new).unwrap();
    let continues = started.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { continues, pid, .. } => Some((*continues, *pid)),
        _ => None,
    });
    assert_eq!(continues, Some((Some(old), Some(std::process::id()))));
    // The first session continues nothing.
    let first = r.audit.read_task(old).unwrap();
    assert!(first.iter().any(|e| matches!(
        e.kind,
        EventKind::TaskStarted {
            continues: None,
            ..
        }
    )));
    drop(h);
}

#[test]
fn a_queue_run_has_nobody_to_clear_for() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    h.set_unattended(true);
    slash(&mut h, "/clear");
    assert!(
        infos(&h).contains(&"clear: nobody to clear for".to_string()),
        "{:?}",
        infos(&h)
    );
}

/// The screen after `/clear`: the one row in the transcript, the status
/// line counting from zero.
#[test]
fn the_screen_shows_the_one_row_and_a_status_line_from_zero() {
    use ratatui::{Terminal, backend::TestBackend};
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![text("an answer")], true)).unwrap();
    h.act(PaneAction::Submit("a question about the repo".to_string()));
    h.settle(wait());
    let draw = |h: &govrun_native::Harness| -> String {
        let mut t = Terminal::new(TestBackend::new(110, 30)).unwrap();
        t.draw(|f| govrun_native::pane::render(f, f.area(), &h.pane))
            .unwrap();
        let b = t.backend().buffer().clone();
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let before = draw(&h);
    assert!(before.contains("a question about the repo"), "{before}");
    slash(&mut h, "/clear");
    let short = h.pane.info.session.chars().take(8).collect::<String>();
    let after = draw(&h);
    assert!(
        after.contains(&format!(
            "context cleared · receipt saved · new session {short}"
        )),
        "{after}"
    );
    assert!(!after.contains("a question about the repo"), "{after}");
    assert!(!after.contains("an answer"), "{after}");
    let status = govrun_native::full::status_line_text(&h.pane, 110);
    assert!(status.contains("$0.00"), "{status}");
}

/// What you typed before stays on ↑ after `/clear`; the grants of the old
/// session do not reach the new agent.
#[test]
fn clear_keeps_the_input_history_and_the_repository_grants_go() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![text("an answer")], true)).unwrap();
    let key = |h: &mut govrun_native::Harness, code: KeyCode| {
        let a = h.pane.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        h.act(a);
        h.settle(wait());
    };
    for c in "a typed question walrus".chars() {
        key(&mut h, KeyCode::Char(c));
    }
    key(&mut h, KeyCode::Enter);
    assert_eq!(h.pane.totals.turns, 1);
    slash(&mut h, "/permissions fetch allow");
    let granted = |h: &govrun_native::Harness| {
        infos(h).iter().any(|l| {
            l.trim_start_matches(['·', ' ']).starts_with("fetch") && l.ends_with("· this session")
        })
    };
    h.pane.items.clear();
    slash(&mut h, "/permissions");
    assert!(granted(&h), "{:?}", infos(&h));

    slash(&mut h, "/clear");
    h.pane.items.clear();
    slash(&mut h, "/permissions");
    assert!(!granted(&h), "the grant is gone: {:?}", infos(&h));
    // ↑ brings the earlier input back.
    h.pane.input.clear();
    key(&mut h, KeyCode::Up);
    assert_eq!(h.pane.input, "a typed question walrus");
}
