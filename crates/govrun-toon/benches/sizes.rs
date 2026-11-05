//! Size fixtures: tool-shaped data encoded as pretty JSON, minified JSON and
//! TOON. Each asserts TOON saves at least 30% of estimated tokens against
//! pretty JSON and 15% against minified JSON, and prints the numbers
//! (`cargo test -p govrun-toon --test sizes -- --nocapture`).

use govrun_toon::{decode, to_toon, token_estimate};
use serde_json::{Value, json};

fn measure(name: &str, v: &Value) {
    let toon = to_toon(v);
    assert_eq!(decode(&toon).unwrap(), *v, "{name} must round trip");
    compare(name, v, &toon);
}

/// Sizes of `v` as JSON against `toon`, which may be a regrouped form of
/// the same data (the caller checks that it decodes back to `v`).
fn compare(name: &str, v: &Value, toon: &str) {
    let pretty = serde_json::to_string_pretty(v).unwrap();
    let min = serde_json::to_string(v).unwrap();
    let (tp, tm, tt) = (
        token_estimate(&pretty),
        token_estimate(&min),
        token_estimate(toon),
    );
    let vs_pretty = 100.0 * (1.0 - tt as f64 / tp as f64);
    let vs_min = 100.0 * (1.0 - tt as f64 / tm as f64);
    println!(
        "{name:<14} bytes pretty {:>6} min {:>6} toon {:>6} | tokens pretty {tp:>5} min {tm:>5} toon {tt:>5} | -{vs_pretty:.0}% vs pretty, -{vs_min:.0}% vs min",
        pretty.len(),
        min.len(),
        toon.len()
    );
    assert!(vs_pretty >= 30.0, "{name}: {vs_pretty:.1}% vs pretty");
    assert!(vs_min >= 15.0, "{name}: {vs_min:.1}% vs minified");
}

const CODE: &[&str] = &[
    "    let out = run(&call, &cx).await?;",
    "pub fn resolve(&self, path: &str) -> Result<PathBuf, FenceError> {",
    "        assert_eq!(out.summary, \"grep 'fn' → 3 matches in 2 files\");",
    "    // The spill file holds the whole (redacted) output.",
    "use crate::{Fence, Intent, Limits, Tool};",
    "            .map_err(|e| ToolError::Io(std::io::Error::other(e)))?;",
    "    if total > cap {",
    "        text.push_str(&format!(\"… {} more\", total - cap));",
];

#[test]
fn grep_200_matches() {
    let matches: Vec<Value> = (0..200)
        .map(|i| {
            let krate = ["tools", "agent", "context", "core"][i % 4];
            let module = ["lib", "turn", "ledger", "fence", "spec"][i % 5];
            json!({
                "file": format!("crates/govrun-{krate}/src/{module}.rs"),
                "line": 10 + i * 7,
                "text": CODE[i % CODE.len()],
            })
        })
        .collect();
    measure("grep 200", &json!({ "matches": matches }));
}

#[test]
fn glob_500_paths() {
    // The data is a list of 500 paths (the JSON baseline). The glob tool
    // emits it grouped by folder, long folders split so no line passes 200
    // characters; the grouped form must flatten back to the same paths.
    let mut dirs = Vec::new();
    let mut paths = Vec::new();
    for d in 0..25 {
        let krate = ["tools", "agent", "sense", "tui", "core"][d % 5];
        let sub = ["tools", "render", "cmd", "view", "io"][d / 5];
        let dir = format!("crates/govrun-{krate}/src/{sub}");
        let files: Vec<String> = (0..20).map(|f| format!("mod_{d}_{f}.rs")).collect();
        paths.extend(files.iter().map(|f| format!("{dir}/{f}")));
        for chunk in files.chunks(14) {
            dirs.push(json!({ "dir": dir, "files": chunk }));
        }
    }
    let toon = to_toon(&json!({ "dirs": dirs }));
    assert!(toon.lines().all(|l| l.len() <= 200));
    let back = decode(&toon).unwrap();
    let flat: Vec<String> = back["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|d| {
            let dir = d["dir"].as_str().unwrap().to_string();
            d["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |f| format!("{dir}/{}", f.as_str().unwrap()))
        })
        .collect();
    assert_eq!(flat, paths);
    compare("glob 500", &json!({ "paths": paths }), &toon);
}

#[test]
fn todo_list() {
    let states = ["done", "done", "doing", "open"];
    let todos: Vec<Value> = (0..12)
        .map(|i| {
            let status = states[i % 4];
            let what = ["fence", "spill", "ledger"][i % 3];
            json!({
                "id": i + 1,
                "status": status,
                "text": format!("step {} of the refactor: move the {what} helpers into their own module", i + 1),
            })
        })
        .collect();
    measure("todo 12", &json!({ "todos": todos }));
}

#[test]
fn repo_map_slice() {
    let files: Vec<Value> = (0..20)
        .map(|f| {
            let symbols: Vec<Value> = (0..8)
                .map(|s| {
                    let kind = ["fn", "struct", "impl", "enum"][s % 4];
                    json!({
                        "kind": kind,
                        "lines": format!("{}-{}", s * 30 + 1, s * 30 + 25),
                        "name": format!("item_{f}_{s}"),
                    })
                })
                .collect();
            json!({ "path": format!("crates/govrun-agent/src/file_{f}.rs"), "symbols": symbols })
        })
        .collect();
    measure("repo map", &json!({ "files": files }));
}

#[test]
fn memory_digest() {
    let facts: Vec<Value> = (0..30)
        .map(|i| {
            let kind = ["convention", "command", "decision"][i % 3];
            json!({
                "kind": kind,
                "seen": 1 + i % 5,
                "text": format!("tests run with cargo test -p crate-{i}; never format files you did not touch"),
            })
        })
        .collect();
    measure(
        "memory digest",
        &json!({ "facts": facts, "project": "govrun", "sessions": 14 }),
    );
}

#[test]
fn learn_report() {
    let findings: Vec<Value> = (0..25)
        .map(|i| {
            let rule = ["curl", "rm", "git-push", "sudo", "ssh"][i % 5];
            let action = ["allow", "keep", "ask"][i % 3];
            json!({
                "count": 3 + i,
                "rule": format!("bash.denied.{rule}"),
                "example": format!("session {i}: blocked a command outside the fence"),
                "action": action,
            })
        })
        .collect();
    measure(
        "learn report",
        &json!({ "findings": findings, "window_days": 30, "suggested": 4 }),
    );
}
