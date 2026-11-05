//! `lsp` speaks JSON-RPC over stdio to a language server found
//! on PATH. The server here is a fake script; no real language server runs.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, toolbox_with, write};
use govrun_tools::tools::lsp::LspTool;
use govrun_tools::{Limits, Toolbox};
use serde_json::{Value, json};

const FAKE: &str = r#"#!/usr/bin/env python3
import sys, json, os
here = os.path.dirname(os.path.abspath(__file__))
log = open(os.path.join(here, "log.txt"), "a")
open(os.path.join(here, "pid.txt"), "w").write(str(os.getpid()))
raw = open(os.path.join(here, "responses.json")).read()
def read():
    n = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.decode().strip()
        if line == "":
            break
        k, v = line.split(":", 1)
        if k.lower() == "content-length":
            n = int(v)
    return json.loads(sys.stdin.buffer.read(n))
def send(m):
    b = json.dumps(m).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
    sys.stdout.buffer.flush()
cfg = {}
while True:
    m = read()
    if m is None:
        break
    method = m.get("method")
    if method is None:
        log.write("reply\n"); log.flush()
        continue
    log.write(method + "\n"); log.flush()
    rid = m.get("id")
    p = m.get("params") or {}
    if method == "initialize":
        root = p["rootUri"][len("file://"):]
        cfg = json.loads(raw.replace("{ws}", root))
        send({"jsonrpc": "2.0", "id": rid, "result": {"capabilities": {}}})
    elif method == "initialized":
        send({"jsonrpc": "2.0", "id": 900, "method": "window/workDoneProgress/create", "params": {"token": "t"}})
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        uri = p["textDocument"]["uri"]
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
              "params": {"uri": uri, "diagnostics": cfg.get("diagnostics", [])}})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": rid, "result": None})
    elif method == "exit":
        break
    elif rid is not None:
        key = {"textDocument/definition": "definition", "textDocument/references": "references",
               "textDocument/hover": "hover", "textDocument/documentSymbol": "documentSymbol",
               "workspace/symbol": "workspaceSymbol"}.get(method)
        send({"jsonrpc": "2.0", "id": rid, "result": cfg.get(key)})
"#;

/// A folder holding the fake script under `name`, with `responses`.
fn fake_server(name: &str, responses: Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join(name);
    std::fs::write(&script, FAKE).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("responses.json"), responses.to_string()).unwrap();
    dir
}

fn path_with(dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap()
}

fn workspace() -> (tempfile::TempDir, Toolbox) {
    let ws = tempfile::tempdir().unwrap();
    write(ws.path(), "a.rs", "fn caller() {\n    helper();\n}\n");
    write(ws.path(), "b.rs", "pub fn helper() {}\n");
    let (tb, _) = toolbox_with(ws.path(), Limits::default());
    (ws, tb)
}

fn with_lsp(tb: Toolbox, path: std::ffi::OsString) -> Toolbox {
    let tool = LspTool::new(Arc::new(Limits::default())).with_path(path);
    tb.with_tool(Arc::new(tool))
}

async fn lsp(tb: &Toolbox, input: Value) -> String {
    tb.run(&call("lsp", input)).await.unwrap().text
}

fn log(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("log.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn canned() -> Value {
    json!({
        "definition": [{"uri": "file://{ws}/b.rs", "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 13}}}],
        "references": [
            {"uri": "file://{ws}/a.rs", "range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 10}}},
            {"uri": "file://{ws}/b.rs", "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 13}}}
        ],
        "hover": {"contents": {"kind": "markdown", "value": "pub fn helper()"}},
        "documentSymbol": [{"name": "caller", "kind": 12, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 1}},
                            "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}}}],
        "diagnostics": [{"range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 10}},
                         "severity": 2, "message": "unused call", "source": "fake"}]
    })
}

#[tokio::test]
async fn lsp_speaks_json_rpc_over_stdio_with_content_length_framing() {
    let (_ws, tb) = workspace();
    let srv = fake_server("rust-analyzer", canned());
    let tb = with_lsp(tb, path_with(srv.path()));
    let out = lsp(
        &tb,
        json!({"action": "hover", "path": "a.rs", "line": 2, "col": 5}),
    )
    .await;
    assert!(out.contains("pub fn helper()"), "{out}");
    // The server saw the handshake in order, and its own request got a reply.
    let seen = log(srv.path());
    assert_eq!(
        seen[..3],
        ["initialize", "initialized", "textDocument/didOpen"],
        "{seen:?}"
    );
    assert!(seen.contains(&"textDocument/hover".to_string()));
    let until = Instant::now() + Duration::from_secs(3);
    while !log(srv.path()).contains(&"reply".to_string()) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(log(srv.path()).contains(&"reply".to_string()));
}

#[tokio::test]
async fn definition_references_hover_symbols_and_diagnostics_render_in_the_grep_shape() {
    let (_ws, tb) = workspace();
    let srv = fake_server("rust-analyzer", canned());
    let tb = with_lsp(tb, path_with(srv.path()));
    let def = lsp(
        &tb,
        json!({"action": "definition", "path": "a.rs", "line": 2, "col": 5}),
    )
    .await;
    assert!(def.contains("matches[1]{col,file,line,text}"), "{def}");
    assert!(def.contains(r#"8,b.rs,1,"pub fn helper() {}""#), "{def}");
    let refs = lsp(
        &tb,
        json!({"action": "references", "path": "b.rs", "line": 1, "col": 8}),
    )
    .await;
    assert!(refs.contains("matches[2]"), "{refs}");
    assert!(refs.contains("5,a.rs,2,helper();"), "{refs}");
    let hover = lsp(
        &tb,
        json!({"action": "hover", "path": "a.rs", "line": 2, "col": 5}),
    )
    .await;
    assert!(hover.starts_with("text:"), "{hover}");
    let syms = lsp(&tb, json!({"action": "symbols", "path": "a.rs"})).await;
    assert!(syms.contains("function caller"), "{syms}");
    let diags = lsp(&tb, json!({"action": "diagnostics", "path": "a.rs"})).await;
    assert!(
        diags.contains("diagnostics[1]{col,file,line,message,severity,source}"),
        "{diags}"
    );
    assert!(
        diags.contains("5,a.rs,2,unused call,warning,fake"),
        "{diags}"
    );
    // Asking again with an unchanged file still answers.
    let again = lsp(&tb, json!({"action": "diagnostics", "path": "a.rs"})).await;
    assert!(again.contains("unused call"), "{again}");
}

#[tokio::test]
async fn a_missing_server_says_so_with_the_install_line_and_grep_fallback() {
    let (_ws, tb) = workspace();
    let empty = tempfile::tempdir().unwrap();
    let tb = with_lsp(tb, empty.path().as_os_str().to_owned());
    let out = lsp(
        &tb,
        json!({"action": "definition", "path": "a.rs", "line": 2}),
    )
    .await;
    assert!(
        out.contains("no rust-analyzer on PATH · grep is the fallback"),
        "{out}"
    );
    assert!(out.contains("rustup component add rust-analyzer"), "{out}");
    let servers = lsp(&tb, json!({"action": "servers"})).await;
    assert!(servers.contains("servers[4]"), "{servers}");
    assert!(servers.contains("gopls"), "{servers}");
    // A file kind no server covers.
    write(_ws.path(), "notes.txt", "x\n");
    let txt = lsp(
        &tb,
        json!({"action": "hover", "path": "notes.txt", "line": 1}),
    )
    .await;
    assert!(txt.contains("grep is the fallback"), "{txt}");
}

#[tokio::test]
async fn the_server_starts_once_per_language_and_stops_with_the_session() {
    let (_ws, tb) = workspace();
    let srv = fake_server("rust-analyzer", canned());
    let tb = with_lsp(tb, path_with(srv.path()));
    for _ in 0..3 {
        lsp(&tb, json!({"action": "hover", "path": "a.rs", "line": 1})).await;
    }
    let inits = log(srv.path())
        .iter()
        .filter(|l| *l == "initialize")
        .count();
    assert_eq!(inits, 1);
    let pid = std::fs::read_to_string(srv.path().join("pid.txt")).unwrap();
    assert!(alive(&pid));
    drop(tb);
    let until = Instant::now() + Duration::from_secs(5);
    while alive(&pid) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive(&pid), "server still running after the session");
}

#[tokio::test]
async fn results_outside_the_fence_are_refused_and_rows_are_capped() {
    let (_ws, tb) = workspace();
    let mut refs: Vec<Value> = (0..250)
        .map(|i| json!({"uri": "file://{ws}/a.rs", "range": {"start": {"line": i % 3, "character": 0}, "end": {"line": 0, "character": 1}}}))
        .collect();
    refs.push(json!({"uri": "file:///etc/hosts", "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}}));
    let srv = fake_server("rust-analyzer", json!({"references": refs}));
    let tb = with_lsp(tb, path_with(srv.path()));
    let out = lsp(
        &tb,
        json!({"action": "references", "path": "a.rs", "line": 2, "col": 5}),
    )
    .await;
    assert!(
        out.contains("matches[200]"),
        "{}",
        &out[..200.min(out.len())]
    );
    assert!(
        out.contains("capped: true"),
        "{}",
        &out[out.len().saturating_sub(200)..]
    );
    assert!(out.contains("narrow"));
    assert!(out.contains("1 outside the workspace"));
    assert!(!out.contains("/etc/hosts"));
    // A path outside the fence is refused before any server starts.
    let err = tb
        .run(&call(
            "lsp",
            json!({"action": "hover", "path": "/etc/hosts", "line": 1}),
        ))
        .await;
    assert!(err.is_err());
}
