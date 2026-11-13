//! `/cd <path>`: the user moves the session to another folder; the agent
//! never can. Scripted provider, no network.

use std::collections::VecDeque;
use std::path::PathBuf;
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
    /// Where the session starts.
    ws: PathBuf,
    /// Where `/cd` moves it: a sibling folder with its own `.govrun/`.
    other: PathBuf,
    audit: LocalAudit,
    seen: Seen,
    user_config: PathBuf,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    let other = dir.path().join("other");
    for d in [&ws, &other] {
        std::fs::create_dir_all(d.join(".govrun")).unwrap();
    }
    let ws = ws.canonicalize().unwrap();
    let other = other.canonicalize().unwrap();
    std::fs::write(ws.join(".govrun/brief.md"), "brief-marker-repo\n").unwrap();
    std::fs::write(other.join(".govrun/brief.md"), "brief-marker-other\n").unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let user_config = dir.path().join("config.toml");
    Rig {
        _dir: dir,
        ws,
        other,
        audit,
        seen: Arc::default(),
        user_config,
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
        user_config: Some(r.user_config.clone()),
        images: Some(Default::default()),
        notifier: None,
    }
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

fn say(h: &mut govrun_native::Harness, text: &str) {
    h.act(PaneAction::Submit(text.to_string()));
    h.settle(wait());
}

fn answer(h: &mut govrun_native::Harness, allow: bool) {
    h.act(PaneAction::Answer {
        ask_id: govrun_native::cd::CD_ASK.to_string(),
        allow,
    });
    h.settle(wait());
}

/// Answers the ask on screen no; its summary and reason.
fn deny_shown(h: &mut govrun_native::Harness) -> String {
    let ask = h.pane.ask.clone().expect("an ask on screen");
    let shown = format!(
        "{} · {}",
        ask.summary,
        ask.reason.clone().unwrap_or_default()
    );
    h.act(PaneAction::Answer {
        ask_id: ask.ask_id.clone(),
        allow: false,
    });
    h.settle(wait());
    shown
}

/// `/cd ../other`, answered yes.
fn cd_other(h: &mut govrun_native::Harness) {
    slash(h, "/cd ../other");
    assert!(
        h.pane
            .ask
            .as_ref()
            .is_some_and(|a| a.summary.starts_with("move the workspace to ")),
        "{:?}",
        h.pane.ask
    );
    answer(h, true);
}

fn finish_reasons(events: &[Event]) -> Vec<Option<FinishReason>> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::TaskFinished { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect()
}

fn started_in(events: &[Event]) -> Option<(String, Option<Uuid>)> {
    events.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { cwd, continues, .. } => Some((cwd.clone(), *continues)),
        _ => None,
    })
}

#[test]
fn cd_starts_a_new_session_in_the_folder_with_its_own_policy_and_audit() {
    let r = rig();
    // The new folder's policy enforces: its own rules load there.
    std::fs::write(r.other.join(".govrun/policy.toml"), "enforce = true\n").unwrap();
    let back = r.ws.join("back.txt");
    let script = vec![
        text("first answer"),
        tool(
            "c1",
            "write",
            json!({ "path": "made.txt", "content": "here\n" }),
        ),
        text("Wrote."),
        tool(
            "c2",
            "write",
            json!({ "path": back.to_str().unwrap(), "content": "no\n" }),
        ),
        text("Tried."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    assert!(!h.pane.info.enforced);
    say(&mut h, "hello");
    let old_task = h.task_id;
    let old_session = h.pane.info.session.clone();
    cd_other(&mut h);

    assert_ne!(h.task_id, old_task);
    assert_ne!(h.pane.info.session, old_session);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.other.as_path()));
    assert!(h.pane.info.enforced, "the new folder's policy enforces");
    assert_eq!(h.name, "other", "the title and the tile follow the folder");
    // The old task ended as a normal end; the new one starts in the folder
    // and names the one it continues.
    assert_eq!(
        finish_reasons(&r.audit.read_task(old_task).unwrap()),
        vec![Some(FinishReason::Completed)]
    );
    let new = r.audit.read_task(h.task_id).unwrap();
    assert_eq!(
        started_in(&new),
        Some((r.other.display().to_string(), Some(old_task)))
    );
    assert!(
        new.iter().any(|e| matches!(
            &e.kind,
            EventKind::GuideApplied { source, .. } if source == ".govrun/brief.md"
        )),
        "the new folder's brief"
    );

    // Writes land in the new folder; the old one is outside now.
    say(&mut h, "write here");
    assert_eq!(
        std::fs::read_to_string(r.other.join("made.txt")).unwrap(),
        "here\n"
    );
    assert!(!r.ws.join("made.txt").exists());
    say(&mut h, "write back there");
    assert!(!back.exists(), "the old folder is outside the fence now");
    let last = r.seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.contains("brief-marker-other"), "the new brief");
    assert!(!last.contains("brief-marker-repo"), "not the old one");
    assert!(
        !last.contains("first answer"),
        "the old conversation is gone"
    );
    assert!(
        r.other.join(".govrun/sessions").is_dir(),
        "the new session logs in the new folder"
    );
}

#[test]
fn cd_asks_first_and_n_keeps_the_session() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let before = h.task_id;
    slash(&mut h, "/cd ../other");
    // Nothing moved before the answer.
    assert_eq!(h.task_id, before);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.ws.as_path()));
    let ask = h.pane.ask.clone().expect("the question");
    assert_eq!(
        ask.summary,
        "move the workspace to ".to_string() + &r.other.display().to_string() + "?"
    );
    assert!(
        ask.reason
            .as_deref()
            .is_some_and(|w| w.starts_with("writes will be allowed there") && w.ends_with("y/n")),
        "{ask:?}"
    );
    answer(&mut h, false);
    assert!(h.pane.ask.is_none());
    assert_eq!(h.task_id, before);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.ws.as_path()));
    assert!(
        infos(&h).contains(&format!(
            "cd: cancelled · the session stays in {}",
            r.ws.display()
        )),
        "{:?}",
        infos(&h)
    );
    assert!(finish_reasons(&r.audit.read_task(before).unwrap()).is_empty());
}

#[test]
fn cd_refuses_bad_paths_root_home_and_a_running_turn() {
    let r = rig();
    std::fs::write(r.ws.join("file.txt"), "x").unwrap();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let before = h.task_id;
    for (cmd, said) in [
        ("/cd /", "cd: not moved: it is the filesystem root"),
        ("/cd ~", "cd: not moved: it is your home folder"),
        ("/cd ../nope", "does not exist"),
        ("/cd file.txt", "is not a folder"),
        ("/cd .", "is the workspace already"),
    ] {
        h.pane.items.clear();
        slash(&mut h, cmd);
        assert!(h.pane.ask.is_none(), "{cmd}: no question");
        assert!(
            infos(&h).iter().any(|l| l.contains(said)),
            "{cmd}: {:?}",
            infos(&h)
        );
    }
    // `/cd` alone shows where the session is and what it may read.
    h.pane.items.clear();
    slash(&mut h, "/cd");
    assert_eq!(infos(&h)[0], format!("workspace · {}", r.ws.display()));
    // A running turn.
    h.pane.items.clear();
    h.pane.begin_turn("working");
    h.act(PaneAction::Slash("/cd ../other".to_string()));
    assert_eq!(
        infos(&h),
        vec!["a turn is running · /cd after it".to_string()]
    );
    assert!(h.pane.ask.is_none());
    assert_eq!(h.task_id, before);
    drop(h);

    // A queue run and a launcher's child stay where they started.
    let mut q = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    q.set_unattended(true);
    slash(&mut q, "/cd ../other");
    assert_eq!(
        infos(&q).last().unwrap(),
        "a queue run is going · /cd after it"
    );
    drop(q);
    let mut c = govrun_native::prepare(setup(&r, vec![], false)).unwrap();
    slash(&mut c, "/cd ../other");
    assert!(
        infos(&c)
            .last()
            .unwrap()
            .starts_with("cd: this session is a launcher's child"),
        "{:?}",
        infos(&c)
    );
    assert!(c.pane.ask.is_none());
}

#[test]
fn cd_carries_the_model_mode_and_drawer_but_not_fence_grants_or_confirms() {
    let r = rig();
    let proposes = "[egress]\nallow = [\"example.org\"]\n";
    std::fs::write(r.ws.join(".govrun/policy.toml"), proposes).unwrap();
    std::fs::write(r.other.join(".govrun/policy.toml"), proposes).unwrap();
    let third = r.ws.parent().unwrap().join("third");
    std::fs::create_dir_all(&third).unwrap();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let model = h.pane.totals.model.clone();
    slash(&mut h, "/mode enforce");
    assert!(h.pane.info.enforced);
    h.pane.drawer = true;
    slash(&mut h, "/egress confirm");
    assert!(
        infos(&h)
            .iter()
            .any(|l| l.starts_with("repository proposals confirmed")),
        "{:?}",
        infos(&h)
    );
    slash(&mut h, "/add-dir ../third");
    h.act(PaneAction::Answer {
        ask_id: govrun_native::undo::ADD_DIR_ASK.to_string(),
        allow: true,
    });
    h.settle(wait());
    h.pane.items.clear();
    slash(&mut h, "/roots");
    assert!(
        infos(&h).iter().any(|l| l.contains("read+write")),
        "{:?}",
        infos(&h)
    );

    cd_other(&mut h);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.other.as_path()));
    assert_eq!(h.pane.totals.model, model, "the model carries over");
    assert!(h.pane.info.enforced, "the mode carries over");
    assert!(h.pane.drawer, "the drawer stays");
    h.pane.items.clear();
    slash(&mut h, "/roots");
    let roots = infos(&h);
    assert_eq!(roots[0], format!("workspace · {}", r.other.display()));
    assert!(!roots.iter().any(|l| l.contains("read+write")), "{roots:?}");
    assert!(
        roots.contains(&"no session grants · a read outside asks first".to_string()),
        "{roots:?}"
    );
    h.pane.items.clear();
    slash(&mut h, "/egress");
    assert!(
        infos(&h).contains(&"egress: repository · example.org · proposed, not applied".to_string()),
        "the old repository's confirmation stays there: {:?}",
        infos(&h)
    );
}

#[test]
fn cd_is_not_a_tool_and_attached_screens_cannot_run_it() {
    for a in [
        PaneAction::Slash("/cd /tmp".into()),
        PaneAction::Submit("/cd ../other".into()),
    ] {
        assert_eq!(
            govrun_native::attached_refusal(&a).as_deref(),
            Some("/cd runs on the first screen only"),
            "{a:?}"
        );
    }
    // Showing where the session is is fine anywhere; the answer is not.
    assert!(govrun_native::attached_refusal(&PaneAction::Slash("/cd".into())).is_none());
    assert!(
        govrun_native::attached_refusal(&PaneAction::Answer {
            ask_id: govrun_native::cd::CD_ASK.to_string(),
            allow: true,
        })
        .is_some()
    );

    // The model has no `cd` tool and no word of `/cd` in what it is
    // given; a call to one moves nothing. The fence's refusal names it.
    let r = rig();
    let outside = r.other.join("x.txt");
    let script = vec![
        tool("c1", "cd", json!({ "path": r.other.to_str().unwrap() })),
        tool(
            "c2",
            "write",
            json!({ "path": outside.to_str().unwrap(), "content": "x\n" }),
        ),
        text("Could not."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    let before = h.task_id;
    say(&mut h, "work in the other folder");
    // The write outside asks; a no leaves nothing written.
    let shown = deny_shown(&mut h);
    assert!(shown.contains("write outside the workspace"), "{shown}");
    assert!(!outside.exists());
    let seen = r.seen.lock().unwrap().clone();
    let first: Value = serde_json::from_str(&seen[0]).unwrap();
    let names: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.contains(&"cd"), "{names:?}");
    assert!(!seen[0].contains("/cd"), "no conduct text names it");
    assert!(
        seen.last()
            .unwrap()
            .contains("write outside the workspace refused")
    );
    assert_eq!(h.task_id, before);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.ws.as_path()));
    assert!(!outside.exists());
}

#[test]
fn the_old_session_ends_with_a_receipt_and_a_note() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![text("an answer")], true)).unwrap();
    say(&mut h, "a question");
    let old_task = h.task_id;
    let old_session = h.pane.info.session.clone();
    cd_other(&mut h);
    let short: String = h.pane.info.session.chars().take(8).collect();
    assert_eq!(
        infos(&h),
        vec![format!(
            "moved to {} · the last session ended · receipt saved · new session {short}",
            r.other.display()
        )]
    );
    // The receipt is in the old folder, as on quit; its log says where the
    // session went.
    let sessions = r.ws.join(".govrun/sessions");
    let receipt = sessions.join(format!("{old_session}.receipt.md"));
    assert!(receipt.exists(), "{}", receipt.display());
    assert!(
        std::fs::read_to_string(&receipt)
            .unwrap()
            .contains("completed"),
        "the receipt names a normal end"
    );
    let log = std::fs::read_to_string(sessions.join(format!("{old_session}.jsonl"))).unwrap();
    // The log is JSON lines: a Windows path's backslashes are escaped.
    let left = serde_json::to_string(&format!("left for {} (/cd)", r.other.display())).unwrap();
    assert!(log.contains(left.trim_matches('"')), "{log}");
    assert_eq!(
        finish_reasons(&r.audit.read_task(old_task).unwrap()),
        vec![Some(FinishReason::Completed)]
    );
    // Nothing of the new session lands in the old folder.
    assert!(
        !sessions
            .join(format!("{}.receipt.md", h.pane.info.session))
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn cd_refuses_when_the_target_changed_between_ask_and_answer() {
    let r = rig();
    let keys = r.ws.parent().unwrap().join("keys");
    std::fs::create_dir_all(&keys).unwrap();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    let before = h.task_id;
    slash(&mut h, "/cd ../other");
    assert!(h.pane.ask.is_some());
    // While the question is open nothing else starts: no turn, no command.
    say(&mut h, "swap the folder");
    slash(&mut h, "/mode enforce");
    assert!(r.seen.lock().unwrap().is_empty(), "no model call");
    assert_eq!(
        infos(&h)
            .iter()
            .filter(|l| *l == govrun_native::cd::ANSWER_FIRST)
            .count(),
        2,
        "{:?}",
        infos(&h)
    );
    // The folder is swapped for a link before the answer.
    std::fs::rename(&r.other, r.ws.parent().unwrap().join("other-was")).unwrap();
    std::os::unix::fs::symlink(&keys, &r.other).unwrap();
    answer(&mut h, true);
    assert!(
        infos(&h).contains(&format!(
            "cd: {} changed since the question · nothing moved",
            r.other.display()
        )),
        "{:?}",
        infos(&h)
    );
    assert_eq!(h.task_id, before);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.ws.as_path()));
    assert!(finish_reasons(&r.audit.read_task(before).unwrap()).is_empty());
}

#[test]
fn a_session_auto_or_manual_holds_across_cd() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    slash(&mut h, "/auto on");
    assert!(h.pane.auto_approve);
    cd_other(&mut h);
    assert!(
        h.pane.auto_approve,
        "the session's /auto on holds after /cd"
    );
    slash(&mut h, "/manual");
    assert!(!h.pane.auto_approve);
    say(&mut h, "hello");
    assert!(!h.pane.auto_approve, "/manual holds through the loop");
}

#[cfg(unix)]
#[test]
fn the_shells_own_cd_does_not_move_the_fence() {
    let r = rig();
    let script = vec![
        tool(
            "c1",
            "bash",
            json!({ "command": format!("cd {}", r.other.display()) }),
        ),
        tool(
            "c2",
            "write",
            json!({ "path": "after-cd.txt", "content": "x\n" }),
        ),
        text("Done."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    let before = h.task_id;
    say(&mut h, "cd there and write");
    assert_eq!(h.task_id, before);
    assert_eq!(h.pane.files_root.as_deref(), Some(r.ws.as_path()));
    assert!(
        r.ws.join("after-cd.txt").exists(),
        "the write stays in the workspace"
    );
    assert!(!r.other.join("after-cd.txt").exists());
}

#[test]
fn a_shell_write_outside_asks_and_a_no_refuses_it() {
    // A bash redirect outside the workspace is a floor ask (2 November
    // 2026); a no refuses it and the model's result says so.
    let r = rig();
    let script = vec![
        tool(
            "c1",
            "bash",
            json!({ "command": "echo x > /nonexistent-govrun-task123/x.txt" }),
        ),
        text("Could not."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    say(&mut h, "write it there");
    let shown = deny_shown(&mut h);
    assert!(shown.contains("outside the workspace"), "{shown}");
    let seen = r.seen.lock().unwrap().clone();
    let last = seen.last().unwrap();
    assert!(last.contains("blocked"), "{last}");
}
