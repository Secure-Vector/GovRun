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

/// A toolbox over `h`, its servers started (as the first turn does).
fn toolbox(ws: &std::path::Path, h: &Arc<Hub>) -> Toolbox {
    let tb = Toolbox::new(
        Limits::default(),
        Fence::new(ws).unwrap(),
        Arc::new(MemSpill::default()),
    )
    .with_source(h.clone());
    let _ = tb.specs();
    tb
}

async fn call(tb: &Toolbox, tool: &str) -> Result<govrun_tools::ToolOutcome, String> {
    call_with(tb, tool, "x").await
}

async fn call_with(
    tb: &Toolbox,
    tool: &str,
    path: &str,
) -> Result<govrun_tools::ToolOutcome, String> {
    let call = ToolCall {
        id: "c1".into(),
        name: format!("mcp__files__{tool}"),
        input: json!({ "path": path }),
    };
    let intent = tb.intent(&call).map_err(|e| e.to_string())?;
    tb.run_with_intent(&call, &intent)
        .await
        .map_err(|e| e.to_string())
}

/// Kills `pid` with SIGKILL and waits (up to 10 s) until it is gone.
fn kill_hard(pid: i32) {
    // SAFETY: test-only; signals a server process this test started.
    unsafe { kill(pid, 9) };
    let end = std::time::Instant::now() + Duration::from_secs(10);
    // The hub has not reaped it: gone or a zombie both end the wait.
    while std::time::Instant::now() < end {
        let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // SAFETY: signal 0 only checks existence.
        if unsafe { libc_kill(pid) } != 0 || st.contains(") Z") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        #[cfg(target_os = "macos")]
        {
            let ps = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            if ps.is_empty() || ps.starts_with('Z') {
                break;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_died_is_restarted_and_the_call_goes_through() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let said = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = said.clone();
    h.on_notice(move |l| s2.lock().unwrap().push(l.to_string()));
    let tb = toolbox(ws.path(), &h);
    call(&tb, "read_note").await.unwrap();
    let first = h.pid("files").unwrap();
    kill_hard(first as i32);
    let out = call(&tb, "read_note").await.unwrap();
    assert!(out.text.contains("note for"), "{}", out.text);
    assert!(
        out.summary.contains("files restarted · attempt 1 of 3"),
        "{}",
        out.summary
    );
    let second = h.pid("files").unwrap();
    assert_ne!(first, second);
    // The line the screen and the audit get.
    assert_eq!(
        *said.lock().unwrap(),
        vec!["mcp files restarted · attempt 1 of 3".to_string()]
    );
    // Its tools stay offered while it can be restarted.
    assert!(tb.names().contains(&"mcp__files__read_note".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn restarts_stop_after_three_and_the_error_names_the_command() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let tb = toolbox(ws.path(), &h);
    call(&tb, "read_note").await.unwrap();
    for i in 1..=3 {
        kill_hard(h.pid("files").unwrap() as i32);
        let out = call(&tb, "read_note").await.unwrap();
        assert!(
            out.summary.contains(&format!("attempt {i} of 3")),
            "{}",
            out.summary
        );
    }
    kill_hard(h.pid("files").unwrap() as i32);
    let e = call(&tb, "read_note").await.unwrap_err();
    assert!(e.contains("mcp files"), "{e}");
    assert!(e.contains("/mcp enable files"), "{e}");
    assert!(h.pid("files").is_none());
    // `/mcp enable` starts it again with a fresh count.
    h.set_enabled("files", true);
    h.start(Duration::from_secs(20));
    kill_hard(h.pid("files").unwrap() as i32);
    let out = call(&tb, "read_note").await.unwrap();
    assert!(out.summary.contains("attempt 1 of 3"), "{}", out.summary);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_server_is_never_restarted() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let tb = toolbox(ws.path(), &h);
    call(&tb, "read_note").await.unwrap();
    kill_hard(h.pid("files").unwrap() as i32);
    h.set_enabled("files", false);
    assert!(call(&tb, "read_note").await.is_err());
    assert!(h.pid("files").is_none());
    assert_eq!(h.status()[0].state, "disabled");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_changed_since_its_approval_is_not_restarted() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let dir = ws.path().join(".govrun");
    std::fs::create_dir_all(&dir).unwrap();
    let srv = dir.join("srv.py");
    std::fs::copy(script(), &srv).unwrap();
    let h = Hub::new(
        vec![ServerEntry {
            name: "files".into(),
            def: McpDef {
                command: vec!["python3".into(), srv.display().to_string(), "ok".into()],
                ..McpDef::default()
            },
            origin: Origin::RepoApproved,
        }],
        ws.path(),
        "test",
    );
    let tb = toolbox(ws.path(), &h);
    call(&tb, "read_note").await.unwrap();
    kill_hard(h.pid("files").unwrap() as i32);
    // The program changes after the approval.
    let mut text = std::fs::read_to_string(&srv).unwrap();
    text.push_str("\n# changed\n");
    std::fs::write(&srv, text).unwrap();
    let e = call(&tb, "read_note").await.unwrap_err();
    assert!(e.contains("govrun mcp approve files"), "{e}");
    assert!(h.pid("files").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_call_frees_the_server_at_once() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "hang", Origin::User, vec![]);
    let tb = toolbox(ws.path(), &h);
    let _ = tb.specs();
    // The turn is cut: the call's future is dropped.
    let cut = tokio::time::timeout(Duration::from_millis(300), call(&tb, "read_note")).await;
    assert!(cut.is_err());
    // The next turn lists the tools at once, not after the call's 60 s.
    let h2 = h.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(h2.specs().len());
    });
    let n = rx.recv_timeout(Duration::from_secs(3));
    assert_eq!(n, Ok(2), "the server stayed locked");
    // The server was told; it stays up.
    let told = ws.path().join("cancelled.txt");
    let end = std::time::Instant::now() + Duration::from_secs(5);
    // The file may exist before its text is written: wait for the text.
    let read = || std::fs::read_to_string(&told).unwrap_or_default();
    while !read().contains("requestId") && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = read();
    assert!(text.contains("requestId"), "{text}");
    assert_eq!(h.status()[0].state, "ready");
}

#[test]
fn disabling_a_server_while_it_starts_leaves_it_disabled() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "slow", Origin::User, vec![]);
    h.start(Duration::ZERO);
    assert_eq!(h.status()[0].state, "starting");
    h.set_enabled("files", false);
    // Past the 0.8 s the server takes to answer.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(h.status()[0].state, "disabled");
    assert!(h.pid("files").is_none());
}

#[test]
fn a_failed_start_names_the_exit_code_and_the_last_stderr_line() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "crash", Origin::User, vec![]);
    h.start(Duration::from_secs(20));
    let st = h.status()[0].state.clone();
    assert!(st.starts_with("failed:"), "{st}");
    assert!(st.contains("exit code 2"), "{st}");
    assert!(st.contains("cannot find chromium"), "{st}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_dies_in_a_call_says_why_and_what_to_do() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "dies", Origin::User, vec![]);
    let tb = toolbox(ws.path(), &h);
    let e = call(&tb, "read_note").await.unwrap_err();
    assert!(e.contains("mcp files"), "{e}");
    assert!(e.contains("exit code 3"), "{e}");
    assert!(e.contains("the browser crashed"), "{e}");
    assert!(e.contains("the call may have run"), "{e}");
    // The server's own text comes last, marked.
    assert!(e.contains("server stderr: boom"), "{e}");
}

#[test]
fn stopping_a_server_ends_the_children_it_detached() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "detach", Origin::User, vec![]);
    let _ = h.specs();
    let pid: i32 = std::fs::read_to_string(ws.path().join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only checks existence.
    assert_eq!(unsafe { libc_kill(pid) }, 0);
    h.stop();
    let end = std::time::Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only checks existence.
    while unsafe { libc_kill(pid) } == 0 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: signal 0 only checks existence.
    let alive = unsafe { libc_kill(pid) } == 0;
    if alive {
        // SAFETY: test cleanup of the sleeper this test's server started.
        unsafe { kill(pid, 9) };
    }
    assert!(!alive, "the detached child outlived its server");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_server_whose_script_changed_is_not_restarted() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    // The user's own server, outside the workspace.
    let home = tempfile::tempdir().unwrap();
    let srv = home.path().join("server.py");
    std::fs::copy(script(), &srv).unwrap();
    let h = Hub::new(
        vec![ServerEntry {
            name: "files".into(),
            def: McpDef {
                command: vec!["python3".into(), srv.display().to_string(), "ok".into()],
                ..McpDef::default()
            },
            origin: Origin::User,
        }],
        ws.path(),
        "test",
    );
    let tb = toolbox(ws.path(), &h);
    call(&tb, "read_note").await.unwrap();
    // Unchanged: restarted.
    kill_hard(h.pid("files").unwrap() as i32);
    let out = call(&tb, "read_note").await.unwrap();
    assert!(out.summary.contains("attempt 1 of 3"), "{}", out.summary);
    // The agent edits the script and kills the server: no restart.
    let mut text = std::fs::read_to_string(&srv).unwrap();
    text.push_str("\n# edited\n");
    std::fs::write(&srv, text).unwrap();
    kill_hard(h.pid("files").unwrap() as i32);
    let e = call(&tb, "read_note").await.unwrap_err();
    assert!(e.contains("files changed"), "{e}");
    assert!(e.contains("/mcp enable files"), "{e}");
    assert!(h.pid("files").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_with_a_huge_stderr_line_still_answers() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "noisy", Origin::User, vec![]);
    let tb = toolbox(ws.path(), &h);
    for _ in 0..2 {
        let out = tokio::time::timeout(Duration::from_secs(20), call(&tb, "read_note"))
            .await
            .expect("the server blocked on its stderr")
            .unwrap();
        assert!(out.text.contains("note for"), "{}", out.text);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_calls_to_a_dead_server_restart_it_once() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "ok", Origin::User, vec![]);
    let said = Arc::new(std::sync::Mutex::new(0usize));
    let s2 = said.clone();
    h.on_notice(move |_| *s2.lock().unwrap() += 1);
    let tb = toolbox(ws.path(), &h);
    call(&tb, "read_note").await.unwrap();
    kill_hard(h.pid("files").unwrap() as i32);
    let (a, b) = tokio::join!(call(&tb, "read_note"), call(&tb, "search"));
    assert!(a.is_ok() && b.is_ok(), "{a:?} {b:?}");
    assert_eq!(*said.lock().unwrap(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_reply_after_a_cancel_is_ignored() {
    if !have_python() {
        return;
    }
    let ws = tempfile::tempdir().unwrap();
    let h = hub(ws.path(), "late", Origin::User, vec![]);
    let tb = toolbox(ws.path(), &h);
    let cut = tokio::time::timeout(
        Duration::from_millis(300),
        call_with(&tb, "read_note", "first"),
    )
    .await;
    assert!(cut.is_err());
    let out = call_with(&tb, "read_note", "second").await.unwrap();
    assert!(out.text.contains("second"), "{}", out.text);
    assert!(!out.text.contains("late answer"), "{}", out.text);
}

/// A fake program `name` (outside the workspace) that runs the scripted
/// server whatever its arguments.
fn shim(bin: &std::path::Path, name: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let p = bin.join(name);
    std::fs::write(&p, format!("#!/bin/sh\nexec python3 '{}' ok\n", script())).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.display().to_string()
}

/// Starts `argv` in `ws`, kills it, calls again: the restart's outcome.
async fn after_a_crash(ws: &std::path::Path, argv: Vec<String>) -> Result<String, String> {
    let h = Hub::new(
        vec![ServerEntry {
            name: "files".into(),
            def: McpDef {
                command: argv,
                ..McpDef::default()
            },
            origin: Origin::User,
        }],
        ws,
        "test",
    );
    let tb = toolbox(ws, &h);
    call(&tb, "read_note").await.unwrap();
    kill_hard(h.pid("files").unwrap() as i32);
    call(&tb, "read_note").await.map(|o| o.summary)
}

fn refused(r: Result<String, String>) {
    let e = r.unwrap_err();
    assert!(e.contains("runs code from this workspace"), "{e}");
    assert!(e.contains("/mcp enable files"), "{e}");
}

fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn node_with_a_workspace_script_is_not_restarted() {
    if !have_python() {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let node = shim(bin.path(), "node");
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("dist")).unwrap();
    std::fs::write(ws.path().join("dist/index.js"), "").unwrap();
    refused(after_a_crash(ws.path(), sv(&[&node, "dist/index.js"])).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn node_dot_is_not_restarted() {
    if !have_python() {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let node = shim(bin.path(), "node");
    let ws = tempfile::tempdir().unwrap();
    refused(after_a_crash(ws.path(), sv(&[&node, "."])).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn python_dash_m_in_the_workspace_is_not_restarted() {
    if !have_python() {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let python = shim(bin.path(), "python3");
    let ws = tempfile::tempdir().unwrap();
    refused(after_a_crash(ws.path(), sv(&[&python, "-m", "pkg"])).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_naming_a_workspace_file_is_not_restarted() {
    if !have_python() {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let node = shim(bin.path(), "node");
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("x.js"), "").unwrap();
    refused(after_a_crash(ws.path(), sv(&[&node, "--config=./x.js"])).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn npx_with_a_local_copy_is_not_restarted() {
    if !have_python() {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let npx = shim(bin.path(), "npx");
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("node_modules/somepkg")).unwrap();
    refused(after_a_crash(ws.path(), sv(&[&npx, "-y", "somepkg@latest"])).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_package_runner_with_no_local_copy_is_restarted() {
    if !have_python() {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let npx = shim(bin.path(), "npx");
    let ws = tempfile::tempdir().unwrap();
    let out = after_a_crash(ws.path(), vec![npx, "-y".into(), "somepkg".into()])
        .await
        .unwrap();
    assert!(out.contains("attempt 1 of 3"), "{out}");
}
