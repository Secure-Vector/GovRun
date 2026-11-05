//! Plain `govrun` opens the native harness alone at every size (`--plain`
//! is the same); `govrun launch` opens the launcher; the other engines
//! (claude-code, codex, gemini, opencode) are gated by `[launcher]
//! enabled` while the launcher itself is always there.

use std::path::Path;
use std::process::{Command, Output};

/// The binary with a temp home, the app address pointing nowhere, and the
/// other engines off unless `others` is set.
fn cmd(args: &[&str], ws: &Path, home: &Path, others: bool) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_govrun"));
    cmd.args(args);
    isolate(&mut cmd, ws, home, others);
    cmd
}

/// `cmd` with the temp home and the test's environment.
fn isolate(cmd: &mut Command, ws: &Path, home: &Path, others: bool) {
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("NO_COLOR", "1")
        .env_remove("GOVRUN_LAUNCHER")
        .env_remove("GOVRUN_HOSTED")
        .current_dir(ws);
    if others {
        cmd.env("GOVRUN_LAUNCHER", "1");
    }
}

fn govrun(args: &[&str], ws: &Path, home: &Path, others: bool) -> Output {
    cmd(args, ws, home, others).output().expect("run govrun")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn help_documents_the_harness_and_the_launcher_in_one_line_each() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    for others in [false, true] {
        let help = stdout(&govrun(&["--help"], ws.path(), home.path(), others));
        let count = |start: &str| {
            help.lines()
                .filter(|l| l.trim_start().starts_with(start))
                .count()
        };
        // `govrun` opens the harness; `govrun launch` the launcher
        // (one product that grows).
        assert_eq!(
            count("govrun          the harness: n or /launcher adds a session beside it"),
            1,
            "{help}"
        );
        assert_eq!(
            count("govrun launch   the launcher: sessions and engines, with the governance column"),
            1,
            "{help}"
        );
        // `--plain` is the default now: still accepted, not listed.
        assert!(!help.contains("--plain"), "{help}");
        assert!(help.contains("more:\n  launch   "), "{help}");
    }
}

#[test]
fn launch_exits_2_with_one_line_while_the_launcher_is_off() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    for args in [
        &["launch"][..],
        &["launch", "--engine", "codex", "--model", "m", "--", "go"],
        &["launch", "--engine", "govrun", "--", "go"],
    ] {
        let out = govrun(args, ws.path(), home.path(), false);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert_eq!(
            stdout(&out),
            "launcher is off · govrun config launcher on turns it on\n"
        );
    }
    // On, the line never shows: no terminal and no prompt prints the
    // launch help.
    let out = govrun(
        &["launch", "--engine", "codex"],
        ws.path(),
        home.path(),
        true,
    );
    assert!(out.status.success(), "{out:?}");
    assert!(!stdout(&out).contains("is off"), "{out:?}");
    // On, `launch` alone without a terminal prints its help.
    let out = govrun(&["launch"], ws.path(), home.path(), true);
    assert!(out.status.success(), "{out:?}");
    assert!(!stdout(&out).contains("launcher is off"), "{out:?}");
}

#[test]
fn engines_lists_only_govrun_while_other_engines_are_off() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let off = stdout(&govrun(&["engines"], ws.path(), home.path(), false));
    let lines: Vec<&str> = off.lines().collect();
    assert_eq!(lines.len(), 1, "{off}");
    assert!(lines[0].starts_with("govrun "), "{off}");
    let on = stdout(&govrun(&["engines"], ws.path(), home.path(), true));
    assert!(on.lines().next().unwrap().starts_with("govrun "), "{on}");
    assert!(
        on.lines().count() >= 2,
        "detected engines or the none line: {on}"
    );
}

/// Runs `govrun <args>` in a 120x40 pseudo-terminal (util-linux
/// `script`), sends Ctrl-C twice after it has started, and returns what
/// it printed and its exit code. `None` where `script` is missing.
/// `s` without its escape sequences (CSI and OSC), so words the screen
/// placed one by one read as one line. A cursor move stands in for the
/// spaces the screen never sent, so it becomes one space.
#[cfg(target_os = "linux")]
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('[') => {
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        if matches!(d, 'H' | 'C' | 'G' | 'f') {
                            out.push(' ');
                        }
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(d) = it.next() {
                    if d == '\x07' || (d == '\x1b' && it.peek() == Some(&'\\')) {
                        if d == '\x1b' {
                            it.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn in_a_terminal(args: &str, ws: &Path, home: &Path) -> Option<(String, Option<i32>)> {
    use std::io::Write;
    use std::time::{Duration, Instant};
    if Command::new("script").arg("--version").output().is_err() {
        return None;
    }
    let bin = env!("CARGO_BIN_EXE_govrun");
    let line = format!("stty cols 120 rows 40; exec '{bin}' {args}");
    let mut script = Command::new("script");
    script.args(["-qfec", &line, "/dev/null"]);
    isolate(&mut script, ws, home, false);
    let mut child = script
        .env("TERM", "xterm-256color")
        // A placeholder key, so no setup card: nothing calls the model.
        .env("ANTHROPIC_API_KEY", "placeholder")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("GOVRUN_MASCOT", "off")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("script");
    // Read as it comes, so a full pipe never holds the terminal up.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut out = child.stdout.take().unwrap();
    let sink = seen.clone();
    let reader = std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = std::io::Read::read(&mut out, &mut chunk) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&chunk[..n]);
        }
    });
    // Up once the screen has drawn: both screens name SecureVector.
    let drawn = |needle: &str| {
        let buf = seen.lock().unwrap();
        String::from_utf8_lossy(&buf).contains(needle)
    };
    let until = Instant::now() + Duration::from_secs(60);
    while !drawn("SecureVector") && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(2));
    let mut stdin = child.stdin.take().unwrap();
    for _ in 0..2 {
        let _ = stdin.write_all(b"\x03");
        let _ = stdin.flush();
        std::thread::sleep(Duration::from_millis(300));
    }
    let until = Instant::now() + Duration::from_secs(30);
    while child.try_wait().ok().flatten().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    drop(stdin);
    let status = child.wait().ok().and_then(|s| s.code());
    let _ = reader.join();
    let buf = seen.lock().unwrap().clone();
    Some((String::from_utf8_lossy(&buf).into_owned(), status))
}

#[cfg(target_os = "linux")]
#[test]
fn plain_govrun_and_plain_both_open_the_harness_alone() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    // The harness alone, and on quit its exit lines
    // for the one govrun agent it ran, in the one format of every path: `agent <name> (<id>) · <status> · <counts> ·
    // <spend>`, then the indented audit path, no `terminal restored`.
    let Some((out, code)) = in_a_terminal("", ws.path(), home.path()) else {
        return;
    };
    // The welcome names the product. The terminal stream positions each
    // word on its own, so the escapes come out before matching.
    let plain = plain(&out);
    assert!(
        plain
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("SecureVector harness"),
        "{plain}"
    );
    assert!(!plain.contains("launcher ·"), "{plain}");
    assert!(!out.contains("terminal restored"), "{out}");
    // The closing lines follow the alternate screen's end (`ESC[?1049l`).
    let after = &out[out.rfind("\x1b[?1049l").unwrap_or_else(|| panic!("{out}"))..];
    let agent = after
        .lines()
        .find_map(|l| l.find("agent ").map(|i| &l[i..]))
        .unwrap_or_else(|| panic!("{after}"));
    // Ctrl-C twice while no turn runs: the harness ends as `/quit` does, `completed` and exit 0 (130 only
    // when a turn was cut).
    assert!(agent.contains(") · completed · "), "{agent}");
    assert!(agent.contains(" recorded · $0.00"), "{agent}");
    assert!(
        after
            .lines()
            .any(|l| l.trim_end().ends_with(".jsonl") && l.contains("  audit ")),
        "{after}"
    );
    assert_eq!(code, Some(0), "{out}");
    let audit = home.path().join("govrun-home").join("audit");
    let started: Vec<String> = std::fs::read_dir(&audit)
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.ok()?.path()).ok())
        .filter(|t| t.contains("\"task_started\""))
        .collect();
    assert_eq!(started.len(), 1, "one agent: {started:?}");
    assert!(started[0].contains("\"engine\":\"govrun\""), "{started:?}");

    // `--plain`: the bare harness, whose exit lines carry no restore line
    // and read as the view's do (`govrun_core::exit_line`): the agent
    // named as the view names it (the folder), its short id, the status,
    // the counts and the spend, then the indented audit path.
    let home = tempfile::tempdir().unwrap();
    let (out, _) = in_a_terminal("--plain", ws.path(), home.path()).unwrap();
    assert!(!out.contains("terminal restored"), "{out}");
    // Its exit lines follow the alternate screen's end (`ESC[?1049l`).
    let after = &out[out.rfind("\x1b[?1049l").unwrap_or_else(|| panic!("{out}"))..];
    let agent = after
        .lines()
        .find_map(|l| l.find("agent ").map(|i| &l[i..]))
        .unwrap_or_else(|| panic!("{after}"));
    let folder = ws.path().file_name().unwrap().to_string_lossy();
    assert!(
        agent.starts_with(&format!("agent {folder} (")),
        "the same name as the view gives: {agent}"
    );
    // Ctrl-C twice while no turn runs ends the session as `/quit` does.
    assert!(agent.contains(") · completed · "), "{agent}");
    assert!(agent.contains(" recorded · $0.00"), "{agent}");
    assert!(
        after
            .lines()
            .any(|l| l.trim_end().ends_with(".jsonl") && l.contains("  audit ")),
        "{after}"
    );
}

#[test]
fn config_notify_on_off_writes_both_keys_and_prints_the_state() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let dir = home.path().join("govrun-home");
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.toml");
    std::fs::write(&config, "# mine\n[ui]\ntranscript = \"rows\"\n").unwrap();
    let path_line = format!("config: {}", config.display());

    let o = govrun(&["config", "notify", "off"], ws.path(), home.path(), false);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o), format!("notify: off\n{path_line}\n"));
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.starts_with("# mine\n[ui]\ntranscript = \"rows\"\n"),
        "{text}"
    );
    let t: toml::Table = text.parse().unwrap();
    assert_eq!(t["notify"]["bell"].as_bool(), Some(false));
    assert_eq!(t["notify"]["desktop"].as_bool(), Some(false));

    let o = govrun(&["config", "notify"], ws.path(), home.path(), false);
    assert_eq!(stdout(&o), format!("notify: off\n{path_line}\n"));

    let o = govrun(&["config", "notify", "on"], ws.path(), home.path(), false);
    assert_eq!(stdout(&o), format!("notify: on\n{path_line}\n"));
    let t: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
    assert_eq!(t["notify"]["bell"].as_bool(), Some(true));
    assert_eq!(t["notify"]["desktop"].as_bool(), Some(true));

    std::fs::write(&config, "[notify]\nbell = false\n").unwrap();
    let o = govrun(&["config", "notify"], ws.path(), home.path(), false);
    assert!(
        stdout(&o).starts_with("notify: bell off, desktop on\n"),
        "{o:?}"
    );

    let o = govrun(&["config", "notify", "loud"], ws.path(), home.path(), false);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&o.stderr).trim(),
        "error: govrun config notify takes on or off"
    );
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "[notify]\nbell = false\n"
    );
}
