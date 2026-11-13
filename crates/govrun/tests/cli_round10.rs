//! The CLI's words agree: spend through the one formatter (never `n/a`),
//! call counts in the mode's words, the other engines named only while
//! they are on, and `doctor` with one tagline, whole words and an honest brief
//! mark right after `govrun init`.

use std::path::Path;
use std::process::{Command, Output};

use govrun_audit::LocalAudit;
use govrun_core::{EngineId, Event, EventKind, FinishReason, VerdictKind};
use uuid::Uuid;

/// Runs the binary with a temp home, the app address pointing nowhere,
/// and the launcher off unless `launcher` is set.
fn govrun(args: &[&str], ws: &Path, home: &Path, launcher: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_govrun"));
    cmd.args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("NO_COLOR", "1")
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir(ws);
    if launcher {
        cmd.env("GOVRUN_LAUNCHER", "1");
    }
    cmd.output().expect("run govrun")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn ev(task: Uuid, kind: EventKind) -> Event {
    Event {
        prev: None,
        id: Uuid::new_v4(),
        task_id: task,
        at: chrono::Utc::now(),
        kind,
    }
}

/// Writes one native-harness agent into the home's audit.
fn record(home: &Path, name: &str, enforced: bool, cost: f64, reason: FinishReason) -> Uuid {
    let audit = LocalAudit::open(home.join("govrun-home").join("audit")).unwrap();
    let task = Uuid::new_v4();
    let mut events = vec![ev(
        task,
        EventKind::TaskStarted {
            engine: EngineId::Native,
            model: "claude-sonnet-5".into(),
            cwd: "/w".into(),
            pid: None,
            enforced: Some(enforced),
            rules: Some(0),
            name: Some(name.into()),
            session: None,
            continues: None,
        },
    )];
    events.push(ev(
        task,
        EventKind::ToolCallStarted {
            tool: "bash".into(),
            summary: "ls".into(),
            subject: String::new(),
        },
    ));
    if enforced {
        events.push(ev(
            task,
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Allow,
                rule: Some("default".into()),
                reason: None,
            },
        ));
    }
    events.push(ev(
        task,
        EventKind::ToolCall {
            tool: "bash".into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: Some(0),
            bytes_returned: 33,
            error: None,
        },
    ));
    if cost > 0.0 {
        events.push(ev(
            task,
            EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "anthropic".into(),
                route: None,
                model: "claude-sonnet-5".into(),
                input_tokens: 100,
                output_tokens: 20,
                cost_usd: cost,
                latency_ms: 5,
                context_files: vec![],
            },
        ));
    }
    events.push(ev(
        task,
        EventKind::TaskFinished {
            cost_usd: cost,
            files_changed: 0,
            flags: 0,
            exit_code: None,
            reason: Some(reason),
            error: None,
        },
    ));
    for e in &events {
        audit.append(e).unwrap();
    }
    task
}

#[test]
fn summary_and_agents_print_the_same_spend_and_counts() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    record(
        home.path(),
        "cheap one",
        true,
        0.00116,
        FinishReason::Completed,
    );
    record(
        home.path(),
        "cut short",
        false,
        0.0,
        FinishReason::Interrupted,
    );

    let cheap = stdout(&govrun(
        &["summary", "cheap one"],
        ws.path(),
        home.path(),
        false,
    ));
    assert!(cheap.contains("\nspend: $0.0012\n"), "{cheap}");
    assert!(cheap.contains("\n1 checked · 0 blocked\n"), "{cheap}");
    assert!(cheap.contains("\n  verdicts: allow 1\n"), "{cheap}");

    let cut = stdout(&govrun(
        &["summary", "cut short"],
        ws.path(),
        home.path(),
        false,
    ));
    assert!(cut.contains("\nspend: $0.00\n"), "{cut}");
    assert!(!cut.contains("n/a"), "{cut}");
    assert!(cut.contains("\n1 recorded\n"), "{cut}");
    assert!(cut.contains("\n  verdicts: no verdict 1\n"), "{cut}");

    let agents = stdout(&govrun(&["agents"], ws.path(), home.path(), false));
    let row = |name: &str| {
        agents
            .lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("{name}: {agents}"))
            .to_string()
    };
    assert!(
        agents.lines().next().unwrap().contains("  SPEND  "),
        "{agents}"
    );
    let c = row("cheap one");
    assert!(c.contains("  1 checked · 0 blocked  "), "{c}");
    assert!(c.contains("  $0.0012  "), "{c}");
    let i = row("cut short");
    assert!(i.contains("  1 recorded  "), "{i}");
    assert!(i.contains("  $0.00  "), "{i}");
    assert!(!agents.contains("n/a"), "{agents}");
}

#[test]
fn the_launcher_is_off_by_default_and_other_engines_are_named_only_while_on() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    for launcher in [false, true] {
        let help = stdout(&govrun(&["--help"], ws.path(), home.path(), launcher));
        assert!(help.contains("more:\n  launch   "), "{help}");
        for name in ["claude-code", "codex", "gemini", "opencode"] {
            assert!(!help.contains(name), "{name}: {help}");
        }
    }

    // Off, `launch` for another engine says so in one line and exits 2.
    let gate = govrun(
        &["launch", "--engine", "codex"],
        ws.path(),
        home.path(),
        false,
    );
    assert_eq!(gate.status.code(), Some(2), "{gate:?}");
    assert_eq!(
        stdout(&gate).trim_end(),
        "launcher is off · govrun config launcher on turns it on"
    );
    let help = stdout(&govrun(
        &["launch", "--help"],
        ws.path(),
        home.path(),
        false,
    ));
    // Its own help names `govrun config` for the switch and calls the
    // view the launcher.
    assert!(help.contains("`govrun config` names the switch"), "{help}");
    assert!(help.contains("The launcher, directly"), "{help}");

    let doctor_off = stdout(&govrun(&["doctor"], ws.path(), home.path(), false));
    assert!(
        doctor_off.lines().any(|l| l == "launcher: off (default)"),
        "{doctor_off}"
    );
    assert!(!doctor_off.contains("engine codex"), "{doctor_off}");
    let doctor_on = stdout(&govrun(&["doctor"], ws.path(), home.path(), true));
    assert!(
        doctor_on.lines().any(|l| l == "launcher: on"),
        "{doctor_on}"
    );
    // Set in the config: `govrun config launcher on|off`, then doctor.
    for (word, line) in [("on", "launcher: on"), ("off", "launcher: off")] {
        let set = govrun(&["config", "launcher", word], ws.path(), home.path(), false);
        assert!(set.status.success(), "{set:?}");
        let doctor = stdout(&govrun(&["doctor"], ws.path(), home.path(), false));
        assert!(doctor.lines().any(|l| l == line), "{word}: {doctor}");
    }
    // On in the config, `launch` no longer refuses (no terminal: its help).
    govrun(&["config", "launcher", "on"], ws.path(), home.path(), false);
    let out = govrun(&["launch"], ws.path(), home.path(), false);
    assert!(!stdout(&out).contains("launcher is off"), "{out:?}");
    govrun(
        &["config", "launcher", "off"],
        ws.path(),
        home.path(),
        false,
    );
    assert!(
        doctor_on.lines().any(|l| l.starts_with("engine codex: ")),
        "{doctor_on}"
    );
}

#[test]
fn doctor_after_init_prints_the_tagline_once_whole_words_and_the_template_brief() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let init = govrun(&["init"], ws.path(), home.path(), false);
    assert!(init.status.success(), "{init:?}");
    // `init` reports the brief it just wrote the way doctor does.
    let init_out = stdout(&init);
    assert!(init_out.contains("brief · template"), "{init_out}");
    assert!(!init_out.contains("brief ✗"), "{init_out}");

    let out = stdout(&govrun(&["doctor"], ws.path(), home.path(), false));
    assert_eq!(out.matches(govrun_tui::TAGLINE).count(), 1, "{out}");
    assert_eq!(
        out.lines().filter(|l| l.starts_with("brand: ")).count(),
        1,
        "the brand line once: {out}"
    );
    assert_eq!(out.lines().next(), Some(govrun_tui::brand_line().as_str()));

    // The harness block: no line past 80 columns, no word cut in two.
    let start = out
        .lines()
        .position(|l| l.starts_with("harness coverage"))
        .unwrap_or_else(|| panic!("{out}"));
    let block: Vec<&str> = out
        .lines()
        .skip(start)
        .take_while(|l| !l.contains(": ") || l.starts_with(' ') || l.starts_with("harness"))
        .collect();
    for l in &block {
        assert!(
            unicode_width::UnicodeWidthStr::width(*l) <= 80,
            "{l:?}\n{out}"
        );
    }
    let text = block.join(" ");
    assert!(text.contains(" gaps "), "{out}");
    for word in ["formatter", "structure", "harnessability"] {
        assert!(text.contains(word), "{word}: {out}");
    }

    // The template brief is named as such, with what to add.
    assert!(block[0].contains("brief · template"), "{out}");
    assert!(!text.contains("brief ✗"), "{out}");
    assert!(!text.contains("no brief:"), "{out}");
    assert!(text.contains("template only · add a goal"), "{out}");
}

/// `govrun launch --no-auto` opens on the form (the harness starts
/// otherwise); the flag is offered in `launch --help` and parses.
#[test]
fn launch_offers_no_auto() {
    let ws = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let help = stdout(&govrun(
        &["launch", "--help"],
        ws.path(),
        home.path(),
        false,
    ));
    assert!(help.contains("--no-auto"), "{help}");
    assert!(help.contains("GOVRUN_NO_AUTO=1"), "{help}");
    // Without a terminal the view never opens; the flag still parses.
    let out = govrun(
        &["launch", "--no-auto", "--plain", "--engine", "codex"],
        ws.path(),
        home.path(),
        false,
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("unexpected argument"),
        "{out:?}"
    );
}

/// Runs the binary as a tool call inside a session would: the session
/// marker set to `marker` (`1` for any call, `asked` for the one the user
/// answered `y` to on its harness-config ask).
fn in_session(args: &[&str], ws: &Path, home: &Path, marker: &str) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_govrun"));
    cmd.args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("NO_COLOR", "1")
        .env_remove("GOVRUN_LAUNCHER")
        .env("GOVRUN_IN_SESSION", marker)
        .current_dir(ws);
    cmd.output().expect("run govrun")
}

#[test]
fn from_a_session_setup_changes_need_the_users_answer_and_stay_proposed() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let (w, h) = (ws.path(), home.path());
    // Any session call: a change is refused, a read is not.
    for args in [
        &["config", "auto", "on"][..],
        &["init"],
        &["mcp", "add", "x", "--", "srv"],
        &["hook", "add", "x", "--event", "ask", "--", "true"],
    ] {
        assert_eq!(
            in_session(args, w, h, "1").status.code(),
            Some(2),
            "{args:?}"
        );
    }
    assert!(in_session(&["config", "auto"], w, h, "1").status.success());
    // On the user's `y`: config changes, a hook and a server are proposed.
    assert!(
        in_session(&["config", "auto", "off"], w, h, "asked")
            .status
            .success()
    );
    let add = in_session(
        &["hook", "add", "g", "--event", "ask", "--", "true"],
        w,
        h,
        "asked",
    );
    assert!(stdout(&add).contains("/hooks approve g"), "{add:?}");
    let add = in_session(&["mcp", "add", "p", "--", "srv"], w, h, "asked");
    assert!(stdout(&add).contains("/mcp approve p"), "{add:?}");
    let doctor = stdout(&govrun(&["doctor"], w, h, false));
    assert!(doctor.contains("hooks: 1 · 1 not approved"), "{doctor}");
    // Bulk or `--yes` approval from a session is refused; one by name is not.
    for args in [
        &["mcp", "approve", "--yes"][..],
        &["mcp", "approve"],
        &["hook", "approve", "--yes"],
        &["mcp", "approve", "p", "--yes"],
    ] {
        assert_eq!(
            in_session(args, w, h, "asked").status.code(),
            Some(2),
            "{args:?}"
        );
    }
    assert!(
        in_session(&["mcp", "approve", "p"], w, h, "asked")
            .status
            .success()
    );
    assert!(
        in_session(&["hook", "approve", "g"], w, h, "asked")
            .status
            .success()
    );
    let doctor = stdout(&govrun(&["doctor"], w, h, false));
    assert!(doctor.contains("hooks: 1\n"), "{doctor}");
}
