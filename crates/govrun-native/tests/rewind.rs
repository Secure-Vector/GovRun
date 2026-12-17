//! `/rewind <n>`: back to before a turn of this run, its files, its
//! transcript and the model's memory. Scripted provider, no network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{HarnessArgs, ProviderFactory, Setup, Step};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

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

fn users(h: &govrun_native::Harness) -> Vec<String> {
    h.pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::User(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn submit(h: &mut govrun_native::Harness, t: &str) {
    h.act(PaneAction::Submit(t.to_string()));
    h.settle(wait());
}

fn read(r: &Rig, f: &str) -> Option<String> {
    std::fs::read_to_string(r.ws.join(f)).ok()
}

/// Three turns: a question, an edit of `notes.txt`, a new `new.txt`.
fn three_turns() -> Vec<Response> {
    vec![
        text("one"),
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
        ),
        text("Changed."),
        tool(
            "c2",
            "write",
            json!({ "path": "new.txt", "content": "fresh\n" }),
        ),
        text("Wrote."),
    ]
}

fn run_three(h: &mut govrun_native::Harness) {
    for t in ["first ask zebra", "edit ask okapi", "write ask lemur"] {
        submit(h, t);
    }
}

#[test]
fn rewind_restores_the_files_cuts_the_transcript_and_the_model_forgets() {
    let r = rig();
    let mut script = three_turns();
    script.push(text("after the rewind"));
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    run_three(&mut h);
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("ALPHA\nbeta\n"));
    assert_eq!(read(&r, "new.txt").as_deref(), Some("fresh\n"));

    slash(&mut h, "/rewind 2");

    // The files are as they were before turn 2 began.
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("alpha\nbeta\n"));
    assert_eq!(read(&r, "new.txt"), None);
    // The transcript ends before turn 2's message, with the one row.
    assert_eq!(users(&h), vec!["first ask zebra"]);
    assert_eq!(
        infos(&h).last().unwrap(),
        "rewound to before turn 2 · 2 files restored · the model forgets turns 2 to 3 · /undo u1 brings the files back"
    );
    assert!(h.pane.timeline.iter().all(|t| t.number < 2));
    // The log keeps every line and adds the rewind.
    let log = std::fs::read_to_string(
        r.ws.join(".govrun/sessions")
            .join(format!("{}.jsonl", h.pane.info.session)),
    )
    .unwrap();
    assert!(log.contains("edit ask okapi"), "append-only");
    assert!(log.contains(r#""t":"rewind","to_turn":2"#), "{log}");

    // The next turn is turn 2 again, and the model never sees 2 or 3.
    submit(&mut h, "fresh ask quokka");
    let last = r.seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.contains("first ask zebra"), "{last}");
    assert!(last.contains("fresh ask quokka"));
    assert!(!last.contains("edit ask okapi"), "{last}");
    assert!(!last.contains("write ask lemur"), "{last}");
    assert_eq!(h.pane.timeline.last().unwrap().number, 2);
    assert_eq!(users(&h), vec!["first ask zebra", "fresh ask quokka"]);
}

#[test]
fn rewind_without_a_number_lists_recent_turns() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    slash(&mut h, "/rewind");
    assert_eq!(
        infos(&h).last().unwrap(),
        "rewind: no turns in this run yet"
    );
    for n in 1..=10 {
        submit(&mut h, &format!("ask number {n} {}", "x".repeat(80)));
    }
    h.pane.items.clear();
    slash(&mut h, "/rewind");
    let said = infos(&h);
    assert_eq!(
        said[0],
        "turns of this run · /rewind <turn> goes back to before it"
    );
    assert_eq!(said.len(), 9, "{said:#?}");
    let x = "x".repeat(60 - "ask number 3 ".len());
    assert_eq!(said[1], format!("3  ask number 3 {x}"));
    assert!(said[8].starts_with("10  ask number 10 x"), "{}", said[8]);
    assert_eq!(said[8].chars().count(), "10  ".len() + 60);
    assert!(
        govrun_native::slash::parse("/rewind two").is_err(),
        "a turn is a number"
    );
}

#[test]
fn rewind_is_refused_mid_turn_for_an_unknown_turn_and_unattended() {
    // Mid-turn: the turn is on, the loop has not answered yet.
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    submit(&mut h, "one ask");
    h.pane.begin_turn("working");
    h.act(PaneAction::Slash("/rewind 1".to_string()));
    assert_eq!(infos(&h).last().unwrap(), "stop the turn first (Ctrl-C)");
    assert_eq!(users(&h), vec!["one ask", "working"]);
    drop(h);

    // A turn that has not happened, and one before this run.
    let r = rig();
    run_child_with(&r, &["earlier ask", "earlier again"]);
    let id = govrun_native::session::list(&r.ws)[0].id.clone();
    let mut s = setup(&r, vec![], true);
    s.args.resume = Some(id);
    let mut h = govrun_native::prepare(s).unwrap();
    submit(&mut h, "this run ask");
    slash(&mut h, "/rewind 4");
    assert_eq!(
        infos(&h).last().unwrap(),
        "rewind: turn 4 is now · nothing to rewind"
    );
    slash(&mut h, "/rewind 1");
    assert_eq!(
        infos(&h).last().unwrap(),
        "rewind: turn 1 is not in this run · /rewind reaches back to turn 3, the first of this run"
    );
    assert!(users(&h).iter().any(|u| u == "this run ask"));
    drop(h);

    // A queue run: nobody to rewind for.
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    submit(&mut h, "one ask");
    h.set_unattended(true);
    slash(&mut h, "/rewind 1");
    assert_eq!(infos(&h).last().unwrap(), "rewind: nobody to rewind for");
    assert_eq!(users(&h), vec!["one ask"]);
}

fn run_child_with(r: &Rig, inputs: &[&str]) {
    govrun_native::run_child_with(
        setup(r, vec![], true),
        inputs.iter().map(|i| Step::Input(i.to_string())).collect(),
    )
    .unwrap();
}

#[test]
fn a_resume_after_a_rewind_does_not_replay_the_cut_turns() {
    let r = rig();
    run_child_with(
        &r,
        &[
            "alpha ask zebra",
            "beta ask okapi",
            "gamma ask lemur",
            "/rewind 2",
            "delta ask quokka",
        ],
    );
    let id = govrun_native::session::list(&r.ws)[0].id.clone();
    let mut s = setup(&r, vec![], true);
    s.args.resume = Some(id);
    let mut h = govrun_native::prepare(s).unwrap();
    // The pane shows the turns that stand.
    let shown = format!("{:?}", h.pane.items);
    assert!(shown.contains("alpha ask zebra"), "{shown}");
    assert!(shown.contains("delta ask quokka"), "{shown}");
    assert!(!shown.contains("beta ask okapi"), "{shown}");
    assert!(!shown.contains("gamma ask lemur"), "{shown}");
    // The model gets them too, and nothing of the cut turns.
    r.seen.lock().unwrap().clear();
    submit(&mut h, "next ask");
    let last = r.seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.contains("alpha ask zebra"), "{last}");
    assert!(last.contains("delta ask quokka"), "{last}");
    assert!(!last.contains("beta ask okapi"), "{last}");
    assert!(!last.contains("gamma ask lemur"), "{last}");
    // The pane numbers the turn as the ledger does: turn 3, not 4.
    assert_eq!(h.pane.timeline.last().unwrap().number, 3);
    slash(&mut h, "/rewind 3");
    assert!(
        infos(&h)
            .last()
            .unwrap()
            .starts_with("rewound to before turn 3 · no file changes · the model forgets turn 3"),
        "{:?}",
        infos(&h)
    );
    submit(&mut h, "after ask");
    let last = r.seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.contains("delta ask quokka"), "{last}");
    assert!(!last.contains("next ask"), "{last}");
}

#[test]
fn a_file_edited_in_two_turns_rewinds_to_before_the_first_and_undo_restores_the_second() {
    let r = rig();
    let script = vec![
        text("one"),
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
        ),
        text("Changed."),
        tool(
            "c2",
            "edit",
            json!({ "path": "notes.txt", "old": "beta", "new": "BETA" }),
        ),
        text("Changed again."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true)).unwrap();
    run_three(&mut h);
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("ALPHA\nBETA\n"));
    slash(&mut h, "/rewind 2");
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("alpha\nbeta\n"));
    assert!(
        infos(&h)
            .last()
            .unwrap()
            .starts_with("rewound to before turn 2 · 1 file restored · the model"),
        "{:?}",
        infos(&h)
    );
    // One undo, no question: the file holds what the rewind left.
    slash(&mut h, "/undo u1");
    assert!(h.pane.ask.is_none(), "{:?}", h.pane.ask);
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("ALPHA\nBETA\n"));
}

#[test]
fn rewind_refusals_for_a_compacted_turn_an_open_ask_and_a_child() {
    // A turn a fold took.
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    // Enough text that `/compact` folds (past a tenth of the window).
    let chars = h.pane.info.window as usize * 4 * 15 / 100 / 8;
    for n in 1..=8 {
        submit(&mut h, &format!("ask {n} {}", "words ".repeat(chars / 6)));
    }
    slash(&mut h, "/compact");
    h.pane.list = None;
    h.act(PaneAction::ListPick {
        kind: govrun_native::list::ListKind::Compact,
        key: "apply".into(),
    });
    h.settle(wait());
    assert!(h.pane.totals.compactions > 0, "{:?}", infos(&h));
    slash(&mut h, "/rewind 2");
    let said = infos(&h).last().cloned().unwrap();
    assert!(
        said.starts_with("rewind: turn 2 was compacted · /rewind reaches back to turn "),
        "{:?}",
        infos(&h)
    );
    assert_eq!(h.pane.timeline.last().unwrap().number, 8, "nothing cut");
    drop(h);

    // An open ask.
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true)).unwrap();
    submit(&mut h, "one ask");
    h.pane.apply(govrun_native::observer::PaneEvent::Ask(
        govrun_agent::AskView {
            ask_id: "a1".to_string(),
            subject: String::new(),
            tool: "bash".to_string(),
            summary: "run it?".to_string(),
            reason: None,
            decision: None,
        },
    ));
    h.act(PaneAction::Slash("/rewind 1".to_string()));
    assert_eq!(infos(&h).last().unwrap(), "answer the ask first (y or n)");
    drop(h);

    // A launcher's child ends instead.
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], false)).unwrap();
    submit(&mut h, "one ask");
    slash(&mut h, "/rewind 1");
    assert_eq!(
        infos(&h).last().unwrap(),
        "rewind: this session is a launcher's child · children end instead"
    );
    assert_eq!(users(&h), vec!["one ask"]);
}

#[test]
fn undo_after_a_rewind_brings_the_files_back() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, three_turns(), true)).unwrap();
    run_three(&mut h);
    slash(&mut h, "/rewind 2");
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("alpha\nbeta\n"));
    assert_eq!(read(&r, "new.txt"), None);
    slash(&mut h, "/undo u1");
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("ALPHA\nbeta\n"));
    assert_eq!(read(&r, "new.txt").as_deref(), Some("fresh\n"));
    assert!(
        infos(&h)
            .last()
            .unwrap()
            .starts_with("undo patch · 2 files"),
        "{:?}",
        infos(&h)
    );
}

#[test]
fn rewind_is_audited_with_the_turn_and_file_count() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, three_turns(), true)).unwrap();
    run_three(&mut h);
    // The user's own edit after the agent's: restored anyway, and said.
    std::fs::write(r.ws.join("new.txt"), "mine\n").unwrap();
    slash(&mut h, "/rewind 3");
    assert_eq!(read(&r, "new.txt"), None);
    assert_eq!(read(&r, "notes.txt").as_deref(), Some("ALPHA\nbeta\n"));
    assert_eq!(
        infos(&h).last().unwrap(),
        "rewound to before turn 3 · 1 file restored · 1 had your own later edits · the model forgets turn 3 · /undo u1 brings the files back"
    );
    let events = r.audit.read_task(h.task_id).unwrap();
    let t = tags(&events);
    let undo = t.iter().position(|t| t == "undo").expect("the file's undo");
    let rewind = t.iter().position(|t| t == "rewind").expect("the rewind");
    assert!(undo < rewind, "{t:?}");
    match &events[rewind].kind {
        EventKind::Rewind { to_turn, files, by } => {
            assert_eq!((*to_turn, *files, by.as_str()), (3, 1, "user"));
        }
        other => panic!("{other:?}"),
    }
    match &events[undo].kind {
        EventKind::Undo { path, .. } => assert!(path.ends_with("new.txt"), "{path}"),
        other => panic!("{other:?}"),
    }
}
