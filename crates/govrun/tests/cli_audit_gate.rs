//! Nothing runs unrecorded: with an audit folder that cannot take a
//! record, the harness refuses to start with one line naming the folder
//! and the reason (exit 2), and `govrun doctor` says so.

use std::path::Path;
use std::process::{Command, Output};

fn govrun(home: &Path, audit: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_govrun"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env("GOVRUN_AUDIT_DIR", audit)
        .env("ANTHROPIC_API_KEY", "")
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir(home)
        .output()
        .expect("run govrun")
}

#[test]
fn the_harness_refuses_to_start_when_the_audit_folder_is_a_file() {
    let home = tempfile::tempdir().unwrap();
    let audit = home.path().join("audit");
    std::fs::write(&audit, "not a directory\n").unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let out = govrun(
        home.path(),
        &audit,
        &["harness", "--child", "--task", &id, "--", "hi"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "{err}");
    let want = format!(
        "error: the audit folder {} (GOVRUN_AUDIT_DIR) cannot be used: ",
        audit.display()
    );
    assert!(lines[0].starts_with(&want), "{err}");
    // Still a file: nothing was recorded anywhere.
    assert!(audit.is_file());
}

#[test]
fn doctor_reports_the_audit_folder_and_never_creates_it() {
    let home = tempfile::tempdir().unwrap();
    let audit = home.path().join("audit");
    let line = |text: &str| {
        text.lines()
            .find(|l| l.starts_with("audit: "))
            .unwrap_or_else(|| panic!("{text}"))
            .to_string()
    };
    let out = govrun(home.path(), &audit, &["doctor"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        line(&text),
        format!("audit: {} (not created yet)", audit.display())
    );
    assert!(!audit.exists(), "doctor never creates the folder");

    std::fs::create_dir(&audit).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o700)).unwrap();
        let out = govrun(home.path(), &audit, &["doctor"]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            line(&text),
            format!("audit: {} · mode 700 · writable", audit.display())
        );
        std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = govrun(home.path(), &audit, &["doctor"]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(line(&text).contains("not owner-only (mode 755)"), "{text}");
        let mode = std::fs::metadata(&audit).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "doctor never chmods");
    }

    std::fs::remove_dir_all(&audit).unwrap();
    std::fs::write(&audit, "x").unwrap();
    let out = govrun(home.path(), &audit, &["doctor"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        line(&text),
        format!(
            "audit: the audit folder {} (GOVRUN_AUDIT_DIR) cannot be used: not a folder · nothing starts until it can",
            audit.display()
        )
    );
}

/// Every entry point reads `GOVRUN_AUDIT_DIR` the same way and refuses
/// the same folder with the same line, never touching it.
#[test]
fn every_entry_point_refuses_the_same_folder_the_same_way() {
    let home = tempfile::tempdir().unwrap();
    let audit = home.path().join("audit");
    std::fs::create_dir(&audit).unwrap();
    std::fs::write(audit.join("notes.txt"), "mine\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let want = format!(
        "error: the audit folder {} (GOVRUN_AUDIT_DIR) cannot be used: holds notes.txt, not an audit file",
        audit.display()
    );
    let id = uuid::Uuid::new_v4().to_string();
    for args in [
        vec!["harness", "--child", "--task", id.as_str(), "--", "hi"],
        vec!["agents"],
        vec!["summary", id.as_str()],
    ] {
        let out = govrun(home.path(), &audit, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.lines().any(|l| l == want), "{args:?}: {err}");
    }
    assert_eq!(
        std::fs::read_dir(&audit).unwrap().count(),
        1,
        "nothing added"
    );
}

/// An owner-only audit folder holding `rows` as the task `id`'s file.
fn audit_with(home: &Path, id: &str, rows: &str) -> std::path::PathBuf {
    let audit = home.join("audit");
    std::fs::create_dir(&audit).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(audit.join(format!("{id}.jsonl")), rows).unwrap();
    audit
}

fn started_row(id: &str) -> String {
    format!(
        "{{\"id\":\"{}\",\"task_id\":\"{id}\",\"at\":\"2026-10-09T10:00:00Z\",\"kind\":{{\"type\":\"task_started\",\"engine\":\"govrun\",\"model\":\"fake-model\",\"cwd\":\"/home/tester/repo\"}}}}\n",
        uuid::Uuid::new_v4()
    )
}

/// A task whose rows cannot be read is still listed, with `-` fields.
#[test]
fn agents_lists_a_task_whose_rows_are_unreadable() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let audit = audit_with(home.path(), &id, "garbage\n{not json\n");
    let out = govrun(home.path(), &audit, &["agents"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&id[..8]), "{text}");
}

/// A garbage middle row and a row of a newer kind do not cost the rest.
#[test]
fn a_damaged_middle_row_does_not_make_the_task_unreadable() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let future = format!(
        "{{\"id\":\"{}\",\"task_id\":\"{id}\",\"at\":\"2026-10-09T10:00:01Z\",\"kind\":{{\"type\":\"from_the_future\",\"x\":1}}}}\n",
        uuid::Uuid::new_v4()
    );
    let rows = format!("{}garbage\n{future}", started_row(&id));
    let audit = audit_with(home.path(), &id, &rows);
    let out = govrun(home.path(), &audit, &["summary", &id]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let out = govrun(home.path(), &audit, &["agents"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&id[..8]), "{text}");
}

/// GovRun without `GOVRUN_AUDIT_DIR`: the audit is `GOVRUN_HOME/audit`.
#[cfg(unix)]
fn govrun_default(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_govrun"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("GOVRUN_HOME", home.join("govrun-home"))
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env_remove("GOVRUN_AUDIT_DIR")
        .env("ANTHROPIC_API_KEY", "")
        .env_remove("GOVRUN_LAUNCHER")
        .current_dir({
            // GOVRUN_HOME is ignored when it holds the working folder.
            let work = home.join("work");
            std::fs::create_dir_all(&work).unwrap();
            work
        })
        .output()
        .expect("run govrun")
}

/// A data folder moved elsewhere and linked back still works: the default
/// audit folder is followed to its target.
#[cfg(unix)]
#[test]
fn a_linked_default_audit_folder_still_works() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let real = audit_with(home.path(), &id, &started_row(&id));
    std::fs::create_dir_all(home.path().join("govrun-home")).unwrap();
    std::os::unix::fs::symlink(&real, home.path().join("govrun-home").join("audit")).unwrap();
    let out = govrun_default(home.path(), &["agents"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&id[..8]),
        "{out:?}"
    );
    let out = govrun_default(home.path(), &["doctor"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = text.lines().find(|l| l.starts_with("audit: ")).unwrap();
    assert!(line.ends_with("· writable"), "{line}");
}

/// A `GOVRUN_AUDIT_DIR` that goes through a link is refused, naming the
/// variable and the path.
#[cfg(unix)]
#[test]
fn a_linked_audit_override_is_refused_by_name() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let real = audit_with(home.path(), &id, &started_row(&id));
    let link = home.path().join("linked-audit");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let out = govrun(home.path(), &link, &["agents"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("GOVRUN_AUDIT_DIR"), "{err}");
    assert!(err.contains(&link.display().to_string()), "{err}");
    assert!(err.contains("link"), "{err}");
}
