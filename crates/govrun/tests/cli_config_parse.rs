//! A config that does not parse stops GovRun at startup (exit 2, the file
//! and the TOML error on stderr) instead of silently running on defaults
//! without the user's `[budget]`, `[web]` and `[egress]`. A missing config
//! stays silent.

use std::path::Path;
use std::process::{Command, Output};

fn doctor(ws: &Path, home: &Path) -> Output {
    govrun(&["doctor"], ws, home)
}

fn govrun(args: &[&str], ws: &Path, home: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_govrun"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("NO_COLOR", "1")
        .env_remove("GOVRUN_LAUNCHER")
        .env_remove("GOVRUN_HOSTED")
        .current_dir(ws)
        .output()
        .expect("run govrun")
}

#[test]
fn an_unparseable_config_is_fatal_and_a_missing_one_is_silent() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    // No config file: no complaint about it.
    let out = doctor(ws.path(), home.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("cannot be loaded"), "{err}");
    assert_ne!(out.status.code(), Some(2), "{err}");
    // A broken one: exit 2, naming the file and the TOML error.
    let dir = home.path().join("govrun-home");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), "[budget]\nsession = \n").unwrap();
    let out = doctor(ws.path(), home.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("config.toml"), "{err}");
    assert!(err.contains("line 2"), "{err}");
    // A [model] table is GovRun's own and loads.
    std::fs::write(
        dir.join("config.toml"),
        "[model]\nkey_env = \"X\"\n[egress]\nallow = [\"a.example\"]\n",
    )
    .unwrap();
    let out = doctor(ws.path(), home.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(2), "{err}");
}

#[test]
fn every_headless_run_stops_on_a_broken_config() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let dir = home.path().join("govrun-home");
    std::fs::create_dir_all(&dir).unwrap();
    // `[web] fetch = "ask"` must never be lost to a later syntax error.
    std::fs::write(dir.join("config.toml"), "[web]\nfetch = \"ask\"\n[budget\n").unwrap();
    let queue = ws.path().join("queue.txt");
    std::fs::write(&queue, "fetch https://example.com\n").unwrap();
    let q = queue.to_string_lossy().into_owned();
    let runs: [&[&str]; 3] = [
        &["run", "--queue", &q],
        &[
            "run",
            "--task",
            "00000000-0000-0000-0000-000000000000",
            "hello",
        ],
        &[
            "harness",
            "--child",
            "--task",
            "00000000-0000-0000-0000-000000000000",
        ],
    ];
    for args in runs {
        let out = govrun(args, ws.path(), home.path());
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("config.toml"), "{args:?}: {err}");
        assert!(err.contains("TOML parse error"), "{args:?}: {err}");
    }
}
