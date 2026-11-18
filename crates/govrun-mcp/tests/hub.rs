//! The MCP client and hub against a scripted server (Python, stdio).
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use govrun_context::MemSpill;
use govrun_core::ext::{McpDef, Origin};
use govrun_mcp::{Client, Hub, ServerEntry};
use govrun_tools::{Fence, Limits, ToolCall, ToolKind, ToolSource, Toolbox};
use serde_json::json;

fn script() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fake_server.py")
        .display()
        .to_string()
}

fn argv(mode: &str) -> Vec<String> {
    vec!["python3".into(), script(), mode.into()]
}

fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("-c")
        .arg("pass")
        .status()
        .is_ok_and(|s| s.success())
}

fn hub(ws: &std::path::Path, mode: &str, origin: Origin, tools: Vec<String>) -> Arc<Hub> {
    Hub::new(
        vec![ServerEntry {
            name: "files".into(),
            def: McpDef {
                command: argv(mode),
                env: vec![],
                tools,
                ..McpDef::default()
            },
            origin,
        }],
        ws,
        "test",
    )
}

#[test]
fn initialize_list_and_call_with_paging_and_server_requests() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let mut c = Client::start(&argv("ok"), &[], ws.path(), "test").unwrap();
    let tools = c.list_tools().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["read_note", "bad.name", "search"]);
    let (text, err) = c
        .call_tool("read_note", json!({"path": "a"}), Duration::from_secs(10))
        .unwrap();
    assert!(!err);
    assert!(text.contains("note for {\"path\": \"a\"}"), "{text}");
    assert!(text.contains("[image content not shown]"));
}

#[test]
fn a_malformed_line_closes_the_server_not_the_harness() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let mut c = Client::start(&argv("malformed"), &[], ws.path(), "test").unwrap();
    let e = c
        .call_tool("read_note", json!({}), Duration::from_secs(10))
        .unwrap_err();
    assert_eq!(e, "malformed reply");
    assert_eq!(c.closed(), Some("malformed reply"));
    // Later calls fail at once.
    assert!(
        c.call_tool("read_note", json!({}), Duration::from_secs(10))
            .is_err()
    );
}

#[test]
fn a_hanging_call_times_out_and_kills_the_server() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let mut c = Client::start(&argv("hang"), &[], ws.path(), "test").unwrap();
    let pid = c.pid() as i32;
    let started = std::time::Instant::now();
    let e = c
        .call_tool("read_note", json!({}), Duration::from_millis(300))
        .unwrap_err();
    assert_eq!(e, "timed out");
    assert!(started.elapsed() < Duration::from_secs(5));
    // SAFETY: signal 0 only checks existence.
    assert!(
        unsafe { libc_kill(pid) } != 0,
        "the server outlived its timeout"
    );
}

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

unsafe fn libc_kill(pid: i32) -> i32 {
    unsafe { kill(pid, 0) }
}

#[test]
fn tools_reach_the_model_prefixed_clipped_and_filtered() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let specs = h.specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    // `bad.name` cannot be offered.
    assert_eq!(names, vec!["mcp__files__read_note", "mcp__files__search"]);
    let d = &specs[0].description;
    assert!(d.starts_with("Tool from the MCP server `files`"), "{d}");
    assert!(d.chars().count() < 650, "{}", d.chars().count());
    let st = h.status();
    assert_eq!(st[0].state, "ready");

    let only = hub(ws.path(), "ok", Origin::User, vec!["read_*".into()]);
    let names: Vec<String> = only.specs().into_iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["mcp__files__read_note".to_string()]);
}

#[test]
fn an_unapproved_server_never_starts() {
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::RepoNotApproved, vec![]);
    assert!(h.specs().is_empty());
    assert_eq!(h.status()[0].state, "not approved");
    assert!(h.pid("files").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_runs_through_the_toolbox_as_tool_mcp_redacted() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let tb = Toolbox::new(
        Limits::default(),
        Fence::new(ws.path()).unwrap(),
        Arc::new(MemSpill::default()),
    )
    .with_source(h.clone());
    assert!(tb.names().contains(&"mcp__files__read_note".to_string()));
    let call = ToolCall {
        id: "c1".into(),
        name: "mcp__files__read_note".into(),
        input: json!({"path": "x"}),
    };
    let intent = tb.intent(&call).unwrap();
    assert_eq!(intent.kind, ToolKind::Mcp);
    assert_eq!(intent.mcp_target(), Some(("files", "read_note")));
    let out = tb.run_with_intent(&call, &intent).await.unwrap();
    assert!(out.text.contains("note for"));
    assert!(!out.text.contains("AAAAAAAAAAAAAAAAAAAA"), "{}", out.text);
    // A child's toolbox gets no MCP tools.
    assert!(
        !tb.with_allowlist(&["read"])
            .names()
            .iter()
            .any(|n| n.starts_with("mcp__"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_result_is_spilled() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "big", Origin::User, vec![]);
    let tb = Toolbox::new(
        Limits::default(),
        Fence::new(ws.path()).unwrap(),
        Arc::new(MemSpill::default()),
    )
    .with_source(h.clone());
    let _ = tb.specs();
    let call = ToolCall {
        id: "c1".into(),
        name: "mcp__files__search".into(),
        input: json!({}),
    };
    let intent = tb.intent(&call).unwrap();
    let out = tb.run_with_intent(&call, &intent).await.unwrap();
    assert!(out.text.len() < 200 * 1024);
    assert!(out.text.contains("cut; the whole of it"));
}

#[test]
fn the_server_dies_with_the_hub() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let _ = h.specs();
    let pid = h.pid("files").unwrap() as i32;
    drop(h);
    // The kill and the reap may lag on a loaded host: up to 10 s.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only checks existence.
    while unsafe { libc_kill(pid) } == 0 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: signal 0 only checks existence.
    assert!(
        unsafe { libc_kill(pid) } != 0,
        "the server outlived the task"
    );
}

#[test]
fn a_server_that_exits_is_reported_failed() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "dead", Origin::User, vec![]);
    assert!(h.specs().is_empty());
    assert!(
        h.status()[0].state.starts_with("failed:"),
        "{:?}",
        h.status()
    );
}
