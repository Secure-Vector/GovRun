mod common;

use common::{bash, change, fetch, outcome};
use govrun_core::{Severity, VerdictKind};
use govrun_govern::detect::{self, DetectCtx};
use govrun_govern::{FlagConfig, Mode, line_delta};
use govrun_tools::ToolKind;

fn ctx(flags: &FlagConfig) -> DetectCtx<'_> {
    DetectCtx {
        flags,
        mode: Mode::Observe,
        local_verdict: None,
        lines_changed: 0,
        task_files: 1,
        files_crossed: false,
        new_host: false,
        in_git: true,
    }
}

#[test]
fn secret_in_output() {
    let f = FlagConfig::default();
    let i = bash(std::path::Path::new("/w"), "cat .env");
    let mut o = outcome("x");
    assert_eq!(detect::secret_in_output(&ctx(&f), &i, &o), None);
    o.redactions = 3;
    let flag = detect::secret_in_output(&ctx(&f), &i, &o).unwrap();
    assert_eq!(flag.severity, Severity::High);
    assert_eq!(flag.what, "3 secrets redacted in bash output");
}

#[test]
fn large_change_by_lines_and_by_files() {
    let f = FlagConfig::default();
    let i = change(ToolKind::Edit, "/w/a.rs".into());
    let o = outcome("");
    let rows = [
        (400, false, None),
        (401, false, Some(Severity::Medium)),
        (10, true, Some(Severity::Medium)),
    ];
    for (lines, crossed, want) in rows {
        let c = DetectCtx {
            lines_changed: lines,
            files_crossed: crossed,
            ..ctx(&f)
        };
        assert_eq!(detect::large_change(&c, &i, &o).map(|x| x.severity), want);
    }
    // Not a change tool.
    let c = DetectCtx {
        lines_changed: 1000,
        ..ctx(&f)
    };
    assert_eq!(
        detect::large_change(&c, &bash("/w".as_ref(), "ls"), &o),
        None
    );
}

#[test]
fn destructive_shape_observed() {
    let f = FlagConfig::default();
    let ws = std::path::Path::new("/w");
    let o = outcome("");
    let rows = [
        (
            Mode::Observe,
            "git push --force",
            Some(VerdictKind::Deny),
            Some(Severity::High),
        ),
        (
            Mode::Observe,
            "rm -rf build",
            Some(VerdictKind::Ask),
            Some(Severity::Medium),
        ),
        (Mode::Observe, "ls", None, None),
        // A write into the temp folder, or any write outside the workspace
        // alone, is the floor's to judge: no destructive flag.
        (
            Mode::Observe,
            "echo x > /tmp/pw-launch-test.mjs",
            Some(VerdictKind::Allow),
            None,
        ),
        (
            Mode::Observe,
            "echo x > /opt/notes.txt",
            Some(VerdictKind::Ask),
            None,
        ),
        (
            Mode::Observe,
            "git reset --hard",
            Some(VerdictKind::Ask),
            Some(Severity::Medium),
        ),
        (
            Mode::Enforce,
            "git push --force",
            Some(VerdictKind::Deny),
            None,
        ),
    ];
    for (mode, cmd, local, want) in rows {
        let c = DetectCtx {
            mode,
            local_verdict: local,
            ..ctx(&f)
        };
        let got = detect::destructive_shape_observed(&c, &bash(ws, cmd), &o);
        assert_eq!(got.as_ref().map(|x| x.severity), want, "{cmd}");
        if want == Some(Severity::High) {
            assert!(got.unwrap().what.contains("would block in enforce mode"));
        }
    }
}

#[test]
fn egress_new_host() {
    let f = FlagConfig::default();
    let i = fetch("https://docs.rs/x", "docs.rs");
    let o = outcome("");
    assert_eq!(detect::egress_new_host(&ctx(&f), &i, &o), None);
    let c = DetectCtx {
        new_host: true,
        ..ctx(&f)
    };
    let flag = detect::egress_new_host(&c, &i, &o).unwrap();
    assert_eq!(flag.severity, Severity::Low);
    assert_eq!(flag.where_to.as_deref(), Some("docs.rs"));
}

#[test]
fn write_outside_git() {
    let f = FlagConfig::default();
    let i = change(ToolKind::Write, "/w/a.txt".into());
    let o = outcome("");
    assert_eq!(detect::write_outside_git(&ctx(&f), &i, &o), None);
    let c = DetectCtx {
        in_git: false,
        ..ctx(&f)
    };
    assert_eq!(
        detect::write_outside_git(&c, &i, &o).map(|x| x.severity),
        Some(Severity::Low)
    );
}

#[test]
fn disabled_flags_stay_quiet() {
    let mut f = FlagConfig::default();
    f.secret_in_output.enabled = false;
    let mut o = outcome("");
    o.redactions = 1;
    assert_eq!(
        detect::secret_in_output(&ctx(&f), &bash("/w".as_ref(), "env"), &o),
        None
    );
}

#[test]
fn gate_tracks_hosts_and_files_per_task() {
    use govrun_govern::{Gate, Policy, VecSink};
    use std::sync::Arc;
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    let policy = Policy::parse("[flags]\nlarge_change = { files = 2 }").unwrap();
    let sink = Arc::new(VecSink::default());
    let g = Gate::new(
        policy,
        Mode::Observe,
        ws.path(),
        uuid_v4(),
        Box::new(sink.clone()),
    );
    let f1 = fetch("https://docs.rs/a", "docs.rs");
    assert_eq!(g.after("a", &f1, &outcome(""), None).len(), 1);
    assert!(g.after("b", &f1, &outcome(""), None).is_empty());
    let mut flags = Vec::new();
    for n in ["a", "b", "c", "d"] {
        let p = ws.path().join(n);
        flags.extend(g.after(
            n,
            &change(ToolKind::Write, p.clone()),
            &common::touched("wrote (1 lines, 1 bytes)", p),
            None,
        ));
    }
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert_eq!(flags[0].rule, "large_change");

    // Outside any git repo.
    let bare = tempfile::tempdir().unwrap();
    let p = bare.path().join("x");
    let got = g.after(
        "e",
        &change(ToolKind::Write, p.clone()),
        &common::touched("wrote (1 lines, 1 bytes)", p),
        None,
    );
    assert!(got.iter().any(|f| f.rule == "write_outside_git"));
}

fn uuid_v4() -> uuid::Uuid {
    uuid::Uuid::new_v4()
}

#[test]
fn line_delta_reads_edit_and_write_summaries() {
    assert_eq!(line_delta("edit a.rs (1 replacement, -2 +5 lines)"), (5, 2));
    assert_eq!(
        line_delta("wrote a.rs (12 lines, 90 bytes), created"),
        (12, 0)
    );
    assert_eq!(line_delta("nothing"), (0, 0));
}
