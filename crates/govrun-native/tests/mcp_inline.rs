//! An MCP result that links a file the server wrote during the call
//! carries the file's text through the real session wiring (the TUI's
//! path: an app link that is not connected, observe mode, no hooks), so
//! the model needs no `read`. Fake stdio server, scripted provider, no
//! network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_audit::LocalAudit;
use govrun_native::{Finish, HarnessArgs, ProviderFactory, Setup, Step, run_child_with};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

/// Answers from a script and keeps every request it was sent.
struct Recording {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Arc<Mutex<Vec<Request>>>,
}

#[async_trait::async_trait]
impl Provider for Recording {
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
        self.seen.lock().unwrap().push(req.clone());
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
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

fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn results(req: &Request) -> String {
    req.messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            Block::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_playwright_snapshot_link_is_inlined_through_the_real_wiring() {
    if !have_python() {
        eprintln!("python3 not found: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let server = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_playwright.py");
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[mcp.playwright]\ncommand = ['python3', '{}']\n",
            server.display()
        ),
    )
    .unwrap();

    let script = Arc::new(Mutex::new(VecDeque::from(vec![
        // A first turn lets the server start and list its tools.
        text("ready"),
        tool("c1", "mcp__playwright__browser_snapshot", json!({})),
        text("Black to move."),
    ])));
    let seen: Arc<Mutex<Vec<Request>>> = Arc::default();
    let (s, q) = (script.clone(), seen.clone());
    let providers: ProviderFactory = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Recording {
            model: info.clone(),
            script: s.clone(),
            seen: q.clone(),
        }) as Arc<dyn Provider>)
    });
    let setup = Setup {
        args: HarnessArgs {
            cwd: ws.clone(),
            enforce: false,
            auto: true,
            ..HarnessArgs::default()
        },
        audit,
        providers,
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone: true,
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
        user_config: Some(cfg),
        images: Some(Default::default()),
        notifier: None,
    };
    let out = run_child_with(
        setup,
        vec![
            Step::Input("hello".into()),
            Step::Input("look at the board".into()),
        ],
    )
    .unwrap();
    assert_eq!(out.finish, Finish::Completed);
    let seen = seen.lock().unwrap();
    let last = seen.last().expect("requests were sent");
    let got = results(last);
    assert!(
        got.contains("[Snapshot](.playwright-mcp/page-2026-12-18T16-28-00-798Z.yml)"),
        "the call ran: {got}"
    );
    assert!(got.contains("BOARD-FROM-THE-PAGE-FILE"), "{got}");
    // The bare `- <label>: <path>#L<n>` line of the same result.
    assert!(got.contains("CONSOLE-FROM-THE-LOG-FILE"), "{got}");
}
