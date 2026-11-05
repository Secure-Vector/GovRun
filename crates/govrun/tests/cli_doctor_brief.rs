//! `govrun doctor` names what is wrong with the brief: a broken one, an
//! unknown section, a dropped command; and stays quiet without a brief.

use std::path::Path;
use std::process::Command;

fn doctor(workspace: &Path, home: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_govrun"))
        .arg("doctor")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env_remove("GOVRUN_HOME")
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir(workspace)
        .output()
        .expect("run govrun");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn brief_lines(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("brief: ")).collect()
}

#[test]
fn doctor_names_the_briefs_problems() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    // No brief: nothing to say.
    assert!(brief_lines(&doctor(workspace.path(), home.path())).is_empty());

    let gov = workspace.path().join(".govrun");
    std::fs::create_dir_all(&gov).unwrap();
    std::fs::write(
        gov.join("brief.md"),
        "## Goal\nkeep the build green\n\n## Commands\ntest: cargo test\n\n## Mystery\nnothing here\n",
    )
    .unwrap();
    let out = doctor(workspace.path(), home.path());
    let lines = brief_lines(&out);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("unknown section `## Mystery`")),
        "{out}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("brief: check-first: ")),
        "{out}"
    );
    assert!(!lines.iter().any(|l| l.contains("does not parse")), "{out}");
}
