//! Remote MCP servers (`url`) against a scripted loopback server
//! (Python): Streamable HTTP, the event-stream answer, the older HTTP+SSE
//! transport, the URL rules, redirects and the headers.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use govrun_context::MemSpill;
use govrun_core::ext::{McpDef, Origin};
use govrun_mcp::{Hub, ServerEntry};
use govrun_tools::{Fence, Limits, ToolCall, ToolSource, Toolbox};
use serde_json::json;

fn have_python() -> bool {
    Command::new("python3")
        .arg("-c")
        .arg("pass")
        .status()
        .is_ok_and(|s| s.success())
}

/// The fake on a free loopback port; killed when dropped.
struct Fake {
    child: Child,
    port: u16,
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fake(mode: &str, log: Option<&std::path::Path>) -> Fake {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake_http_server.py");
    let mut cmd = Command::new("python3");
    cmd.arg(script).arg(mode);
    if let Some(l) = log {
        cmd.arg(l);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    Fake {
        port: line.trim().parse().unwrap(),
        child,
    }
}

fn remote(url: String, headers_env: Vec<String>) -> McpDef {
    McpDef {
        url: Some(url),
        headers_env,
        ..McpDef::default()
    }
}

fn hub_with(ws: &std::path::Path, def: McpDef) -> Arc<Hub> {
    Hub::new(
        vec![ServerEntry {
            name: "words".into(),
            def,
            origin: Origin::User,
        }],
        ws,
        "test",
    )
}

fn toolbox(ws: &std::path::Path, h: &Arc<Hub>) -> Toolbox {
    Toolbox::new(
        Limits::default(),
        Fence::new(ws).unwrap(),
        Arc::new(MemSpill::default()),
    )
    .with_source(h.clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_server_speaks_streamable_http_and_falls_back_to_sse() {
    if !have_python() {
        return;
    }
    for (mode, wire) in [("http", "http"), ("stream", "http"), ("legacy", "sse")] {
        let ws = tempfile::tempdir().unwrap();
        let log = ws.path().join("seen.jsonl");
        let f = fake(mode, Some(&log));
        let url = format!("http://127.0.0.1:{}/mcp", f.port);
        let h = hub_with(ws.path(), remote(url, vec![]));
        let tb = toolbox(ws.path(), &h);
        assert!(
            tb.names().contains(&"mcp__words__lookup".to_string()),
            "{mode}: {:?}",
            h.status()
        );
        let st = &h.status()[0];
        assert_eq!(
            (st.state.as_str(), st.transport, st.place()),
            ("ready", "http", "127.0.0.1".to_string()),
            "{mode}"
        );
        assert_eq!(h.mode("words").as_deref(), Some(wire), "{mode}");
        let call = ToolCall {
            id: "c1".into(),
            name: "mcp__words__lookup".into(),
            input: json!({"q": "govern"}),
        };
        let intent = tb.intent(&call).unwrap();
        assert_eq!(intent.mcp_target(), Some(("words", "lookup")));
        assert_eq!(intent.network.as_deref(), Some("127.0.0.1"));
        let out = tb.run_with_intent(&call, &intent).await.unwrap();
        assert!(
            out.text.contains("remote answer for"),
            "{mode}: {}",
            out.text
        );
        assert!(out.summary.contains("127.0.0.1"), "{}", out.summary);
        assert_eq!(out.redirects, vec![("127.0.0.1".to_string(), f.port)]);
        if mode != "legacy" {
            // The session id from `initialize` rides on every later request.
            let seen = std::fs::read_to_string(&log).unwrap();
            let posts: Vec<serde_json::Value> = seen
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .filter(|v: &serde_json::Value| v["method"] == "POST")
                .collect();
            assert!(posts.len() >= 3, "{seen}");
            for p in &posts[1..] {
                let has = p["headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("mcp-session-id") && v == "sess-1234");
                assert!(has, "{p}");
            }
        }
    }
}

#[test]
fn remote_servers_are_https_only_except_loopback_and_never_follow_redirects() {
    let ok = |u: &str| remote(u.to_string(), vec![]).check();
    assert!(ok("https://mcp.example.com/mcp").is_ok());
    assert!(ok("http://127.0.0.1:9/mcp").is_ok());
    assert!(ok("http://localhost:9/mcp").is_ok());
    assert!(ok("http://[::1]:9/mcp").is_ok());
    let e = ok("http://mcp.example.com/mcp").unwrap_err();
    assert!(e.contains("https"), "{e}");
    assert!(ok("https://user:pw@mcp.example.com/").is_err());
    assert!(ok("ftp://mcp.example.com/").is_err());
    // Both a program and a url, or neither: refused.
    let both = McpDef {
        command: vec!["srv".into()],
        url: Some("https://mcp.example.com".into()),
        ..McpDef::default()
    };
    assert!(both.check().is_err());
    assert!(McpDef::default().check().is_err());
    // Plain http to another host never starts.
    let ws = tempfile::tempdir().unwrap();
    let h = hub_with(ws.path(), remote("http://example.com/mcp".into(), vec![]));
    h.start(Duration::from_secs(5));
    assert!(h.status()[0].state.contains("https"), "{:?}", h.status());
    if !have_python() {
        return;
    }
    // A redirect is an error, never followed.
    let f = fake("redirect", None);
    let h = hub_with(
        ws.path(),
        remote(format!("http://127.0.0.1:{}/mcp", f.port), vec![]),
    );
    h.start(Duration::from_secs(10));
    let st = &h.status()[0].state;
    assert!(st.contains("redirects are not followed"), "{st}");
    // The older transport may not send the client to another origin.
    let f = fake("offsite", None);
    let h = hub_with(
        ws.path(),
        remote(format!("http://127.0.0.1:{}/mcp", f.port), vec![]),
    );
    h.start(Duration::from_secs(10));
    let st = &h.status()[0].state;
    assert!(st.contains("another origin"), "{st}");
}

#[tokio::test(flavor = "multi_thread")]
async fn headers_come_only_from_named_variables_and_never_reach_the_audit() {
    if !have_python() {
        return;
    }
    const SECRET: &str = "t117-secret-value-do-not-show";
    // SAFETY: test-only variables no other test reads.
    unsafe {
        std::env::set_var("GOVRUN_T117_TOKEN", SECRET);
        std::env::set_var("GOVRUN_T117_TEAM", "team-7");
        std::env::set_var("GOVRUN_T117_UNNAMED", "never-sent");
    }
    let ws = tempfile::tempdir().unwrap();
    let log = ws.path().join("seen.jsonl");
    let f = fake("http", Some(&log));
    let def = remote(
        format!("http://127.0.0.1:{}/mcp", f.port),
        vec!["GOVRUN_T117_TOKEN".into(), "GOVRUN_T117_TEAM".into()],
    );
    assert_eq!(
        govrun_core::ext::header_for("GOVRUN_T117_TOKEN", "v"),
        ("Authorization".to_string(), "Bearer v".to_string())
    );
    let h = hub_with(ws.path(), def.clone());
    let tb = toolbox(ws.path(), &h);
    let _ = tb.specs();
    let call = ToolCall {
        id: "c1".into(),
        name: "mcp__words__lookup".into(),
        input: json!({"q": "x"}),
    };
    let intent = tb.intent(&call).unwrap();
    let out = tb.run_with_intent(&call, &intent).await.unwrap();
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(seen.contains(&format!("Bearer {SECRET}")), "{seen}");
    assert!(seen.contains("team-7"), "{seen}");
    assert!(!seen.contains("never-sent"), "{seen}");
    // What the gate writes to the audit (the intent), the outcome, the
    // status lines and the definition as hashed carry names only.
    let shown = format!(
        "{} {:?} {} {} {:?} {}",
        intent.summary,
        intent.network,
        out.summary,
        out.text,
        h.status(),
        serde_json::to_string(&def).unwrap()
    );
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(!shown.contains("team-7"), "{shown}");
    // A variable that is not set: the server fails naming it, not a value.
    let missing = remote(
        format!("http://127.0.0.1:{}/mcp", f.port),
        vec!["GOVRUN_T117_NOT_SET_TOKEN".into()],
    );
    let h = hub_with(ws.path(), missing);
    h.start(Duration::from_secs(5));
    assert!(
        h.status()[0]
            .state
            .contains("`GOVRUN_T117_NOT_SET_TOKEN` is not set")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_disable_keeps_the_definition_and_offers_no_tools() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let f = fake("http", None);
    let h = hub_with(
        ws.path(),
        remote(format!("http://127.0.0.1:{}/mcp", f.port), vec![]),
    );
    assert!(!h.specs().is_empty());
    assert!(h.set_enabled("words", false));
    assert_eq!(h.status()[0].state, "disabled");
    assert!(h.specs().is_empty());
    assert!(h.tool("mcp__words__lookup").is_none());
    // A definition written disabled starts disabled.
    let off = McpDef {
        enabled: false,
        ..remote(format!("http://127.0.0.1:{}/mcp", f.port), vec![])
    };
    let h = hub_with(ws.path(), off);
    h.start(Duration::from_secs(5));
    assert_eq!(h.status()[0].state, "disabled");
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_enable_starts_it_again() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let f = fake("http", None);
    let off = McpDef {
        enabled: false,
        ..remote(format!("http://127.0.0.1:{}/mcp", f.port), vec![])
    };
    let h = hub_with(ws.path(), off);
    assert!(h.set_enabled("words", true));
    h.start(Duration::from_secs(10));
    assert_eq!(h.status()[0].state, "ready");
    assert!(h.specs().iter().any(|s| s.name == "mcp__words__lookup"));
    // A server added to a running hub starts the same way; removing it
    // takes its tools away.
    assert!(h.add(ServerEntry {
        name: "more".into(),
        def: remote(format!("http://127.0.0.1:{}/mcp", f.port), vec![]),
        origin: Origin::User,
    }));
    h.start(Duration::from_secs(10));
    assert!(h.specs().iter().any(|s| s.name == "mcp__more__lookup"));
    assert!(h.remove("more"));
    assert!(!h.specs().iter().any(|s| s.name.starts_with("mcp__more__")));
}

async fn lookup(tb: &Toolbox) -> Result<String, String> {
    let call = ToolCall {
        id: "c1".into(),
        name: "mcp__words__lookup".into(),
        input: json!({"q": "x"}),
    };
    let _ = tb.specs();
    let intent = tb.intent(&call).map_err(|e| e.to_string())?;
    tb.run_with_intent(&call, &intent)
        .await
        .map(|o| o.text)
        .map_err(|e| e.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_session_is_started_again_and_the_call_retried_once() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let log = ws.path().join("seen.jsonl");
    let f = fake("expire", Some(&log));
    let url = format!("http://127.0.0.1:{}/mcp", f.port);
    let h = hub_with(ws.path(), remote(url, vec![]));
    let tb = toolbox(ws.path(), &h);
    let text = lookup(&tb).await.unwrap();
    assert!(text.contains("remote answer"), "{text}");
    assert_eq!(h.status()[0].state, "ready");
    let seen = std::fs::read_to_string(&log).unwrap();
    let inits = seen.lines().filter(|l| l.contains("\"POST\"")).count();
    // initialize, initialized, tools/list, the 404'd call, initialize,
    // initialized, the call again.
    assert_eq!(inits, 7, "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_blip_keeps_the_server_and_an_unreachable_one_is_retried() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    // One fake for the whole test: it drops its connections and its
    // listener itself and listens again on the same port, so nothing
    // hangs on a killed process or a second one starting.
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake_http_server.py");
    let mut child = Command::new("python3")
        .arg(script)
        .arg("http")
        .env("FAKE_CONTROL", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut control = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let port: u16 = line.trim().parse().unwrap();
    let f = Fake { child, port };
    let url = format!("http://127.0.0.1:{port}/mcp");
    let h = hub_with(ws.path(), remote(url, vec![]));
    let tb = toolbox(ws.path(), &h);
    lookup(&tb).await.unwrap();
    // The server goes away and listens again 0.3 s later, inside the
    // client's retry pause.
    writeln!(control, "blip 0.3").unwrap();
    control.flush().unwrap();
    let mut said = |want: &str| {
        line.clear();
        out.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), want);
    };
    said("down");
    // The kept connection is dead: that call may fail, but the server
    // is kept; a call that cannot connect waits and goes once more.
    let first = lookup(&tb).await;
    let st = h.status()[0].state.clone();
    said("up");
    let second = lookup(&tb).await;
    drop(f);
    if let Err(e) = &first {
        assert!(e.contains("call the tool again"), "{e}");
    }
    assert_eq!(st, "ready", "{first:?}");
    let text = second.unwrap();
    assert!(text.contains("remote answer"), "{text}");
}
