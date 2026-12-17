mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;

use common::{bash, change, fetch, outcome, touched};
use govrun_app::{AppClient, Decision};
use govrun_core::{EventKind, FinishReason, VerdictKind};
use govrun_govern::{
    AUDIT_NOT_WRITABLE, AskAnswer, AuditSink, Effect, Gate, GateError, GateHooks, Mode, Policy,
    Rule, Source, VecSink, decide, native_engine,
};
use govrun_tools::{Intent, ToolKind};
use uuid::Uuid;

fn gate(mode: Mode, ws: &std::path::Path) -> (Gate, Arc<VecSink>) {
    let sink = Arc::new(VecSink::default());
    let g = Gate::new(
        Policy::default(),
        mode,
        ws,
        Uuid::new_v4(),
        Box::new(sink.clone()),
    );
    (g, sink)
}

fn tags(sink: &VecSink) -> Vec<&'static str> {
    sink.kinds()
        .iter()
        .map(|k| match k {
            EventKind::TaskStarted { .. } => "task_started",
            EventKind::ToolCallStarted { .. } => "started",
            EventKind::Verdict { .. } => "verdict",
            EventKind::VerdictUnavailable { .. } => "unavailable",
            EventKind::ToolCall { .. } => "call",
            EventKind::ChangeSet { .. } => "changeset",
            EventKind::NetworkDestination { .. } => "network",
            EventKind::Flag { .. } => "flag",
            EventKind::Ask { .. } => "ask",
            EventKind::AskResolved { .. } => "ask_resolved",
            EventKind::GuideApplied { .. } => "guide",
            EventKind::SensorRan { .. } => "sensor",
            EventKind::TaskFinished { .. } => "task_finished",
            _ => "other",
        })
        .collect()
}

fn verdict_rule(sink: &VecSink) -> Option<String> {
    sink.kinds().iter().find_map(|k| match k {
        EventKind::Verdict { rule, .. } => rule.clone(),
        _ => None,
    })
}

fn d(v: VerdictKind, r: &str) -> Decision {
    Decision {
        verdict: v,
        reason: Some(r.to_string()),
    }
}

#[test]
fn decision_order_table() {
    let rule = Rule {
        when: Default::default(),
        verdict: VerdictKind::Ask,
        reason: Some("local".into()),
    };
    let hook = d(VerdictKind::Deny, "hook");
    let app_some: Result<Option<Decision>, String> = Ok(Some(d(VerdictKind::Allow, "app")));
    let app_none: Result<Option<Decision>, String> = Ok(None);
    let app_err: Result<Option<Decision>, String> = Err("down".into());
    type Row<'a> = (
        Option<&'a Decision>,
        Option<&'a Result<Option<Decision>, String>>,
        Option<(usize, &'a Rule)>,
        VerdictKind,
        Source,
    );
    let rows: Vec<Row> = vec![
        (
            Some(&hook),
            Some(&app_some),
            Some((2, &rule)),
            VerdictKind::Deny,
            Source::Hook,
        ),
        (Some(&hook), None, None, VerdictKind::Deny, Source::Hook),
        (
            None,
            Some(&app_some),
            Some((2, &rule)),
            VerdictKind::Allow,
            Source::App,
        ),
        (
            None,
            Some(&app_none),
            Some((2, &rule)),
            VerdictKind::Ask,
            Source::Local(2),
        ),
        (
            None,
            Some(&app_err),
            Some((2, &rule)),
            VerdictKind::Ask,
            Source::Local(2),
        ),
        (
            None,
            None,
            Some((0, &rule)),
            VerdictKind::Ask,
            Source::Local(0),
        ),
        (
            None,
            Some(&app_none),
            None,
            VerdictKind::Allow,
            Source::Default,
        ),
        (
            None,
            Some(&app_err),
            None,
            VerdictKind::Allow,
            Source::Default,
        ),
        (None, None, None, VerdictKind::Allow, Source::Default),
    ];
    for (i, (h, a, l, v, s)) in rows.into_iter().enumerate() {
        let (gv, gs, _) = decide(h, a, l);
        assert_eq!((gv, gs), (v, s), "row {i}");
    }

    // A local deny stands over the app; the app still beats a local
    // allow or ask; a hook deny beats everything.
    let deny = Rule {
        when: Default::default(),
        verdict: VerdictKind::Deny,
        reason: Some("local deny".into()),
    };
    let allow = Rule {
        when: Default::default(),
        verdict: VerdictKind::Allow,
        reason: None,
    };
    let app_deny: Result<Option<Decision>, String> = Ok(Some(d(VerdictKind::Deny, "app")));
    let hook_ask = d(VerdictKind::Ask, "hook asks");
    let rows: Vec<Row> = vec![
        (
            None,
            Some(&app_some),
            Some((0, &deny)),
            VerdictKind::Deny,
            Source::Local(0),
        ),
        (
            None,
            Some(&app_deny),
            Some((1, &allow)),
            VerdictKind::Deny,
            Source::App,
        ),
        (
            None,
            Some(&app_none),
            Some((2, &rule)),
            VerdictKind::Ask,
            Source::Local(2),
        ),
        (
            Some(&hook),
            Some(&app_some),
            Some((1, &allow)),
            VerdictKind::Deny,
            Source::Hook,
        ),
        // A hook's ask is not stricter than the local deny.
        (
            Some(&hook_ask),
            Some(&app_some),
            Some((0, &deny)),
            VerdictKind::Deny,
            Source::Local(0),
        ),
    ];
    for (i, (h, a, l, v, s)) in rows.into_iter().enumerate() {
        let (gv, gs, _) = decide(h, a, l);
        assert_eq!((gv, gs), (v, s), "precedence row {i}");
    }
}

struct FixedHook(Decision);
impl GateHooks for FixedHook {
    fn before(&self, _: &Intent) -> Option<Decision> {
        Some(self.0.clone())
    }
}

/// An app that answers every overrides request with `body`.
fn app_serving(body: &'static str) -> AppClient {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    AppClient::new(format!("http://127.0.0.1:{port}"))
}

fn app_down() -> AppClient {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    AppClient::new(format!("http://127.0.0.1:{port}"))
}

#[test]
fn a_local_deny_beats_an_app_allow_and_a_hook_still_tightens() {
    let ws = tempfile::tempdir().unwrap();
    let body = r#"{"synced":[{"tool_id":"bash","effect":"allow","reason":"app ok"}],"total":1}"#;
    let push = bash(ws.path(), "git filter-branch");

    // The policy denies the force push: the app's allow does not loosen it.
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let g = g.with_app(Some(app_serving(body)));
    let r = g.before("c1", &push);
    assert_eq!(
        (r.verdict, r.source),
        (VerdictKind::Deny, Source::BuiltIn(0))
    );
    assert!(matches!(r.effect, Effect::Refuse { .. }), "{r:?}");
    assert!(
        r.reason
            .as_deref()
            .unwrap_or("")
            .contains("app would allow"),
        "{r:?}"
    );
    assert_eq!(
        verdict_rule(&sink).as_deref(),
        Some("built-in rule 1: destructive shell · app would allow")
    );

    // A call the policy allows: a hook's ask still tightens the app's allow.
    let (g, _) = gate(Mode::Enforce, ws.path());
    let g = g
        .with_app(Some(app_serving(body)))
        .with_hooks(Box::new(FixedHook(d(VerdictKind::Ask, "hook says ask"))));
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!((r.verdict, r.source), (VerdictKind::Ask, Source::Hook));

    let (g, _) = gate(Mode::Enforce, ws.path());
    let r = g.before("c1", &push);
    assert_eq!(
        (r.verdict, r.source),
        (VerdictKind::Deny, Source::BuiltIn(0))
    );
}

#[test]
fn app_with_no_rule_falls_back_to_local() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let g = g.with_app(Some(app_serving(r#"{"synced":[],"total":0}"#)));
    let r = g.before("c1", &bash(ws.path(), "git filter-branch"));
    assert_eq!(r.source, Source::BuiltIn(0));
    assert_eq!(tags(&sink), ["started", "verdict"]);
}

#[test]
fn app_error_records_unavailable_and_falls_back_to_local() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let g = g.with_app(Some(app_down()));
    let r = g.before("c1", &bash(ws.path(), "git filter-branch"));
    assert_eq!(
        (r.verdict, r.source),
        (VerdictKind::Deny, Source::BuiltIn(0))
    );
    assert_eq!(tags(&sink), ["started", "unavailable", "verdict"]);
}

#[test]
fn observe_mode_always_proceeds_and_records_the_would_verdict() {
    let ws = tempfile::tempdir().unwrap();
    for (cmd, want, word) in [
        (
            "git filter-branch",
            VerdictKind::Deny,
            Some("would block · built-in rule 1: destructive shell"),
        ),
        (
            "rm -rf build",
            VerdictKind::Ask,
            Some("would ask · built-in rule 2"),
        ),
        // No rule matched: an explicit `recorded` allow, never `would allow`.
        ("ls", VerdictKind::Allow, Some("recorded · default")),
    ] {
        let (g, sink) = gate(Mode::Observe, ws.path());
        let r = g.before("c1", &bash(ws.path(), cmd));
        assert_eq!(r.verdict, want, "{cmd}");
        assert_eq!(r.effect, Effect::Proceed);
        assert!(!r.enforced);
        assert_eq!(verdict_rule(&sink).as_deref(), word);
        assert!(!tags(&sink).contains(&"ask"));
    }
}

#[test]
fn enforce_deny_refuses_naming_source_and_reason() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let r = g.before("c1", &bash(ws.path(), "git filter-branch"));
    assert!(r.enforced);
    assert_eq!(
        r.effect,
        Effect::Refuse {
            text: "blocked by built-in rule 1: destructive shell".into()
        }
    );
    assert_eq!(
        verdict_rule(&sink).as_deref(),
        Some("built-in rule 1: destructive shell")
    );
}

#[test]
fn a_remote_answer_records_where_it_came_from_and_stays_one_time() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    g.before("call-r", &bash(ws.path(), "rm -rf build"));
    let r = g
        .resolve_ask_with(
            "call-r",
            AskAnswer::Allow,
            Some(govrun_core::remote::REMOTE_NTFY_REASON.to_string()),
        )
        .unwrap();
    assert_eq!(r.effect, Effect::Proceed);
    let kinds = sink.kinds();
    assert!(kinds.iter().any(|k| matches!(
        k,
        EventKind::AskResolved { ask_id, via: Some(v), .. } if ask_id == "call-r" && v == "remote:ntfy"
    )));
    // One-time: the next identical call asks again.
    let again = g.before("call-r2", &bash(ws.path(), "rm -rf build"));
    assert!(matches!(again.effect, Effect::Pause { .. }));
}

#[test]
fn enforce_ask_pauses_then_resolves() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let r = g.before("call-7", &bash(ws.path(), "rm -rf build"));
    assert_eq!(
        r.effect,
        Effect::Pause {
            ask_id: "call-7".into()
        }
    );
    let r = g.resolve_ask("call-7", AskAnswer::Allow).unwrap();
    assert_eq!(r.effect, Effect::Proceed);
    assert_eq!(r.source, Source::User);
    assert_eq!(
        tags(&sink),
        ["started", "verdict", "ask", "ask_resolved", "verdict"]
    );
    let kinds = sink.kinds();
    assert!(
        matches!(&kinds[3], EventKind::AskResolved { ask_id, answer, .. } if ask_id == "call-7" && answer == "allow")
    );
    assert!(
        matches!(&kinds[4], EventKind::Verdict { verdict: VerdictKind::Allow, rule: Some(r), .. } if r == "user")
    );

    let r = g.before("call-8", &bash(ws.path(), "rm -rf build"));
    assert!(matches!(r.effect, Effect::Pause { .. }));
    assert!(matches!(
        g.resolve_ask("call-8", AskAnswer::Deny).unwrap().effect,
        Effect::Refuse { .. }
    ));
    // An answered ask cannot be answered twice; a stale answer is flagged.
    let again = g.resolve_ask("call-8", AskAnswer::Allow);
    assert_eq!(again, Err(GateError::StaleAsk("call-8".into())));
    assert_eq!(
        g.resolve_ask("nope", AskAnswer::Allow),
        Err(GateError::StaleAsk("nope".into()))
    );
    let stale = sink
        .kinds()
        .iter()
        .filter(|k| matches!(k, EventKind::Flag { rule, severity: govrun_core::Severity::Low, .. } if rule == "stale_ask"))
        .count();
    assert_eq!(stale, 2);
}

#[test]
fn the_started_row_carries_the_subject_it_was_given() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, ws.path());
    g.before_with_subject("c1", &bash(ws.path(), "ls -la"), "bash · ls -la");
    g.before("c2", &bash(ws.path(), "ls"));
    let subjects: Vec<String> = sink
        .kinds()
        .iter()
        .filter_map(|k| match k {
            EventKind::ToolCallStarted { subject, .. } => Some(subject.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(subjects, ["bash · ls -la", ""]);
    // The summary is still the intent's shape; the subject names the command.
    let summaries: Vec<String> = sink
        .kinds()
        .iter()
        .filter_map(|k| match k {
            EventKind::ToolCallStarted { summary, .. } => Some(summary.clone()),
            _ => None,
        })
        .collect();
    assert!(summaries[0].starts_with("bash · "), "{summaries:?}");
    // On the wire the empty subject is left out; the given one is there.
    let lines: Vec<String> = sink
        .events()
        .iter()
        .map(|e| serde_json::to_string(e).unwrap())
        .collect();
    assert!(
        lines[0].contains(r#""subject":"bash · ls -la""#),
        "{}",
        lines[0]
    );
    assert!(!lines[2].contains("subject"), "{}", lines[2]);
}

#[test]
fn an_ask_cut_by_a_stop_closes_as_not_run_with_the_reason_interrupted() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let r = g.before_with_subject(
        "call-9",
        &bash(ws.path(), "rm -rf build"),
        "bash · rm -rf build",
    );
    assert!(matches!(r.effect, Effect::Pause { .. }));
    let r = g.resolve_ask_interrupted("call-9").unwrap();
    assert_eq!(r.verdict, VerdictKind::Deny);
    assert_eq!(r.source, Source::Default);
    assert_eq!(r.reason.as_deref(), Some(govrun_core::INTERRUPTED_REASON));
    assert!(r.enforced);
    assert!(matches!(r.effect, Effect::Refuse { .. }));
    assert_eq!(
        tags(&sink),
        ["started", "verdict", "ask", "ask_resolved", "verdict"]
    );
    let kinds = sink.kinds();
    assert!(
        matches!(&kinds[3], EventKind::AskResolved { ask_id, answer, .. } if ask_id == "call-9" && answer == "interrupted")
    );
    assert!(matches!(
        &kinds[4],
        EventKind::Verdict {
            verdict: VerdictKind::Deny,
            rule: None,
            reason: Some(r),
            ..
        } if r == "interrupted"
    ));
    let line = serde_json::to_string(&sink.events()[4]).unwrap();
    assert!(
        line.contains(r#""verdict":"deny","rule":null,"reason":"interrupted""#),
        "{line}"
    );
    // Folded, the call reads `not run`, and nothing counts as a block.
    let calls = govrun_core::calls(&sink.events());
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].word, govrun_core::NOT_RUN);
    assert!(calls[0].finished);
    // Closed once: a second close is stale, like a second answer.
    assert_eq!(
        g.resolve_ask_interrupted("call-9"),
        Err(GateError::StaleAsk("call-9".into()))
    );
}

#[test]
fn an_interrupted_row_carries_the_turn_and_the_tokens_sent() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, ws.path());
    g.interrupted(2, 744);
    g.task_finished(FinishReason::StoppedByYou, 0.0, 0, 0);
    let kinds = sink.kinds();
    assert!(matches!(
        &kinds[0],
        EventKind::Interrupted {
            turn: 2,
            tokens_sent_estimate: 744
        }
    ));
    assert!(matches!(
        &kinds[1],
        EventKind::TaskFinished {
            reason: Some(FinishReason::StoppedByYou),
            ..
        }
    ));
    let line = serde_json::to_string(&sink.events()[0]).unwrap();
    assert!(
        line.contains(r#""type":"interrupted","turn":2,"tokens_sent_estimate":744"#),
        "{line}"
    );
}

struct PeekSink(Arc<VecSink>);
impl GateHooks for PeekSink {
    fn before(&self, _: &Intent) -> Option<Decision> {
        assert!(matches!(
            self.0.kinds().last(),
            Some(EventKind::ToolCallStarted { .. })
        ));
        None
    }
}

#[test]
fn tool_call_started_is_written_before_the_decision() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, ws.path());
    let g = g.with_hooks(Box::new(PeekSink(sink.clone())));
    // A matched rule (ask on delete), so a verdict follows the start.
    g.before("c1", &bash(ws.path(), "rm -rf build"));
    assert_eq!(tags(&sink), ["started", "verdict"]);
}

#[test]
fn event_sequence_per_call() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();

    let (g, sink) = gate(Mode::Observe, ws.path());
    let i = bash(ws.path(), "ls");
    g.before("c1", &i);
    assert!(g.after("c1", &i, &outcome("a b"), Some(0)).is_empty());
    // Observed, no rule matched: an explicit `recorded` verdict row.
    assert_eq!(tags(&sink), ["started", "verdict", "call"]);

    let (g, sink) = gate(Mode::Observe, ws.path());
    let path = ws.path().join("src/lib.rs");
    let i = change(ToolKind::Edit, path.clone());
    g.before("c2", &i);
    g.after(
        "c2",
        &i,
        &touched("edit src/lib.rs (1 replacement, -2 +5 lines)", path),
        None,
    );
    assert_eq!(tags(&sink), ["started", "verdict", "call", "changeset"]);
    let files = sink.kinds().into_iter().find_map(|k| match k {
        EventKind::ChangeSet { files } => Some(files),
        _ => None,
    });
    let f = &files.unwrap()[0];
    assert_eq!((f.added, f.removed, f.protected), (5, 2, false));

    let (g, sink) = gate(Mode::Observe, ws.path());
    let i = fetch("http://docs.rs:8080/x", "docs.rs");
    g.before("c3", &i);
    g.after("c3", &i, &outcome("ok"), None);
    assert_eq!(
        tags(&sink),
        ["started", "verdict", "call", "network", "flag"]
    );
    assert!(
        sink.kinds()
            .iter()
            .any(|k| matches!(k, EventKind::NetworkDestination { port: 8080, .. }))
    );
}

#[test]
fn bash_command_is_recorded_and_truncated() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, ws.path());
    let i = bash(ws.path(), "echo hi");
    let long = "x".repeat(600);
    g.after_with_command("c1", &i, &outcome(""), Some(0), Some(&long));
    let cmd = sink.kinds().into_iter().find_map(|k| match k {
        EventKind::ToolCall { command, .. } => command,
        _ => None,
    });
    assert_eq!(cmd.unwrap().len(), 512);
}

#[test]
fn protected_paths_are_marked_in_the_changeset() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, ws.path());
    let path = ws.path().join("Cargo.lock");
    let i = change(ToolKind::Write, path.clone());
    g.after(
        "c1",
        &i,
        &touched("wrote Cargo.lock (3 lines, 20 bytes), created", path),
        None,
    );
    let protected = sink.kinds().into_iter().find_map(|k| match k {
        EventKind::ChangeSet { files } => Some(files[0].protected),
        _ => None,
    });
    assert_eq!(protected, Some(true));
}

#[test]
fn flags_never_change_the_effect_in_enforce_mode() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate(Mode::Enforce, ws.path());
    let i = bash(ws.path(), "cat .env");
    let before = g.before("c1", &i);
    let mut o = outcome("TOKEN=<redacted>");
    o.redactions = 2;
    let flags = g.after("c1", &i, &o, Some(0));
    assert_eq!(flags.len(), 1);
    // The next call is decided exactly as before; flags carry no verdict.
    assert_eq!(g.before("c2", &i), before);
    assert_eq!(before.effect, Effect::Proceed);
}

#[test]
fn harness_audit_rows() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    g.task_started("claude-sonnet", "/work", 42);
    g.guide_applied("AGENTS.md", 300);
    g.sensor_ran("cargo fmt", 1, true, "1 file formatted");
    g.task_finished(FinishReason::Completed, 0.5, 2, 1);
    assert_eq!(
        tags(&sink),
        ["task_started", "guide", "sensor", "task_finished"]
    );
    let kinds = sink.kinds();
    assert!(
        matches!(&kinds[0], EventKind::TaskStarted { engine, enforced: Some(true), pid: Some(42), .. } if *engine == native_engine())
    );
    assert!(matches!(
        &kinds[3],
        EventKind::TaskFinished {
            reason: Some(FinishReason::Completed),
            ..
        }
    ));
    assert_eq!(Mode::resolve(false, &Policy::default()), Mode::Observe);
    assert_eq!(Mode::resolve(true, &Policy::default()), Mode::Enforce);
}

#[test]
fn local_audit_sink_writes_to_a_temp_dir() {
    let dir = tempfile::tempdir().unwrap();
    let audit = govrun_audit::LocalAudit::open(dir.path()).unwrap();
    let task = Uuid::new_v4();
    let g = Gate::new(
        Policy::default(),
        Mode::Observe,
        dir.path(),
        task,
        Box::new(audit),
    );
    g.before("c1", &bash(dir.path(), "ls"));
    let back = govrun_audit::LocalAudit::open(dir.path())
        .unwrap()
        .read_task(task)
        .unwrap();
    // The start, then the explicit `recorded` verdict of an observed call.
    assert_eq!(back.len(), 2);
    assert!(matches!(
        &back[1].kind,
        EventKind::Verdict { verdict: VerdictKind::Allow, rule: Some(r), .. }
            if r == govrun_core::RECORDED_RULE
    ));
}

/// Tool name, verdict and rule of every `Verdict` row, in order.
fn verdict_rows(events: &[govrun_core::Event]) -> Vec<(String, VerdictKind, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Verdict {
                tool,
                verdict,
                rule,
                ..
            } => Some((tool.clone(), *verdict, rule.clone())),
            _ => None,
        })
        .collect()
}

/// Runs `cmds` through a gate writing a real audit file, returning the
/// events read back from disk.
fn audited_session(mode: Mode, cmds: &[&str]) -> Vec<govrun_core::Event> {
    let dir = tempfile::tempdir().unwrap();
    let task = Uuid::new_v4();
    let audit = govrun_audit::LocalAudit::open(dir.path()).unwrap();
    let g = Gate::new(Policy::default(), mode, dir.path(), task, Box::new(audit));
    for (n, cmd) in cmds.iter().enumerate() {
        let id = format!("c{n}");
        let i = bash(dir.path(), cmd);
        if g.before(&id, &i).effect == Effect::Proceed {
            g.after(&id, &i, &outcome("ok"), Some(0));
        }
    }
    govrun_audit::LocalAudit::open(dir.path())
        .unwrap()
        .read_task(task)
        .unwrap()
}

#[test]
fn an_observed_sessions_audit_holds_one_verdict_per_call() {
    let cmds = ["ls", "cat README.md", "git filter-branch", "rm -rf build"];
    let back = audited_session(Mode::Observe, &cmds);
    let starts = back
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ToolCallStarted { .. }))
        .count();
    let rows = verdict_rows(&back);
    assert_eq!((starts, rows.len()), (4, 4), "{rows:?}");
    let recorded = Some(govrun_core::RECORDED_RULE.to_string());
    assert_eq!(
        rows[0],
        ("bash".into(), VerdictKind::Allow, recorded.clone())
    );
    assert_eq!(rows[1], ("bash".into(), VerdictKind::Allow, recorded));
    assert_eq!(rows[2].1, VerdictKind::Deny);
    assert_eq!(rows[3].1, VerdictKind::Ask);
    // Each call folds to one decided row; none reads `no verdict`.
    let words: Vec<&str> = govrun_core::calls(&back).iter().map(|c| c.word).collect();
    assert_eq!(words, ["recorded", "recorded", "block", "ask"]);
    // The JSON line says it in words an auditor reads.
    let line = serde_json::to_string(&back[1]).unwrap();
    assert!(
        line.contains(
            r#""type":"verdict","tool":"bash","verdict":"allow","rule":"recorded · default""#
        ),
        "{line}"
    );
}

#[test]
fn an_enforced_sessions_allow_is_explicit() {
    let back = audited_session(Mode::Enforce, &["ls", "cat README.md", "git filter-branch"]);
    let rows = verdict_rows(&back);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(
        rows[0],
        ("bash".into(), VerdictKind::Allow, Some("default".into()))
    );
    assert_eq!(
        rows[1],
        ("bash".into(), VerdictKind::Allow, Some("default".into()))
    );
    assert_eq!(rows[2].1, VerdictKind::Deny);
    let words: Vec<&str> = govrun_core::calls(&back).iter().map(|c| c.word).collect();
    assert_eq!(words, ["allow", "allow", "block"]);
}

/// A sink whose writes always fail.
struct BrokenSink;
impl AuditSink for BrokenSink {
    fn append(&self, _: &govrun_core::Event) -> std::io::Result<()> {
        Err(std::io::Error::other("disk full"))
    }
}

#[test]
fn a_failing_audit_refuses_in_enforce_and_degrades_in_observe() {
    let ws = tempfile::tempdir().unwrap();
    let i = bash(ws.path(), "ls");

    let g = Gate::new(
        Policy::default(),
        Mode::Enforce,
        ws.path(),
        Uuid::new_v4(),
        Box::new(BrokenSink),
    );
    let r = g.before("c1", &i);
    assert_eq!(r.source, Source::Default);
    assert!(
        refused_text(&r).starts_with(&format!(
            "{AUDIT_NOT_WRITABLE} (disk full) · `govrun doctor`"
        )),
        "{r:?}"
    );
    assert!(g.audit_degraded());

    let g = Gate::new(
        Policy::default(),
        Mode::Observe,
        ws.path(),
        Uuid::new_v4(),
        Box::new(BrokenSink),
    );
    assert!(!g.audit_degraded());
    let r = g.before("c1", &i);
    assert_eq!(r.effect, Effect::Proceed);
    assert!(g.audit_degraded());
}

#[test]
fn paths_outside_the_workspace_match_single_slash_globs() {
    let ws = tempfile::tempdir().unwrap();
    let policy = Policy::parse(
        "[tiers]\nrules = [{ match = { tool = \"read\", path = \"/etc/**\" }, verdict = \"deny\" }]\n",
    )
    .unwrap();
    let sink = Arc::new(VecSink::default());
    let g = Gate::new(
        policy,
        Mode::Enforce,
        ws.path(),
        Uuid::new_v4(),
        Box::new(sink),
    );
    let r = g.before("c1", &common::read("/etc/hosts".into()));
    assert_eq!(r.source, Source::Local(0));
    let r = g.before("c2", &common::read(ws.path().join("etc/hosts")));
    assert_eq!(r.source, Source::Default);
}

#[test]
fn file_counter_keys_are_normalised() {
    use govrun_govern::normalize;
    assert_eq!(
        normalize("/w/./a/../b.rs".as_ref()),
        std::path::PathBuf::from("/w/b.rs")
    );
    assert_eq!(normalize("./a".as_ref()), normalize("a".as_ref()));
}

/// Runs the real edit and write tools so a change to their summary format
/// breaks this test rather than silently zeroing the line counts.
#[tokio::test]
async fn line_delta_reads_the_real_tool_summaries() {
    use govrun_govern::line_delta;
    use govrun_tools::{Fence, Limits, ToolCall, Toolbox};
    let ws = tempfile::tempdir().unwrap();
    let fence = Fence::new(ws.path()).unwrap();
    let spill = Arc::new(govrun_context::MemSpill::default());
    let tb = Toolbox::new(Limits::default(), fence, spill);
    let call = |name: &str, input: serde_json::Value| ToolCall {
        id: format!("call-{name}"),
        name: name.to_string(),
        input,
    };
    let w = tb
        .run(&call(
            "write",
            serde_json::json!({"path": "a.txt", "content": "one\ntwo\nthree\n"}),
        ))
        .await
        .unwrap();
    assert_eq!(
        line_delta(&w.summary),
        (3, 0),
        "write summary format changed: {}",
        w.summary
    );
    let e = tb
        .run(&call(
            "edit",
            serde_json::json!({"path": "a.txt", "old": "two\nthree", "new": "2\n3\n4\n5"}),
        ))
        .await
        .unwrap();
    assert_eq!(
        line_delta(&e.summary),
        (4, 2),
        "edit summary format changed: {}",
        e.summary
    );
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn workspace_prefix_is_stripped_ignoring_case() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate(Mode::Enforce, ws.path());
    let upper = std::path::PathBuf::from(ws.path().to_string_lossy().to_uppercase());
    let r = g.before("c1", &change(ToolKind::Write, upper.join("Cargo.lock")));
    assert_eq!(r.source, Source::BuiltIn(2));
}

#[test]
fn strip_prefix_fs_is_exact_where_the_filesystem_is() {
    use govrun_govern::strip_prefix_fs;
    let got = strip_prefix_fs("/w/src/a.rs".as_ref(), "/w".as_ref());
    assert_eq!(got, Some(std::path::PathBuf::from("src/a.rs")));
    assert_eq!(strip_prefix_fs("/x/a".as_ref(), "/w".as_ref()), None);
    let folded = strip_prefix_fs("/W/a".as_ref(), "/w".as_ref());
    assert_eq!(folded.is_some(), cfg!(any(windows, target_os = "macos")));
}

#[test]
fn model_call_row_carries_tokens_cost_and_sources() {
    let dir = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, dir.path());
    let usage = govrun_provider::Usage {
        input: 100,
        output: 20,
        cache_read: 50,
        cache_write: 10,
    };
    let cost = govrun_provider::Cost {
        input: 1_000,
        output: 500,
        cache_read: 0,
        cache_write: 0,
    };
    g.model_call(
        "anthropic",
        "m",
        usage,
        cost,
        42,
        vec!["src/a.rs".into()],
        None,
    );
    match sink.kinds().pop().unwrap() {
        EventKind::ModelCall {
            input_tokens,
            output_tokens,
            cost_usd,
            latency_ms,
            context_files,
            ..
        } => {
            assert_eq!((input_tokens, output_tokens, latency_ms), (160, 20, 42));
            assert!((cost_usd - 0.0015).abs() < 1e-12);
            assert_eq!(context_files, ["src/a.rs"]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn subagent_spawned_is_written_through_the_gate_with_its_task_id() {
    let dir = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, dir.path());
    let child = Uuid::new_v4();
    g.record_subagent_spawned(child, "m");
    let events = sink.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].task_id, g.task_id());
    assert!(matches!(
        events[0].kind,
        EventKind::SubagentSpawned { child_task_id, .. } if child_task_id == child
    ));
}

#[test]
fn a_session_setting_for_an_mcp_server_with_a_dot_in_its_name_applies() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _sink) = gate(Mode::Enforce, ws.path());
    let call = |server: &str| Intent {
        kind: ToolKind::Mcp,
        paths: vec![],
        writes: false,
        network: None,
        shape: None,
        summary: format!("{server}.query"),
    };
    g.set_session_permission("mcp:a.b", Some(VerdictKind::Deny));
    let d = g.before("c1", &call("a.b"));
    assert_eq!(d.verdict, VerdictKind::Deny, "{d:?}");
    assert_eq!(d.reason.as_deref(), Some("/permissions mcp:a.b deny"));
    // Another server is untouched (an MCP tool with no rule asks).
    let d = g.before("c2", &call("a"));
    assert_eq!(d.verdict, VerdictKind::Ask, "{d:?}");
}

#[test]
fn a_pending_ask_says_what_raised_it_until_answered() {
    use govrun_govern::{AskInfo, AskOrigin};
    let ws = tempfile::tempdir().unwrap();
    let (g, _sink) = gate(Mode::Enforce, ws.path());
    let d = g.before("c1", &bash(ws.path(), "rm notes.txt"));
    assert_eq!(d.verdict, VerdictKind::Ask, "{d:?}");
    assert_eq!(
        g.ask_info("c1"),
        Some(AskInfo {
            // A built-in shape rule's ask carries the call's shapes.
            origin: AskOrigin::BuiltIn(
                1,
                Box::new(g.rules()[1].when.clone()),
                vec![govrun_tools::ShapeClass::Delete]
            ),
            key: "bash".into(),
            target: String::new()
        })
    );
    let mcp = Intent {
        kind: ToolKind::Mcp,
        paths: vec![],
        writes: false,
        network: None,
        shape: None,
        summary: "docs.query".into(),
    };
    g.before("c2", &mcp);
    assert_eq!(
        g.ask_info("c2"),
        Some(AskInfo {
            origin: AskOrigin::NoRule,
            key: "mcp:docs".into(),
            target: String::new()
        })
    );
    g.resolve_ask("c1", AskAnswer::Allow).unwrap();
    assert_eq!(g.ask_info("c1"), None);
    // `s` on the MCP ask: the session setting, and the next call of that
    // server runs without an ask.
    g.resolve_ask("c2", AskAnswer::Allow).unwrap();
    g.set_session_permission("mcp:docs", Some(VerdictKind::Allow));
    let d = g.before("c3", &mcp);
    assert_eq!(d.effect, Effect::Proceed, "{d:?}");
}

#[test]
fn adopted_rules_allow_what_the_ask_rule_asked_and_a_deny_still_stands() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let mut rules = g.rules();
    let mut allow = rules[1].clone();
    allow.verdict = VerdictKind::Allow;
    rules.insert(1, allow);
    g.adopt_rules(rules);
    let d = g.before("c1", &bash(ws.path(), "rm notes.txt"));
    assert_eq!(d.effect, Effect::Proceed, "{d:?}");
    assert_eq!(d.source, Source::Local(1));
    let d = g.before("c2", &bash(ws.path(), "git filter-branch"));
    assert_eq!(d.verdict, VerdictKind::Deny, "{d:?}");
    g.record_project_permission("bash", ".govrun/policy.toml", "before rule 2", "{ r }");
    assert!(sink.kinds().iter().any(|k| matches!(
        k,
        EventKind::Flag { rule, what, .. }
            if rule == "permission"
                && what == "user · project · bash · allow · .govrun/policy.toml · before rule 2 · { r }"
    )));
}

/// The audit of a folder under a file: every append fails, and the
/// folder cannot be made again.
fn unwritable_audit(ws: &std::path::Path) -> govrun_audit::LocalAudit {
    std::fs::write(ws.join("no-such-folder"), "a file").unwrap();
    govrun_audit::LocalAudit::existing(ws.join("no-such-folder").join("audit"))
}

fn refused_text(d: &govrun_govern::GateDecision) -> String {
    match &d.effect {
        Effect::Refuse { text } => text.clone(),
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn an_unwritable_audit_shows_rows_missing_and_enforce_refuses_every_call() {
    let ws = tempfile::tempdir().unwrap();
    let audit = unwritable_audit(ws.path());
    let i = bash(ws.path(), "ls");
    let g = Gate::new(
        Policy::default(),
        Mode::Enforce,
        ws.path(),
        Uuid::new_v4(),
        Box::new(audit.clone()),
    );
    let first = g.before("c1", &i);
    assert!(refused_text(&first).starts_with(AUDIT_NOT_WRITABLE));
    let second = g.before("c2", &i);
    let text = refused_text(&second);
    assert!(
        text.starts_with("audit is not writable: nothing is run until it is"),
        "{text}"
    );
    // It says where, and what to do.
    assert!(text.contains(&audit.dir().display().to_string()), "{text}");
    assert!(text.contains("govrun doctor"), "{text}");
    assert!(text.contains("GOVRUN_AUDIT_DIR"), "{text}");
    // The pane and the receipt read the same count through the audit.
    assert_eq!(g.audit_missing(), 2);
    assert_eq!(
        audit.health().indicator().as_deref(),
        Some("audit write failed: 2 rows missing")
    );
    // Once the folder takes a row again, calls run, and the count stays.
    std::fs::remove_file(ws.path().join("no-such-folder")).unwrap();
    let third = g.before("c3", &i);
    assert_eq!(third.effect, Effect::Proceed, "{third:?}");
    assert!(!g.audit_degraded());
    assert_eq!(g.audit_missing(), 2);
}

#[test]
fn an_unwritable_audit_in_observe_runs_and_counts_what_is_missing() {
    let ws = tempfile::tempdir().unwrap();
    let audit = unwritable_audit(ws.path());
    let i = bash(ws.path(), "ls");
    let g = Gate::new(
        Policy::default(),
        Mode::Observe,
        ws.path(),
        Uuid::new_v4(),
        Box::new(audit.clone()),
    );
    assert_eq!(g.before("c1", &i).effect, Effect::Proceed);
    g.after("c1", &i, &outcome("a b"), Some(0));
    assert_eq!(g.before("c2", &i).effect, Effect::Proceed);
    assert!(g.audit_degraded());
    let missing = g.audit_missing();
    assert!(missing >= 4, "{missing}");
    assert_eq!(
        audit.health().indicator(),
        Some(format!("audit write failed: {missing} rows missing"))
    );
}

/// A sink that fails the writes it is told to, then works.
#[derive(Default)]
struct FlakySink {
    fail_next: std::sync::atomic::AtomicUsize,
    attempts: std::sync::atomic::AtomicUsize,
    /// A failing write takes this long first (a lock wait).
    slow_ms: std::sync::atomic::AtomicU64,
    rows: std::sync::Mutex<Vec<govrun_core::Event>>,
}

impl AuditSink for FlakySink {
    fn append(&self, e: &govrun_core::Event) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let left = self.fail_next.load(Ordering::SeqCst);
        if left > 0 {
            self.fail_next.store(left - 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(
                self.slow_ms.load(Ordering::SeqCst),
            ));
            return Err(std::io::Error::other("busy"));
        }
        self.rows.lock().unwrap().push(e.clone());
        Ok(())
    }
}

#[test]
fn a_failed_after_row_is_retried_once_then_counted() {
    use std::sync::atomic::Ordering;
    let ws = tempfile::tempdir().unwrap();
    let sink = Arc::new(FlakySink::default());
    let i = bash(ws.path(), "ls");
    let g = Gate::new(
        Policy::default(),
        Mode::Enforce,
        ws.path(),
        Uuid::new_v4(),
        Box::new(sink.clone()),
    );
    assert_eq!(g.before("c1", &i).effect, Effect::Proceed);
    // One failure: the retry lands it.
    sink.fail_next.store(1, Ordering::SeqCst);
    g.after("c1", &i, &outcome("a b"), Some(0));
    assert_eq!(g.audit_missing(), 0);
    assert!(!g.audit_degraded());
    assert!(
        sink.rows
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::ToolCall { .. }))
    );
    // Two failures: the row is missing and the audit degraded.
    assert_eq!(g.before("c2", &i).effect, Effect::Proceed);
    sink.fail_next.store(2, Ordering::SeqCst);
    g.after("c2", &i, &outcome("a b"), Some(0));
    assert_eq!(g.audit_missing(), 1);
    assert!(g.audit_degraded());
}

#[test]
fn a_slow_failure_is_not_retried_past_the_retry_budget() {
    use std::sync::atomic::Ordering;
    let ws = tempfile::tempdir().unwrap();
    let sink = Arc::new(FlakySink::default());
    let i = bash(ws.path(), "ls");
    let g = Gate::new(
        Policy::default(),
        Mode::Observe,
        ws.path(),
        Uuid::new_v4(),
        Box::new(sink.clone()),
    );
    sink.slow_ms.store(2100, Ordering::SeqCst);
    sink.fail_next.store(1, Ordering::SeqCst);
    let began = std::time::Instant::now();
    g.after("c1", &i, &outcome("a b"), Some(0));
    // No second try after a 2 s wait: the row is missing, not late (a
    // retry would have written it). The bound only guards against a hang.
    assert!(began.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(g.audit_missing(), 1);
}

/// A gate on `<ws>/.govrun/policy.toml` holding `rules`, the app answering
/// `bash` with `effect`.
fn gate_on_policy(
    mode: Mode,
    ws: &std::path::Path,
    rules: &str,
    app_body: &'static str,
) -> (Gate, Arc<VecSink>) {
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    std::fs::write(
        ws.join(".govrun/policy.toml"),
        format!("[tiers]\nrules = [{rules}]\n"),
    )
    .unwrap();
    let sink = Arc::new(VecSink::default());
    let g = Gate::new(
        Policy::load(ws).unwrap(),
        mode,
        ws,
        Uuid::new_v4(),
        Box::new(sink.clone()),
    )
    .with_app(Some(app_serving(app_body)));
    (g, sink)
}

const APP_ALLOW: &str =
    r#"{"synced":[{"tool_id":"bash","effect":"allow","reason":"app ok"}],"total":1}"#;
const APP_ASK: &str =
    r#"{"synced":[{"tool_id":"bash","effect":"prompt","reason":"app asks"}],"total":1}"#;
const APP_DENY: &str =
    r#"{"synced":[{"tool_id":"bash","effect":"deny","reason":"app says no"}],"total":1}"#;
const BASH_ALLOW: &str = r#"{ match = { tool = "bash" }, verdict = "allow", reason = "bash ok" }"#;
const BASH_ASK: &str = r#"{ match = { tool = "bash" }, verdict = "ask", reason = "bash asks" }"#;

#[test]
fn app_allow_beats_a_local_ask() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate_on_policy(Mode::Enforce, ws.path(), BASH_ASK, APP_ALLOW);
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!((r.verdict, r.source), (VerdictKind::Allow, Source::App));
    assert_eq!(r.effect, Effect::Proceed);
    assert_eq!(
        r.reason.as_deref(),
        Some("app ok · policy rule 1 would ask")
    );
    assert_eq!(
        verdict_rule(&sink).as_deref(),
        Some("app: app ok · policy rule 1 would ask")
    );
}

#[test]
fn app_deny_beats_a_local_allow() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate_on_policy(Mode::Enforce, ws.path(), BASH_ALLOW, APP_DENY);
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!((r.verdict, r.source), (VerdictKind::Deny, Source::App));
    assert!(matches!(r.effect, Effect::Refuse { .. }), "{r:?}");
    assert_eq!(
        r.reason.as_deref(),
        Some("app says no · policy rule 1 would allow")
    );
}

#[test]
fn app_ask_beats_a_local_allow() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate_on_policy(Mode::Enforce, ws.path(), BASH_ALLOW, APP_ASK);
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!((r.verdict, r.source), (VerdictKind::Ask, Source::App));
    assert!(matches!(r.effect, Effect::Pause { .. }), "{r:?}");
    assert_eq!(
        r.reason.as_deref(),
        Some("app asks · policy rule 1 would allow")
    );
}

#[test]
fn a_local_deny_over_an_app_allow_in_observe_mode_proceeds_and_records_would_block() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, ws.path());
    let g = g.with_app(Some(app_serving(APP_ALLOW)));
    let r = g.before("c1", &bash(ws.path(), "git filter-branch"));
    assert_eq!(
        (r.verdict, r.source),
        (VerdictKind::Deny, Source::BuiltIn(0))
    );
    assert_eq!(r.effect, Effect::Proceed);
    let rule = verdict_rule(&sink).unwrap();
    assert!(rule.starts_with("would block · built-in rule 1"), "{rule}");
    assert!(rule.contains("app would allow"), "{rule}");
}

#[test]
fn a_deny_adopted_this_session_beats_an_app_allow() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate_on_policy(Mode::Enforce, ws.path(), BASH_ALLOW, APP_ALLOW);
    let mut rules = g.rules();
    let mut deny = rules[0].clone();
    deny.verdict = VerdictKind::Deny;
    deny.reason = None;
    rules.insert(0, deny);
    g.adopt_rules(rules);
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!((r.verdict, r.source), (VerdictKind::Deny, Source::Local(0)));
    assert!(matches!(r.effect, Effect::Refuse { .. }), "{r:?}");
    // A rule with no reason: the note alone.
    assert_eq!(r.reason.as_deref(), Some("app would allow"));
    assert_eq!(
        verdict_rule(&sink).as_deref(),
        Some("policy rule 1: app would allow")
    );
}

#[test]
fn an_app_verdict_that_agrees_with_the_rule_carries_no_note() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate_on_policy(Mode::Enforce, ws.path(), BASH_ALLOW, APP_ALLOW);
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!((r.verdict, r.source), (VerdictKind::Allow, Source::App));
    assert_eq!(r.reason.as_deref(), Some("app ok"));

    let (g, _) = gate(Mode::Enforce, ws.path());
    let g = g.with_app(Some(app_serving(APP_DENY)));
    let r = g.before("c2", &bash(ws.path(), "git filter-branch"));
    assert_eq!(
        (r.verdict, r.source),
        (VerdictKind::Deny, Source::BuiltIn(0))
    );
    assert_eq!(r.reason.as_deref(), Some("destructive shell"));
}

#[test]
fn an_mcp_call_a_local_rule_denies_stays_denied_over_an_app_allow() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate_on_policy(
        Mode::Enforce,
        ws.path(),
        r#"{ match = { server = "docs" }, verdict = "deny", reason = "no docs" }"#,
        r#"{"synced":[{"tool_id":"*","effect":"allow","reason":"app ok"}],"total":1}"#,
    );
    let mcp = Intent {
        kind: ToolKind::Mcp,
        paths: vec![],
        writes: false,
        network: None,
        shape: None,
        summary: "docs.query".into(),
    };
    let r = g.before("c1", &mcp);
    assert_eq!((r.verdict, r.source), (VerdictKind::Deny, Source::Local(0)));
    assert_eq!(r.reason.as_deref(), Some("no docs · app would allow"));
}

#[test]
fn a_session_allow_does_not_loosen_a_local_deny_over_an_app_allow() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _) = gate(Mode::Enforce, ws.path());
    let g = g.with_app(Some(app_serving(APP_ALLOW)));
    g.set_session_permission("bash", Some(VerdictKind::Allow));
    let r = g.before("c1", &bash(ws.path(), "git filter-branch"));
    assert_eq!(
        (r.verdict, r.source),
        (VerdictKind::Deny, Source::BuiltIn(0))
    );
    assert!(matches!(r.effect, Effect::Refuse { .. }), "{r:?}");
}

#[test]
fn a_lost_app_is_recorded_per_call_and_the_switch_is_audited() {
    let ws = tempfile::tempdir().unwrap();
    // Connected to a port nobody answers on; two checks drop it.
    let link = govrun_app::AppLink::with_parts(
        govrun_app::Connection::Connected(app_down()),
        || govrun_app::Connection::NotConnected,
        || true,
        std::time::Duration::from_secs(3600),
    );
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let g = g.with_link(link.clone());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while link.is_connected() {
        assert!(std::time::Instant::now() < until, "never lost");
        link.retry_now();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert!(link.lost());
    g.record_app_link("lost", "http://127.0.0.1:1");
    let r = g.before("c1", &bash(ws.path(), "ls"));
    assert_eq!(r.verdict, VerdictKind::Allow);
    let kinds = sink.kinds();
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::AppLink { state, .. } if state == "lost")),
        "{kinds:?}"
    );
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::VerdictUnavailable { reason, .. }
            if reason == govrun_govern::APP_LOST_REASON)),
        "{kinds:?}"
    );
    link.stop();
}

#[test]
fn the_audit_event_holds_answers_and_numbers_not_the_state() {
    use govrun_provider::decision::jev_parse;
    use govrun_provider::{DecisionRequest, Question, QuestionKind, State};
    let dir = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Observe, dir.path());
    let sentinel = "SENTINEL-state-text-7f3a";
    let req = DecisionRequest {
        model: "jev-latest".into(),
        state: State::Text(format!("rm -rf build # {sentinel}")),
        questions: vec![
            Question {
                id: "risk".into(),
                kind: QuestionKind::Choice {
                    options: vec![
                        ("low".into(), "safe to run".into()),
                        ("high".into(), "needs a person".into()),
                    ],
                },
                instructions: "How risky is this command?".into(),
            },
            Question {
                id: "harm".into(),
                kind: QuestionKind::YesNo,
                instructions: "Could it lose work?".into(),
            },
        ],
    };
    let wire = serde_json::json!({
        "model": "jev-1.13.0",
        "answers": {
            "risk": {"type": "choice", "choice": "low",
                     "probabilities": {"low": 0.94, "high": 0.06}, "confidence": 0.9},
            "harm": {"type": "noul", "noul": 0.12}
        },
        "usage": {"input_tokens": 1000, "output_tokens": 4}
    });
    let p = jev_parse(&req, &wire).unwrap();
    let resp = govrun_provider::DecisionResponse {
        model: "jev-latest".into(),
        served_model: p.model,
        answers: p.answers,
        input_tokens: p.input_tokens,
        output_tokens: p.output_tokens,
        cost_usd: Some(0.000042),
        latency_ms: 31,
    };
    g.decision_call(
        "typesafe systemone",
        vec!["risk".into(), "harm".into()],
        &resp,
        "approval routing",
    );
    let events = sink.events();
    let row = serde_json::to_string(&events.last().unwrap()).unwrap();
    assert!(!row.contains(sentinel), "{row}");
    assert!(!row.contains("rm -rf"), "{row}");
    match &events.last().unwrap().kind {
        EventKind::Decision {
            model,
            route,
            question_ids,
            answers,
            input_tokens,
            cost_unknown,
            latency_ms,
            purpose,
            ..
        } => {
            // The catalog id, never the vendor's reported string.
            assert_eq!(model, "jev-latest");
            assert_eq!(route, "typesafe systemone");
            assert_eq!(question_ids, &["risk", "harm"]);
            assert_eq!(
                (answers[0].kind.as_str(), answers[0].value.as_str()),
                ("choice", "low")
            );
            assert_eq!(answers[0].confidence, Some(0.9));
            assert_eq!(
                (answers[1].kind.as_str(), answers[1].value.as_str()),
                ("yes_no", "0.12")
            );
            assert_eq!(
                (*input_tokens, *cost_unknown, *latency_ms),
                (1000, false, 31)
            );
            assert_eq!(purpose, "approval routing");
        }
        other => panic!("{other:?}"),
    }
    // No usage in the response: zero tokens, zero cost, marked unknown.
    let unknown = govrun_provider::DecisionResponse {
        input_tokens: None,
        output_tokens: None,
        cost_usd: None,
        ..resp
    };
    g.decision_call("typesafe systemone", vec![], &unknown, "test");
    match &sink.events().last().unwrap().kind {
        EventKind::Decision {
            cost_unknown,
            cost_usd,
            ..
        } => assert!(*cost_unknown && *cost_usd == 0.0),
        other => panic!("{other:?}"),
    }
}

/// The destination rows: host, port, initiator and whether only named.
fn destinations(sink: &VecSink) -> Vec<(String, u16, String, govrun_core::DestSource)> {
    sink.kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::NetworkDestination {
                host,
                port,
                initiator,
                source,
            } => Some((host, port, initiator, source)),
            _ => None,
        })
        .collect()
}

/// A gate whose auto-approve answers the floor's new-host ask, so a call
/// to a host not on the list may run.
fn auto_gate(mode: Mode, ws: &std::path::Path) -> (Gate, Arc<VecSink>) {
    let (g, sink) = gate(mode, ws);
    (g.with_auto_approve(true), sink)
}

/// Checks a call and answers its ask yes, if it asked: allowed to run.
fn allow(g: &Gate, call_id: &str, i: &Intent, input: &serde_json::Value) {
    let d = g.before_with_input(call_id, i, "", input);
    if let Effect::Pause { ask_id } = &d.effect {
        g.resolve_ask(ask_id, AskAnswer::Allow).unwrap();
    }
}

fn mcp_call(summary: &str, network: Option<&str>) -> Intent {
    Intent {
        kind: ToolKind::Mcp,
        paths: vec![],
        writes: false,
        network: network.map(str::to_string),
        shape: None,
        summary: summary.to_string(),
    }
}

#[test]
fn a_bash_call_that_ran_records_the_hosts_it_names_and_nothing_else_of_the_url() {
    use govrun_core::DestSource::Named;
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = auto_gate(Mode::Observe, ws.path());
    // A password or token in the URL is refused by the floor (no row at
    // all); a user name, path and query that run are still not recorded.
    let cmd = "curl -s https://deploy@example.com/x?page=abc && ssh build.test uptime";
    let i = bash(ws.path(), cmd);
    allow(&g, "c1", &i, &serde_json::json!({ "command": cmd }));
    g.after_with_command("c1", &i, &outcome("ok"), Some(0), Some(cmd));
    assert_eq!(
        destinations(&sink),
        [
            ("example.com".to_string(), 443, "bash".to_string(), Named),
            ("build.test".to_string(), 22, "bash".to_string(), Named),
        ]
    );
    for e in sink.events() {
        if matches!(e.kind, EventKind::NetworkDestination { .. }) {
            // The recorded destination, not the row's random id and time
            // (a hex id may hold `abc`).
            let row = serde_json::to_string(&e.kind).unwrap();
            for secret in ["deploy", "page", "abc", "/x"] {
                assert!(!row.contains(secret), "{row}");
            }
        }
    }
}

#[test]
fn recording_a_named_host_never_changes_a_bash_decision() {
    let ws = tempfile::tempdir().unwrap();
    for cmd in [
        "curl https://example.com/x",
        "curl http://10.0.0.5/",
        "ssh build.test uptime",
    ] {
        let input = serde_json::json!({ "command": cmd });
        let i = bash(ws.path(), cmd);
        let (a, sink) = gate(Mode::Enforce, ws.path());
        let first = a.before_with_input("c1", &i, "", &input);
        // Allowed (an ask answered yes), so its rows land, then asked again.
        if let Effect::Pause { ask_id } = &first.effect {
            a.resolve_ask(ask_id, AskAnswer::Allow).unwrap();
        }
        a.after_with_command("c1", &i, &outcome("ok"), Some(0), Some(cmd));
        assert!(!destinations(&sink).is_empty(), "{cmd}");
        let again = a.before_with_input("c2", &i, "", &input);
        let (b, _) = gate(Mode::Enforce, ws.path());
        let fresh = b.before_with_input("c1", &i, "", &input);
        assert_eq!(first, fresh, "{cmd}");
        assert_eq!(
            (again.verdict, again.source, again.reason.clone()),
            (first.verdict, first.source, first.reason.clone()),
            "{cmd}"
        );
    }
}

#[test]
fn an_mcp_call_that_ran_records_the_hosts_its_arguments_name() {
    use govrun_core::DestSource::{Connected, Named};
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = auto_gate(Mode::Observe, ws.path());
    let i = mcp_call("web.open", None);
    let input = serde_json::json!({
        // Keys are read in name order.
        // A user name in the URL is refused by the floor for MCP; a path
        // and a query are not recorded.
        "a_url": "https://example.com/x?page=abc",
        "notes": ["see http://db.test:5432/ and README.md:4", "http://localhost:9000/"],
    });
    allow(&g, "c1", &i, &input);
    g.after("c1", &i, &outcome("ok"), None);
    assert_eq!(
        destinations(&sink),
        [
            ("example.com".to_string(), 443, "mcp".to_string(), Named),
            ("db.test".to_string(), 5432, "mcp".to_string(), Named),
        ]
    );
    // A remote server's own host is its connected row, not named again.
    let (g, sink) = auto_gate(Mode::Observe, ws.path());
    let i = mcp_call("remote.open", Some("example.com"));
    allow(&g, "c1", &i, &input);
    g.after("c1", &i, &outcome("ok"), None);
    assert_eq!(
        destinations(&sink),
        // Named when allowed, connected once it ran.
        [
            ("db.test".to_string(), 5432, "mcp".to_string(), Named),
            ("example.com".to_string(), 443, "mcp".to_string(), Connected),
        ]
    );
}

#[test]
fn a_refused_call_records_no_named_destination() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    g.set_session_permission("mcp:web", Some(VerdictKind::Deny));
    let i = mcp_call("web.open", None);
    let input = serde_json::json!({ "url": "https://example.com/" });
    let d = g.before_with_input("c1", &i, "", &input);
    assert_eq!(d.verdict, VerdictKind::Deny, "{d:?}");
    // A later call that ran names nothing: the refused call's host stays out.
    let j = mcp_call("web.list", None);
    g.before_with_input("c2", &j, "", &serde_json::json!({}));
    g.after("c2", &j, &outcome("ok"), None);
    assert!(destinations(&sink).is_empty(), "{:?}", destinations(&sink));
}

/// The index of the first event of `kind` matching `f`.
fn first_at(sink: &VecSink, f: impl Fn(&EventKind) -> bool) -> Option<usize> {
    sink.kinds().iter().position(f)
}

#[test]
fn a_named_row_lands_when_the_call_is_allowed_before_it_runs() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = auto_gate(Mode::Observe, ws.path());
    let cmd = "curl https://example.com/x";
    let i = bash(ws.path(), cmd);
    g.before_with_input("c1", &i, "", &serde_json::json!({ "command": cmd }));
    // Allowed: the row is there before the call ran.
    assert_eq!(destinations(&sink).len(), 1, "{:?}", sink.kinds());
    g.after_with_command("c1", &i, &outcome("ok"), Some(0), Some(cmd));
    let dest = first_at(&sink, |k| matches!(k, EventKind::NetworkDestination { .. })).unwrap();
    let call = first_at(&sink, |k| matches!(k, EventKind::ToolCall { .. })).unwrap();
    assert!(dest < call, "{:?}", sink.kinds());
    // Recorded once, not again when it finishes.
    assert_eq!(destinations(&sink).len(), 1);
}

#[test]
fn an_allowed_call_that_errors_keeps_its_row_and_adds_none() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = auto_gate(Mode::Observe, ws.path());
    let cmd = "curl https://example.com/x";
    let i = bash(ws.path(), cmd);
    g.before_with_input("c1", &i, "", &serde_json::json!({ "command": cmd }));
    g.after_with_error("c1", &i, &outcome(""), Some(cmd), "could not start");
    assert_eq!(destinations(&sink).len(), 1, "{:?}", sink.kinds());
}

#[test]
fn a_declined_or_denied_bash_call_records_no_destination() {
    let ws = tempfile::tempdir().unwrap();
    let cmd = "curl https://example.com/x";
    let input = serde_json::json!({ "command": cmd });
    let i = bash(ws.path(), cmd);
    // Asked and declined: none. Asked and allowed: the row lands then.
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let d = g.before_with_input("c1", &i, "", &input);
    let Effect::Pause { ask_id } = d.effect.clone() else {
        panic!("{d:?}")
    };
    assert!(destinations(&sink).is_empty());
    g.resolve_ask(&ask_id, AskAnswer::Deny).unwrap();
    assert!(destinations(&sink).is_empty(), "{:?}", sink.kinds());
    let d = g.before_with_input("c2", &i, "", &input);
    let Effect::Pause { ask_id } = d.effect.clone() else {
        panic!("{d:?}")
    };
    g.resolve_ask(&ask_id, AskAnswer::Allow).unwrap();
    assert_eq!(destinations(&sink).len(), 1, "{:?}", sink.kinds());
    // Denied by a setting (auto-approve answers the floor's new-host ask,
    // so the setting decides): none.
    let (g, sink) = auto_gate(Mode::Enforce, ws.path());
    g.set_session_permission("bash", Some(VerdictKind::Deny));
    let cmd = "ssh build.test ls";
    let d = g.before_with_input(
        "c1",
        &bash(ws.path(), cmd),
        "",
        &serde_json::json!({ "command": cmd }),
    );
    assert!(matches!(d.effect, Effect::Refuse { .. }), "{d:?}");
    assert!(destinations(&sink).is_empty(), "{:?}", sink.kinds());
}

#[test]
fn a_full_set_of_waiting_asks_drops_the_oldest_not_the_rest() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink) = gate(Mode::Enforce, ws.path());
    let mut asks = Vec::new();
    for n in 0..=govrun_govern::NAMED_PENDING_MAX {
        let cmd = format!("curl https://h{n}.test/");
        let d = g.before_with_input(
            &format!("c{n}"),
            &bash(ws.path(), &cmd),
            "",
            &serde_json::json!({ "command": cmd }),
        );
        let Effect::Pause { ask_id } = d.effect else {
            panic!("{d:?}")
        };
        asks.push(ask_id);
    }
    assert_eq!(g.named_pending(), govrun_govern::NAMED_PENDING_MAX);
    // The oldest lost its hosts; the second oldest kept them.
    g.resolve_ask(&asks[0], AskAnswer::Allow).unwrap();
    assert!(destinations(&sink).is_empty());
    g.resolve_ask(&asks[1], AskAnswer::Allow).unwrap();
    assert_eq!(destinations(&sink).len(), 1, "{:?}", destinations(&sink));
}

#[test]
fn a_refused_intent_records_nothing_until_the_call_runs_then_once() {
    let ws = tempfile::tempdir().unwrap();
    let cmd = "curl https://example.com/";
    let input = serde_json::json!({ "command": cmd });
    let i = bash(ws.path(), cmd);
    for mode in [Mode::Observe, Mode::Enforce] {
        let (g, sink) = auto_gate(mode, ws.path());
        let plain = auto_gate(mode, ws.path()).0;
        let d = g.before_refused("c1", &i, "", &input, None);
        // The same decision as the normal check, and nothing named or kept.
        assert_eq!(d, plain.before_with_input("c1", &i, "", &input));
        assert!(destinations(&sink).is_empty(), "{:?}", sink.kinds());
        assert_eq!(g.named_pending(), 0);
        // Granted and run: one row.
        g.record_named_run(&i, &input);
        assert_eq!(destinations(&sink).len(), 1, "{:?}", sink.kinds());
    }
}
