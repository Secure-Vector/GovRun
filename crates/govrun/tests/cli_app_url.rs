//! The CLI honours `GOVRUN_APP_URL` for every app probe, and `govrun
//! models` marks the models this build cannot run.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

fn govrun(args: &[&str], home: &std::path::Path) -> String {
    govrun_with(args, home, Some("http://127.0.0.1:9"), None)
}

/// Runs govrun with `GOVRUN_APP_URL` set to `app_url` (or unset) and,
/// when given, `GOVRUN_HOME` pointing at a folder holding `config.toml`.
fn govrun_with(
    args: &[&str],
    home: &std::path::Path,
    app_url: Option<&str>,
    govrun_home: Option<&std::path::Path>,
) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_govrun"));
    cmd.args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env_remove("GOVRUN_APP_URL")
        .env_remove("GOVRUN_LAUNCHER")
        .env_remove("GOVRUN_HOME")
        .current_dir(home);
    if let Some(url) = app_url {
        cmd.env("GOVRUN_APP_URL", url);
    }
    if let Some(dir) = govrun_home {
        cmd.env("GOVRUN_HOME", dir);
    }
    let out = cmd.output().expect("run govrun");
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A healthy app stand-in on an ephemeral loopback port: every request
/// gets `200 {"status":"healthy"}` and its request line is sent on the
/// channel.
fn healthy_app() -> (u16, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let body = r#"{"status":"healthy"}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tx.send(line.trim().to_string());
        }
    });
    (port, rx)
}

#[test]
fn doctor_uses_the_explicit_app_url_and_nothing_else() {
    let home = tempfile::tempdir().unwrap();
    // A healthy app on the configured port: falling back to it would
    // print `app: connected (...)` and show up on the channel.
    let (port, seen) = healthy_app();
    // The govrun home sits outside the working folder, which is refused
    // as a home.
    let gr_dir = tempfile::tempdir().unwrap();
    let gr = gr_dir.path().to_path_buf();
    std::fs::write(gr.join("config.toml"), format!("[app]\nport = {port}\n")).unwrap();

    // Control: without the variable, doctor reaches the configured port.
    let out = govrun_with(&["doctor"], home.path(), None, Some(&gr));
    let line = format!("app: connected (http://127.0.0.1:{port})");
    assert!(out.lines().any(|l| l == line), "{out}");
    let req = seen.recv_timeout(Duration::from_secs(5)).expect("control");
    assert!(req.starts_with("GET /health "), "{req}");

    // With the variable at a closed port: not connected, and the healthy
    // configured port is never tried in its place.
    let out = govrun_with(
        &["doctor"],
        home.path(),
        Some("http://127.0.0.1:9"),
        Some(&gr),
    );
    assert!(
        out.lines()
            .any(|l| l == "app: not connected: detection off"),
        "{out}"
    );
    assert!(!out.contains("app: connected"), "{out}");
    assert!(
        seen.recv_timeout(Duration::from_millis(200)).is_err(),
        "the configured port was probed despite GOVRUN_APP_URL"
    );
}

#[test]
fn models_marks_what_this_build_cannot_run() {
    let home = tempfile::tempdir().unwrap();
    let out = govrun(&["models"], home.path());
    let line = |id: &str| {
        out.lines()
            .find(|l| l.starts_with(&format!("{id} ")))
            .unwrap_or_else(|| panic!("{id} missing:\n{out}"))
            .to_string()
    };
    assert!(line("gemini-3.5-flash").ends_with(" · not in this build"));
    assert!(!line("claude-sonnet-5").contains("not in this build"));
    assert!(!line("gpt-6-sol").contains("not in this build"));
}
