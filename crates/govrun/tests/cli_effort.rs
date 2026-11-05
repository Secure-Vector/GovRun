//! `--effort`: a bad word is refused with exit 2 before anything else
//! runs; a good one gets as far as the terminal check; `--help` shows it.

use std::path::Path;
use std::process::{Command, Output};

fn govrun(workspace: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_govrun"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir(workspace)
        .output()
        .expect("run govrun")
}

const BAD: &str = "error: --effort: expected low, medium, high or max";

#[test]
fn a_bad_effort_word_exits_2_with_the_four_levels() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    for args in [
        &["--effort", "extreme"][..],
        &["--effort", "HIGH", "--", "hi"],
        &["harness", "--effort", "xhigh"],
    ] {
        let out = govrun(ws.path(), home.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.lines().any(|l| l == BAD), "{args:?}: {err}");
    }
}

#[test]
fn a_good_effort_word_is_accepted_and_help_shows_the_flag() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    for level in ["low", "medium", "high", "max"] {
        // No terminal and a prompt: past the level, stopped by the
        // terminal check.
        let out = govrun(ws.path(), home.path(), &["--effort", level, "--", "hi"]);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("--effort"), "{err}");
        assert!(err.contains("govrun needs a terminal"), "{err}");
        let out = govrun(ws.path(), home.path(), &["harness", "--effort", level]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("govrun needs a terminal"), "{err}");
    }
    // No terminal, no prompt: the help, which lists the flag.
    let out = govrun(ws.path(), home.path(), &["--effort", "high"]);
    assert!(out.status.success(), "{out:?}");
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("--effort <LEVEL>"), "{help}");
    assert!(help.contains("low, medium, high or max"), "{help}");
}
