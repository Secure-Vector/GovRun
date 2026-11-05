//! `govrun audit verify` walks an agent's audit hash chain: one line per
//! agent, exit 0 when every chain holds (or predates the chain), 1 when
//! one is broken, 2 for an agent with no audit file. The summary and the
//! receipt print the chain line too.

use std::path::Path;
use std::process::{Command, Output};

use govrun_audit::LocalAudit;
use govrun_core::{EngineId, Event, EventKind, FinishReason};
use uuid::Uuid;

fn govrun(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_govrun"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_AUDIT_DIR", home.join("audit"))
        .env("NO_COLOR", "1")
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir(home)
        .output()
        .expect("run govrun")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn ev(task: Uuid, kind: EventKind) -> Event {
    Event {
        id: Uuid::new_v4(),
        task_id: task,
        at: chrono::Utc::now(),
        kind,
        prev: None,
    }
}

/// Records a finished three-row agent in the home's audit.
fn record(home: &Path) -> Uuid {
    let audit = LocalAudit::open(home.join("audit")).unwrap();
    let task = Uuid::new_v4();
    for kind in [
        EventKind::TaskStarted {
            engine: EngineId::Native,
            model: "claude-sonnet-5".into(),
            cwd: home.display().to_string(),
            pid: None,
            enforced: Some(true),
            rules: Some(0),
            name: None,
            session: None,
            continues: None,
        },
        EventKind::ToolCall {
            tool: "bash".into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: Some(0),
            bytes_returned: 33,
            error: None,
        },
        EventKind::TaskFinished {
            cost_usd: 0.0,
            files_changed: 0,
            flags: 0,
            exit_code: Some(0),
            reason: Some(FinishReason::Completed),
            error: None,
        },
    ] {
        audit.append(&ev(task, kind)).unwrap();
    }
    task
}

/// Changes one byte inside row 2 (its command `ls` becomes `lz`).
fn edit_row_2(home: &Path, task: Uuid) {
    let path = home.join("audit").join(format!("{task}.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let mut rows: Vec<String> = text.lines().map(str::to_string).collect();
    assert!(rows[1].contains("\"ls\""), "{}", rows[1]);
    rows[1] = rows[1].replace("\"ls\"", "\"lz\"");
    std::fs::write(&path, rows.join("\n") + "\n").unwrap();
}

/// The head on the `audit chain · intact · head <hex>` line of `out`.
fn chain_head(out: &Output) -> Option<&str> {
    std::str::from_utf8(&out.stdout)
        .ok()?
        .lines()
        .find_map(|l| l.trim().strip_prefix("audit chain · intact · head "))
}

#[test]
fn verify_prints_the_intact_line_and_exits_0() {
    let home = tempfile::tempdir().unwrap();
    let task = record(home.path());
    let out = govrun(home.path(), &["audit", "verify", &task.to_string()]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    let line = text.lines().next().unwrap_or_default();
    assert!(
        line.starts_with(&format!("{task} · 3 rows · intact · head ")),
        "{text}"
    );
    let head = line.rsplit(' ').next().unwrap();
    assert_eq!(head.len(), 64, "{text}");
    assert!(head.chars().all(|c| c.is_ascii_hexdigit()), "{text}");
}

#[test]
fn verify_finds_an_edited_row_and_exits_1() {
    let home = tempfile::tempdir().unwrap();
    let task = record(home.path());
    edit_row_2(home.path(), task);
    let out = govrun(home.path(), &["audit", "verify", &task.to_string()]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        stdout(&out).contains(&format!(
            "{task} · 3 rows · broken at row 3: prev does not match row 2"
        )),
        "{out:?}"
    );
}

#[test]
fn verify_all_covers_every_agent() {
    let home = tempfile::tempdir().unwrap();
    let a = record(home.path());
    let b = record(home.path());
    let out = govrun(home.path(), &["audit", "verify", "--all"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    for t in [a, b] {
        assert!(
            text.lines()
                .any(|l| l.starts_with(&format!("{t} · 3 rows · intact"))),
            "{text}"
        );
    }
    edit_row_2(home.path(), b);
    let out = govrun(home.path(), &["audit", "verify", "--all"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains(&format!("{a} · 3 rows · intact")), "{text}");
    assert!(
        text.contains(&format!("{b} · 3 rows · broken at row 3")),
        "{text}"
    );
}

#[test]
fn verify_of_an_agent_with_no_audit_exits_2() {
    let home = tempfile::tempdir().unwrap();
    record(home.path());
    let missing = Uuid::new_v4().to_string();
    let out = govrun(home.path(), &["audit", "verify", &missing]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
fn the_summary_and_the_receipt_print_the_chain_line() {
    let home = tempfile::tempdir().unwrap();
    let task = record(home.path());
    let out = govrun(home.path(), &["summary", &task.to_string()]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(chain_head(&out).map(str::len), Some(64), "{out:?}");

    // The receipt of the session the task is, read from the audit.
    let sessions = home.path().join(".govrun").join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join(format!("{task}.jsonl")), "").unwrap();
    let out = govrun(home.path(), &["receipt", &task.to_string()[..8]]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(chain_head(&out).map(str::len), Some(32), "{out:?}");

    edit_row_2(home.path(), task);
    let out = govrun(home.path(), &["summary", &task.to_string()]);
    assert!(
        stdout(&out)
            .lines()
            .any(|l| l.trim() == "audit chain · broken at row 3"),
        "{out:?}"
    );
}

#[test]
fn a_head_noted_from_the_receipt_verifies_after_the_task_grew() {
    let home = tempfile::tempdir().unwrap();
    let task = record(home.path());
    let path = home.path().join("audit").join(format!("{task}.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let row2 = text.lines().nth(1).unwrap();
    let noted = govrun_core::fsutil::sha256_hex(row2.as_bytes());
    // The task grows after the head was noted.
    let audit = LocalAudit::open(home.path().join("audit")).unwrap();
    audit
        .append(&ev(
            task,
            EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("pwd".into()),
                paths: vec![],
                exit_code: Some(0),
                bytes_returned: 5,
                error: None,
            },
        ))
        .unwrap();
    let id = task.to_string();
    let out = govrun(
        home.path(),
        &["audit", "verify", &id, "--head", &noted[..32]],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        stdout(&out).contains(&format!("{task} · 4 rows · intact · head ")),
        "{out:?}"
    );
    assert!(stdout(&out).contains(" · noted head is row 2"), "{out:?}");

    let wrong = "0".repeat(64);
    let out = govrun(home.path(), &["audit", "verify", &id, "--head", &wrong]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        stdout(&out).contains("noted head is no row of this chain"),
        "{out:?}"
    );

    // Too short to be a check.
    let out = govrun(
        home.path(),
        &["audit", "verify", &id, "--head", &noted[..12]],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
fn verify_all_reports_each_unreadable_file_and_goes_on() {
    let home = tempfile::tempdir().unwrap();
    let a = record(home.path());
    let audit = home.path().join("audit");
    // The same agent under a second spelling of its id: verified once.
    std::fs::copy(
        audit.join(format!("{a}.jsonl")),
        audit.join(format!("{}.jsonl", a.simple())),
    )
    .unwrap();
    // A stray file whose id has no audit file under the usual name.
    let stray = Uuid::new_v4();
    std::fs::write(audit.join(format!("{}.jsonl", stray.simple())), "{}\n").unwrap();
    let b = record(home.path());
    let out = govrun(home.path(), &["audit", "verify", "--all"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let text = stdout(&out);
    for t in [a, b] {
        assert_eq!(
            text.lines()
                .filter(|l| l.starts_with(&format!("{t} · 3 rows · intact")))
                .count(),
            1,
            "{text}"
        );
    }
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(&stray.to_string()), "{err}");
}
