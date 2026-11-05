//! The bash tool on Windows: Git Bash (or another bash.exe) from PATH,
//! and a timeout that takes the whole process tree down. Runs on the
//! Windows CI lane.
#![cfg(windows)]

mod common;

use std::time::{Duration, Instant};

use common::{call, toolbox_with};
use govrun_tools::Limits;
use serde_json::json;

/// True when a bash can run here. On CI (`CI` set) a missing bash fails
/// the test instead of skipping it: the Windows runners have Git for
/// Windows, so a miss means the lookup is broken.
fn bash_on_path() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = govrun_tools::tools::bash::find_program("bash", &path, &[".exe"]).is_some()
        || std::env::var_os("ProgramFiles")
            .map(|p| {
                std::path::PathBuf::from(p)
                    .join("Git")
                    .join("bin")
                    .join("bash.exe")
            })
            .is_some_and(|p| p.is_file());
    assert!(
        found || std::env::var_os("CI").is_none(),
        "no bash on this CI runner"
    );
    found
}

#[tokio::test]
async fn kill_tree_stops_grandchild() {
    if !bash_on_path() {
        eprintln!("skipped: no bash (local run)");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        bash_timeout: Duration::from_secs(2),
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    let started = Instant::now();
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "sleep 60 & echo $! > child.pid; sleep 60"}),
        ))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(out.text.ends_with("timed_out: true"), "{}", out.text);
    // The background sleep is gone too: its pid file is no longer held
    // open and no sleep outlives the run.
    std::thread::sleep(Duration::from_millis(500));
    let list = std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq sleep.exe"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(!text.to_ascii_lowercase().contains("sleep.exe"), "{text}");
}

#[tokio::test]
async fn keeps_the_windows_environment() {
    if !bash_on_path() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (tb, _) = toolbox_with(dir.path(), Limits::default());
    let out = tb
        .run(&call("bash", json!({"command": "echo \"$SYSTEMROOT\""})))
        .await
        .unwrap();
    assert!(
        out.text.to_ascii_lowercase().contains("windows"),
        "{}",
        out.text
    );
}
