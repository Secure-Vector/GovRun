//! The learning record from the harness's side. One row per
//! finished task (and its `learning` audit event), `/rate`, the proactive
//! rating line, the quiet signals, and the record's privacy. A scripted
//! LLM and a temporary user config; nothing reaches the network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_learn::record::{self, RATE_LINE};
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

fn key(h: &mut Harness, code: KeyCode) {
    let a = h.pane.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    h.act(a);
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

/// How many times the proactive line showed.
fn asked(h: &Harness) -> usize {
    h.pane
        .notices
        .iter()
        .filter(|n| n.text == RATE_LINE)
        .count()
}

fn finish(h: Harness) -> (Vec<Event>, Vec<String>) {
    let (events, _, receipt) = h.finish_with_receipt(Finish::Completed, Duration::from_secs(10));
    let lines = receipt
        .map(|r| r.plain(govrun_native::receipt::WIDTH))
        .unwrap_or_default();
    (events, lines)
}

fn learning_events(events: &[Event]) -> Vec<(String, String, String, Option<i32>)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Learning {
                fingerprint,
                approach,
                check,
                exit,
                ..
            } => Some((fingerprint.clone(), approach.clone(), check.clone(), *exit)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_finished_task_writes_one_learning_row_and_an_audit_event() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            bash("c1", "ls"),
            text("Listed."),
            text("Working on it."),
            bash("c2", "touch done.txt"),
            text("Created it."),
        ],
    );
    let task = "list the files next to src/lib.rs";
    submit(&mut h, task);
    let rows = record::load(&r.ws);
    assert_eq!(rows.len(), 1, "{:#?}", lines(&h));
    let row = &rows[0];
    assert_eq!(row.task_fingerprint, record::fingerprint(task));
    assert_eq!(row.model, h.pane.info.model);
    assert!(!row.model.is_empty());
    assert_eq!((row.attempt, row.approach.as_str()), (1, "plain"));
    assert_eq!((row.check.as_str(), row.exit), ("none", None));
    assert_eq!((row.turns, row.tools), (1, 1));
    assert_eq!((row.stop.as_str(), row.source.as_str()), ("met", "session"));
    assert_eq!((row.rating, row.quiet.len()), (None, 0));
    assert!(row.cost_usd > 0.0);
    // The text is never kept: only its hash.
    let raw = std::fs::read_to_string(record::record_path(&r.ws)).unwrap();
    assert!(!raw.contains("list the files"), "{raw}");

    // A goal run is one task: one row, its check and exit code.
    slash(&mut h, "/goal make the marker --check \"test -f done.txt\"");
    let rows = record::load(&r.ws);
    assert_eq!(rows.len(), 2, "{:#?}", lines(&h));
    let g = &rows[1];
    assert_eq!((g.check.as_str(), g.exit), ("passed", Some(0)));
    assert_eq!((g.source.as_str(), g.stop.as_str()), ("goal", "met"));
    assert_eq!(g.turns, 2);
    assert_eq!(g.task_fingerprint, record::fingerprint("make the marker"));

    let (events, receipt) = finish(h);
    let ev = learning_events(&events);
    assert_eq!(
        ev,
        vec![
            (
                record::fingerprint(task),
                "plain".into(),
                "none".into(),
                None
            ),
            (
                record::fingerprint("make the marker"),
                "plain".into(),
                "passed".into(),
                Some(0)
            ),
        ]
    );
    assert!(
        receipt.iter().any(|l| l.contains(
            "recorded for learning · approach plain · check passed · rate it with /rate"
        )),
        "{receipt:#?}"
    );
}

#[test]
fn rate_sets_the_last_rows_rating_and_is_audited() {
    let r = rig("");
    let mut h = harness(&r, vec![bash("c1", "ls"), text("Listed.")]);
    slash(&mut h, "/rate 3");
    assert!(has(&h, "nothing to rate yet"), "{:#?}", lines(&h));
    submit(&mut h, "list the files");
    slash(&mut h, "/rate 5");
    assert!(has(&h, "rate takes 1, 2 or 3"));
    slash(&mut h, "/rate 3");
    assert!(has(&h, "rated 3 · thanks"), "{:#?}", lines(&h));
    assert_eq!(record::load(&r.ws)[0].rating, Some(3));
    // Rated again: the last answer stands.
    slash(&mut h, "/rate 2");
    assert_eq!(record::load(&r.ws)[0].rating, Some(2));
    let (events, _) = finish(h);
    let ratings: Vec<(u8, String, String)> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Rating {
                value,
                approach,
                task,
            } => Some((*value, approach.clone(), task.clone())),
            _ => None,
        })
        .collect();
    let fp = record::fingerprint("list the files");
    assert_eq!(
        ratings,
        vec![(3, "plain".into(), fp.clone()), (2, "plain".into(), fp)]
    );
}

#[test]
fn the_proactive_line_shows_at_most_every_n_tasks_once_a_day_and_never_after_a_check() {
    let r = rig("[learning]\nevery = 2\n");
    let mut script = Vec::new();
    for i in 0..5 {
        script.push(bash(&format!("c{i}"), "ls"));
        script.push(text("Listed."));
    }
    let mut h = harness(&r, script);
    submit(&mut h, "task one");
    assert_eq!(asked(&h), 0);
    submit(&mut h, "task two");
    assert_eq!(asked(&h), 1, "{:#?}", lines(&h));
    assert_eq!(h.pane.notice_shown(), Some(RATE_LINE));
    // A key on the line rates the task.
    key(&mut h, KeyCode::Char('2'));
    assert_eq!(record::load(&r.ws)[1].rating, Some(2));
    assert!(has(&h, "rated 2 · thanks"));
    // Two more tasks: due by count, but one line a day.
    submit(&mut h, "task three");
    submit(&mut h, "task four");
    assert_eq!(asked(&h), 1);
    // A day later the next one shows; Enter skips it.
    let mut st = record::load_state(&r.ws);
    st.last = st.last.map(|t| t - chrono::Duration::hours(30));
    record::save_state(&r.ws, &st).unwrap();
    submit(&mut h, "task five");
    assert_eq!(asked(&h), 2);
    key(&mut h, KeyCode::Enter);
    assert!(record::load_state(&r.ws).skipped);
    assert_eq!(record::load(&r.ws)[4].rating, None);
    // A task that had a check never asks: the check gave the reward.
    let st = record::LineState {
        since: 5,
        ..Default::default()
    };
    record::save_state(&r.ws, &st).unwrap();
    slash(&mut h, "/goal make it --check \"true\"");
    assert_eq!(record::load(&r.ws).last().unwrap().check, "passed");
    assert_eq!(asked(&h), 2, "{:#?}", lines(&h));
}

#[test]
fn rating_off_hides_the_line_and_rate_still_works() {
    let r = rig("[learning]\nrating = \"off\"\nevery = 1\n");
    let mut h = harness(
        &r,
        vec![
            bash("c1", "ls"),
            text("Listed."),
            bash("c2", "ls"),
            text("Listed."),
        ],
    );
    submit(&mut h, "task one");
    submit(&mut h, "task two");
    assert_eq!(asked(&h), 0, "{:#?}", lines(&h));
    slash(&mut h, "/rate 1");
    assert!(has(&h, "rated 1 · thanks"));
    assert_eq!(record::load(&r.ws)[1].rating, Some(1));
    // A key while no line shows is typed, never a rating.
    let a = h
        .pane
        .on_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
    assert!(matches!(a, PaneAction::None), "{a:?}");
    assert_eq!(h.pane.input, "3");
}

#[test]
fn quiet_signals_fill_the_last_row() {
    let r = rig("");
    std::fs::write(r.ws.join("notes.txt"), "alpha\n").unwrap();
    let mut h = harness(
        &r,
        vec![
            tool(
                "c1",
                "edit",
                json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
            ),
            text("Changed."),
            tool(
                "c2",
                "edit",
                json!({ "path": "notes.txt", "old": "alpha", "new": "Alpha" }),
            ),
            text("Changed."),
            text("Nothing to do."),
        ],
    );
    let task = "shout the first line of notes.txt";
    submit(&mut h, task);
    // `/undo` right after the task: `undo_after`.
    slash(&mut h, "/undo");
    assert!(has(&h, "undone · notes.txt"), "{:#?}", lines(&h));
    assert_eq!(record::load(&r.ws)[0].quiet, ["undo_after"]);
    // The same task again within 30 minutes: the earlier row is `rerun`.
    submit(&mut h, task);
    let rows = record::load(&r.ws);
    assert_eq!(rows[0].quiet, ["undo_after", "rerun"]);
    assert!(rows[1].quiet.is_empty());
    // The file the task edited, changed outside GovRun within 10 minutes:
    // `re_edited`, judged when the next task starts.
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(r.ws.join("notes.txt"), "by hand\n").unwrap();
    submit(&mut h, "something else");
    let rows = record::load(&r.ws);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].quiet, ["re_edited"]);
    assert!(rows[2].quiet.is_empty());
}

#[cfg(unix)]
#[test]
fn the_record_is_private_never_from_policy_and_the_agent_cannot_write_it() {
    use std::os::unix::fs::PermissionsExt;
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            bash("c1", "ls"),
            text("Listed."),
            tool(
                "c2",
                "write",
                json!({ "path": ".govrun/learning/record.jsonl", "content": "{}\n" }),
            ),
            bash("c3", "echo '{}' >> .govrun/learning/record.jsonl"),
            text("Tried."),
        ],
    );
    submit(&mut h, "list the files");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&r.ws.join(record::LEARNING_DIR)), 0o700);
    assert_eq!(mode(&record::record_path(&r.ws)), 0o600);
    assert_eq!(
        std::fs::read_to_string(r.ws.join(record::LEARNING_DIR).join(".gitignore")).unwrap(),
        "*\n"
    );
    let before = std::fs::read_to_string(record::record_path(&r.ws)).unwrap();
    // The agent's write and shell append are refused: the record holds
    // the harness's rows only.
    submit(&mut h, "tamper with the record");
    let after = std::fs::read_to_string(record::record_path(&r.ws)).unwrap();
    assert!(after.starts_with(&before));
    assert!(!after.lines().any(|l| l == "{}"), "{after}");
    assert_eq!(record::load(&r.ws).len(), 2);
    let (events, _) = finish(h);
    let refused = events
        .iter()
        .filter(|e| {
            matches!(&e.kind, EventKind::Verdict { verdict, .. }
                if *verdict == govrun_core::VerdictKind::Deny)
        })
        .count();
    assert!(refused >= 2, "{events:#?}");
    // A repository's policy has no learning keys.
    let err = govrun_govern::Policy::parse("[learning]\nrating = \"off\"\n").unwrap_err();
    assert!(err.to_string().contains("user config only"), "{err}");
    // A record git tracks is the repository's: never read, never written.
    let g = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&r.ws)
            .args(args)
            .output()
            .unwrap()
    };
    g(&["init", "-q"]);
    g(&["add", "-f", ".govrun/learning/record.jsonl"]);
    assert!(record::tracked(&r.ws));
    assert!(record::load(&r.ws).is_empty());
    let mut h = harness(&r, vec![bash("c1", "ls"), text("Listed.")]);
    submit(&mut h, "list the files");
    assert!(has(&h, record::TRACKED_NOTICE), "{:#?}", lines(&h));
    assert_eq!(
        std::fs::read_to_string(record::record_path(&r.ws)).unwrap(),
        after
    );
}

#[test]
fn the_receipt_counts_repaired_tool_calls() {
    let r = rig("");
    let mut h = harness(
        &r,
        vec![
            tool("c1", "bash", Value::String(r#"{"command": "ls"}"#.into())),
            text("Listed."),
        ],
    );
    submit(&mut h, "list the files");
    let (_, receipt) = finish(h);
    assert!(
        receipt.iter().any(|l| l.contains(
            "1 malformed tool call · 1 repaired · 0 answered with the schema, never run"
        )),
        "{receipt:#?}"
    );
}
