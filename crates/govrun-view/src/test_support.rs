//! Fixtures for the view's unit tests.

use std::path::PathBuf;

use govrun_app::Connection;
use govrun_audit::LocalAudit;

use crate::ViewContext;

/// A program that exists on this platform and exits with a failure at
/// once, whatever its arguments: the stand-in for the `govrun` binary.
pub const FALSE_BIN: &str = if cfg!(windows) {
    r"C:\Windows\System32\whoami.exe"
} else {
    "/usr/bin/false"
};

/// A context on a fresh temporary audit directory, standalone, with
/// colour on. The directory lives as long as the process.
pub fn context() -> ViewContext {
    let dir = tempfile::tempdir().expect("tempdir");
    // The workspace name reaches the rail and the form. A random temp name
    // such as `.tmp1IFDS2` can hold four capitals and trip the no-shouting
    // test, so every test works in a quietly named folder inside it.
    let path = dir.path().join("workspace");
    std::fs::create_dir_all(&path).expect("workspace dir");
    std::mem::forget(dir);
    ViewContext {
        version: "0.1.0".to_string(),
        connection: Connection::NotConnected,
        link: None,
        detected: Vec::new(),
        cwd: path.clone(),
        data_dir: path.clone(),
        govrun_bin: PathBuf::from(FALSE_BIN),
        audit: LocalAudit::open(&path).expect("audit"),
        color: true,
        enforce: false,
        auto_approve: false,
        manual_approve: false,
        opened: crate::Opened::Launch,
        other_engines: true,
        no_auto: false,
        // Tests of the column assume it open; `governance_open = false`
        // is the production default (see `collapsed_by_default`).
        governance_open: true,
        rail_width: None,
        governance_width: None,
        save_widths: None,
        release: None,
    }
}

/// A context on an existing directory `dir`, standalone, colour on.
pub fn context_in(dir: &std::path::Path) -> ViewContext {
    let path = dir.to_path_buf();
    ViewContext {
        version: "0.1.0".to_string(),
        connection: Connection::NotConnected,
        link: None,
        detected: Vec::new(),
        cwd: path.clone(),
        data_dir: path.clone(),
        govrun_bin: PathBuf::from(FALSE_BIN),
        audit: LocalAudit::open(&path).expect("audit"),
        color: true,
        enforce: false,
        auto_approve: false,
        manual_approve: false,
        opened: crate::Opened::Launch,
        other_engines: true,
        no_auto: false,
        // Tests of the column assume it open; `governance_open = false`
        // is the production default (see `collapsed_by_default`).
        governance_open: true,
        rail_width: None,
        governance_width: None,
        save_widths: None,
        release: None,
    }
}

/// A task with an ask and a deny verdict, a tool call, one call still
/// running and an egress destination: every governance and watch path.
/// `enforced` picks the zone.
pub fn governed_task(enforced: bool) -> crate::model::ViewTask {
    use chrono::Utc;
    use govrun_core::{Event, EventKind, VerdictKind};
    use uuid::Uuid;
    let id = Uuid::new_v4();
    let mut t = crate::model::ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
    let ev = |kind| Event {
        prev: None,
        id: Uuid::new_v4(),
        task_id: id,
        at: Utc::now(),
        kind,
    };
    let kinds = vec![
        EventKind::TaskStarted {
            engine: govrun_core::EngineId::ClaudeCode,
            model: "claude".into(),
            cwd: "/w".into(),
            pid: None,
            enforced: Some(enforced),
            rules: None,
            name: None,
            session: None,
            continues: None,
        },
        EventKind::ToolCallStarted {
            tool: "Bash".into(),
            summary: "ls".into(),
            subject: String::new(),
        },
        EventKind::ToolCall {
            tool: "Bash".into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: None,
            bytes_returned: 0,
            error: None,
        },
        EventKind::Verdict {
            tool: "Edit".into(),
            verdict: VerdictKind::Ask,
            rule: Some("edits need approval".into()),
            reason: None,
        },
        EventKind::Verdict {
            tool: "Write".into(),
            verdict: VerdictKind::Deny,
            rule: Some("no writes to /etc".into()),
            reason: None,
        },
        EventKind::ToolCallStarted {
            tool: "Read".into(),
            summary: "/w/src/main.rs".into(),
            subject: String::new(),
        },
    ];
    for k in kinds {
        t.apply(ev(k));
    }
    t.state = crate::model::TaskState::Running {
        since: std::time::Instant::now(),
    };
    t
}
