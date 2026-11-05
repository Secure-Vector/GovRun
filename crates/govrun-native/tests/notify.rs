//! `[notify]`: the bell and the desktop notification, through the
//! harness with a scripted provider and a recording notifier.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_audit::LocalAudit;
use govrun_native::notify::Notifier;
use govrun_native::{HarnessArgs, ProviderFactory, Setup, Step, run_child_with};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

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
        blocks: vec![
            Block::Text("Looking.".to_string()),
            Block::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input,
            },
        ],
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn factory(script: Vec<Response>) -> ProviderFactory {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
        }) as Arc<dyn Provider>)
    })
}

/// Records each ring.
struct Recording(Arc<Mutex<Vec<String>>>);

impl Notifier for Recording {
    fn bell(&mut self) {
        self.0.lock().unwrap().push("bell".to_string());
    }
    fn desktop(&mut self, title: &str, body: &str) {
        self.0.lock().unwrap().push(format!("{title}: {body}"));
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    log: Arc<Mutex<Vec<String>>>,
}

fn rig(config: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join("build")).unwrap();
    let ws = ws.canonicalize().unwrap();
    std::fs::write(dir.path().join("config.toml"), config).unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    Rig {
        _dir: dir,
        ws,
        audit,
        log: Arc::new(Mutex::new(Vec::new())),
    }
}

fn setup(r: &Rig, script: Vec<Response>, standalone: bool, enforce: bool) -> Setup {
    let mut s = Setup::new(
        HarnessArgs {
            cwd: r.ws.clone(),
            enforce,
            ..HarnessArgs::default()
        },
        r.audit.clone(),
        factory(script),
    );
    s.standalone = standalone;
    s.version = "0.1.0".to_string();
    s.budget = Some(Default::default());
    s.limit_wait = Some(Default::default());
    s.idle_limit = Some(None);
    s.images = Some(Default::default());
    s.user_config = Some(r.ws.parent().unwrap().join("config.toml"));
    s.notifier = Some(Box::new(Recording(r.log.clone())));
    s
}

fn rings(r: &Rig) -> Vec<String> {
    r.log.lock().unwrap().clone()
}

fn ask_script() -> Vec<Response> {
    vec![
        tool("c1", "bash", json!({ "command": "rm -rf build" })),
        text("Removed."),
    ]
}

fn ask_steps() -> Vec<Step> {
    vec![
        Step::Input("clean the build dir".into()),
        Step::Answer(true),
    ]
}

const TURN: &str = "GovRun: turn finished · repo";
const ASK: &str = "GovRun: approval waiting · repo";

#[test]
fn a_turn_longer_than_the_threshold_rings_and_a_short_one_does_not() {
    let r = rig("[notify]\nafter_seconds = 0\n");
    run_child_with(
        setup(&r, vec![text("hi")], true, false),
        vec![Step::Input("hello".into())],
    )
    .unwrap();
    assert_eq!(rings(&r), vec!["bell".to_string(), TURN.to_string()]);

    let r = rig("[notify]\nafter_seconds = 3600\n");
    run_child_with(
        setup(&r, vec![text("hi")], true, false),
        vec![Step::Input("hello".into())],
    )
    .unwrap();
    assert!(rings(&r).is_empty(), "{:?}", rings(&r));
}

#[test]
fn a_waiting_ask_notifies_once_per_ask() {
    let r = rig("");
    let out = run_child_with(setup(&r, ask_script(), true, true), ask_steps()).unwrap();
    assert!(!r.ws.join("build").exists(), "the allowed call ran");
    assert!(out.pane.ask.is_none());
    // The default threshold keeps the short turn silent: only the ask.
    assert_eq!(rings(&r), vec!["bell".to_string(), ASK.to_string()]);
}

#[test]
fn inside_a_tile_nothing_notifies() {
    let r = rig("[notify]\nafter_seconds = 0\n");
    run_child_with(setup(&r, ask_script(), false, true), ask_steps()).unwrap();
    assert!(rings(&r).is_empty(), "{:?}", rings(&r));
}

#[test]
fn notify_config_turns_each_channel_off() {
    let r = rig("[notify]\nbell = false\nafter_seconds = 0\n");
    run_child_with(
        setup(&r, vec![text("hi")], true, false),
        vec![Step::Input("hello".into())],
    )
    .unwrap();
    assert_eq!(rings(&r), vec![TURN.to_string()]);

    let r = rig("[notify]\ndesktop = false\nafter_seconds = 0\n");
    run_child_with(
        setup(&r, vec![text("hi")], true, false),
        vec![Step::Input("hello".into())],
    )
    .unwrap();
    assert_eq!(rings(&r), vec!["bell".to_string()]);
}

#[test]
fn a_queue_run_never_notifies() {
    let r = rig("[notify]\nafter_seconds = 0\n");
    let out = govrun_native::run_queue(
        setup(&r, ask_script(), true, true),
        vec!["clean the build dir".to_string(), "say hi".to_string()],
        &|_| {},
    )
    .unwrap();
    assert_eq!(out.queue.tasks.len(), 2);
    assert!(rings(&r).is_empty(), "{:?}", rings(&r));
}

/// The info lines a run left on the pane.
fn infos(out: &govrun_native::Outcome) -> Vec<String> {
    out.pane
        .items
        .iter()
        .filter_map(|i| match i {
            govrun_native::pane::Item::Info(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

/// `/notify off` silences the bell and the desktop notice at once and
/// saves both keys; `/notify on` brings them back; alone, the state.
#[test]
fn slash_notify_applies_now_and_saves() {
    let r = rig("[ui]\ntranscript = \"rows\"\n[notify]\nafter_seconds = 0\n");
    let config = r.ws.parent().unwrap().join("config.toml");
    let out = run_child_with(
        setup(&r, vec![text("hi")], true, false),
        vec![
            Step::Input("/notify off".into()),
            Step::Input("/notify".into()),
            Step::Input("hello".into()),
        ],
    )
    .unwrap();
    assert!(rings(&r).is_empty(), "{:?}", rings(&r));
    let lines = infos(&out);
    assert!(
        lines.contains(&"notify: off · saved to your config".to_string()),
        "{lines:?}"
    );
    assert!(lines.contains(&"notify: off".to_string()), "{lines:?}");
    let saved = std::fs::read_to_string(&config).unwrap();
    assert!(
        saved.starts_with("[ui]\ntranscript = \"rows\"\n"),
        "{saved}"
    );
    let cfg = govrun_core::config::notify_from(&saved);
    assert!(
        !cfg.bell && !cfg.desktop && cfg.after_seconds == 0,
        "{saved}"
    );

    let out = run_child_with(
        setup(&r, vec![text("hi")], true, false),
        vec![
            Step::Input("/notify on".into()),
            Step::Input("hello".into()),
        ],
    )
    .unwrap();
    assert!(infos(&out).contains(&"notify: on · saved to your config".to_string()));
    assert_eq!(rings(&r), vec!["bell".to_string(), TURN.to_string()]);
    let cfg = govrun_core::config::notify_from(&std::fs::read_to_string(&config).unwrap());
    assert!(cfg.bell && cfg.desktop);
}
