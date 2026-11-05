//! `govrun doctor` says when `GOVRUN_HOME` is ignored, and says nothing
//! about it when it is usable.

use std::path::Path;
use std::process::Command;

fn doctor(workspace: &Path, home: &Path, govrun_home: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_govrun"))
        .arg("doctor")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_HOME", govrun_home)
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir(workspace)
        .output()
        .expect("run govrun");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn doctor_reports_a_govrun_home_inside_the_workspace() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let inside = workspace.path().join(".govrun-home");
    let out = doctor(workspace.path(), home.path(), &inside);
    let line = out
        .lines()
        .find(|l| l.starts_with("home: "))
        .unwrap_or_else(|| panic!("no home line:\n{out}"));
    assert!(line.contains("GOVRUN_HOME="), "{line}");
    assert!(line.contains("overlaps the workspace"), "{line}");
    assert!(line.ends_with("outside the workspace"), "{line}");

    // A home outside the workspace is used, and doctor is silent about it.
    let away = home.path().join("govrun-home");
    let out = doctor(workspace.path(), home.path(), &away);
    assert!(!out.lines().any(|l| l.starts_with("home: ")), "{out}");
}
