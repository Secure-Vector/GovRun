//! The `remember` tool end to end with a scripted provider (no
//! network): the fact lands in the journal stamped as the agent's, the
//! transcript and `/memory` show it, `/undo` retracts it, and
//! `memory-storm` notes at ten and stops the turn at twenty.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);

struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    results: Arc<Mutex<Vec<String>>>,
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
        {
            let mut seen = self.results.lock().unwrap();
            seen.clear();
            for m in &req.messages {
                for b in &m.blocks {
                    if let Block::ToolResult { content, .. } = b {
                        seen.push(content.clone());
                    }
                }
            }
        }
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

/// One response calling `remember` once per input.
fn remembers(inputs: Vec<Value>) -> Response {
    let mut blocks = vec![Block::Text("Saving.".to_string())];
    for (i, input) in inputs.into_iter().enumerate() {
        blocks.push(Block::ToolUse {
            id: format!("r{i}"),
            name: "remember".to_string(),
            input,
        });
    }
    Response {
        usage_reported: true,
        blocks,
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn gotcha(text: &str) -> Value {
    json!({"kind": "gotcha", "text": text})
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    results: Arc<Mutex<Vec<String>>>,
}

fn harness(script: Vec<Response>) -> (Harness, Rig) {
    harness_as(script, false)
}

/// [`harness`]; `standalone` is a session of its own (`/clear` runs).
fn harness_as(script: Vec<Response>, standalone: bool) -> (Harness, Rig) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let user = dir.path().join("config.toml");
    std::fs::write(&user, "").unwrap();
    let results: Arc<Mutex<Vec<String>>> = Arc::default();
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let seen = results.clone();
    let providers: ProviderFactory = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
            results: seen.clone(),
        }) as Arc<dyn Provider>)
    });
    let mut s = Setup::new(
        HarnessArgs {
            cwd: ws.clone(),
            ..HarnessArgs::default()
        },
        audit.clone(),
        providers,
    );
    s.version = "0.1.0".to_string();
    s.standalone = standalone;
    s.budget = Some(Default::default());
    s.limit_wait = Some(Default::default());
    s.idle_limit = Some(None);
    s.user_config = Some(user);
    s.images = Some(Default::default());
    let h = govrun_native::prepare(s).unwrap();
    (
        h,
        Rig {
            _dir: dir,
            ws,
            audit,
            results,
        },
    )
}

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

fn live(ws: &std::path::Path) -> Vec<govrun_memory::Journaled> {
    govrun_memory::JournalStore::open(ws, "probe", "probe")
        .unwrap()
        .all()
        .unwrap()
}

fn events(h: Harness, r: &Rig) -> Vec<govrun_core::Event> {
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    r.audit.read_task(task).unwrap()
}

#[test]
fn remember_appends_one_fact_with_source_agent_and_shows_it() {
    let (mut h, r) = harness(vec![
        remembers(vec![gotcha("tests need the sandbox env")]),
        text("Saved."),
    ]);
    turn(&mut h, "remember that tests need the sandbox env");
    let facts = live(&r.ws);
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0].text, "tests need the sandbox env");
    assert_eq!(facts[0].source.agent, "agent");
    // The model got the id and the digest's size back.
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|c| c.contains(&facts[0].id) && c.contains("\"digest_lines\":1")),
        "{seen:?}"
    );
    assert!(
        has(&h, "remembered · gotcha · tests need the sandbox env"),
        "{:?}",
        lines(&h)
    );
    slash(&mut h, "/memory");
    assert!(
        has(&h, "gotcha · tests need the sandbox env (agent)"),
        "{:?}",
        lines(&h)
    );
    let digest = std::fs::read_to_string(r.ws.join(".govrun/memory/digest.md")).unwrap();
    assert!(
        digest.contains("- (agent) tests need the sandbox env"),
        "{digest}"
    );
    let evs = events(h, &r);
    assert!(
        evs.iter().any(|e| matches!(&e.kind,
            EventKind::ToolCall { tool, command: Some(c), .. }
                if tool == "remember" && c == "remember · gotcha · \"tests need the sandbox env\"")),
        "no remember row"
    );
}

#[test]
fn undo_retracts_the_last_remembered_fact() {
    let (mut h, r) = harness(vec![
        remembers(vec![gotcha("the cli reads GOVRUN_HOME")]),
        text("Saved."),
        remembers(vec![gotcha("the cli reads GOVRUN_HOME")]),
        text("Not saved."),
    ]);
    turn(&mut h, "remember the home variable");
    assert_eq!(live(&r.ws).len(), 1);
    slash(&mut h, "/undo");
    assert!(
        has(&h, "undone · forgot gotcha · the cli reads GOVRUN_HOME"),
        "{:?}",
        lines(&h)
    );
    assert!(live(&r.ws).is_empty());
    // Forgotten this session: the same text is not saved again.
    turn(&mut h, "remember it again");
    assert!(live(&r.ws).is_empty());
    let seen = r.results.lock().unwrap().clone();
    assert!(
        seen.iter().any(|c| c.contains("not saved again")),
        "{seen:?}"
    );
    slash(&mut h, "/undo");
    assert!(has(&h, "no file changes to undo"), "{:?}", lines(&h));
    let evs = events(h, &r);
    assert!(evs.iter().any(|e| matches!(&e.kind,
        EventKind::Undo { path, .. } if path.starts_with(".govrun/memory/journal.jsonl#"))));
}

#[test]
fn memory_storm_notes_at_ten_and_stops_at_twenty() {
    let calls: Vec<Value> = (1..=21)
        .map(|n| gotcha(&format!("fact number {n}")))
        .collect();
    let (mut h, r) = harness(vec![remembers(calls), text("Saved.")]);
    turn(&mut h, "remember these");
    // The turn stopped after the twentieth; the twenty-first never ran.
    assert_eq!(live(&r.ws).len(), 20);
    assert!(
        has(&h, "memory-storm · 10 facts saved this session"),
        "{:?}",
        lines(&h)
    );
    let evs = events(h, &r);
    let flags: Vec<String> = evs
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "behaviour:memory-storm" => {
                Some(what.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        flags,
        vec![
            "note · 10 facts saved this session".to_string(),
            "stop · 20 facts saved this session".to_string()
        ],
        "{flags:?}"
    );
}

#[test]
fn remember_state_survives_mode_resume_and_clear() {
    let (mut h, r) = harness_as(
        vec![
            remembers(vec![gotcha("fact one")]),
            text("Saved one."),
            remembers(vec![gotcha("fact one"), gotcha("fact two")]),
            text("Saved two."),
        ],
        true,
    );
    // A rebuild before the call: the tool and `/undo` share one state.
    slash(&mut h, "/mode enforce");
    turn(&mut h, "remember one");
    assert_eq!(live(&r.ws).len(), 1, "{:?}", lines(&h));
    slash(&mut h, "/clear");
    slash(&mut h, "/undo");
    assert!(
        has(&h, "undone · forgot gotcha · fact one"),
        "{:?}",
        lines(&h)
    );
    assert!(live(&r.ws).is_empty());
    // `/resume` rebuilds too: the forgotten fact stays forgotten, a new
    // one is saved and is the next `/undo`.
    h.act(PaneAction::Slash("/resume".into()));
    let l = h.pane.list.clone().expect("resume list");
    let key = l.rows[0].key.clone();
    h.pane.list = None;
    h.act(PaneAction::ListPick {
        kind: govrun_native::list::ListKind::Resume,
        key,
    });
    h.settle(WAIT);
    turn(&mut h, "remember both");
    let facts = live(&r.ws);
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0].text, "fact two");
    slash(&mut h, "/undo");
    assert!(
        has(&h, "undone · forgot gotcha · fact two"),
        "{:?}",
        lines(&h)
    );
    assert!(live(&r.ws).is_empty());
}
