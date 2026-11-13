//! Approval routing with a decision model: the gate sends a
//! policy rule's or the app's ask to the session's decision model; in
//! annotate the answer is shown and audited, with delegation an ask rated
//! low enough at a high enough confidence is answered `allow` once. Every
//! missing or weak answer keeps the ask; a deny is never sent; an allow is
//! never changed.

mod common;

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use common::{bash, change, fetch, read};
use govrun_core::{EventKind, VerdictKind};
use govrun_govern::decide::{DECISION_RULE, NEEDS_HUMAN_QUESTION, RISK_LEVELS, RISK_QUESTION};
use govrun_govern::{
    DecisionRouting, DelegateLevel, Delegation, Effect, FIXED_EXCLUSIONS, Gate, Mode, Policy,
    Routed, Source, VecSink,
};
use govrun_provider::{
    Answer, AnswerKind, DecisionModel, DecisionRequest, DecisionResponse, ProviderError, State,
};
use govrun_tools::ToolKind;
use serde_json::json;
use uuid::Uuid;

/// A decision model the gate holds; the tests hand the gate the answers
/// themselves, so it is never called.
struct Stub;

impl DecisionModel for Stub {
    fn decide<'a, 'b, 'c>(
        &'a self,
        _req: &'b DecisionRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DecisionResponse, ProviderError>> + Send + 'c>>
    where
        'a: 'c,
        'b: 'c,
        Self: 'c,
    {
        Box::pin(async { Err(ProviderError::Transport("not called in these tests".into())) })
    }

    fn model(&self) -> &str {
        "jev-latest"
    }

    fn audit_route(&self) -> &'static str {
        "typesafe systemone"
    }
}

const ASK_BASH: &str = "[tiers]\nrules = [\n  { match = { tool = \"bash\" }, verdict = \"ask\", reason = \"shell asks\" },\n  { match = { tool = \"write\" }, verdict = \"ask\", reason = \"writes ask\" },\n  { match = { tool = \"edit\" }, verdict = \"ask\", reason = \"edits ask\" },\n  { match = { tool = \"fetch\" }, verdict = \"ask\", reason = \"fetches ask\" },\n]\n";

fn gate_with(
    policy: &str,
    ws: &Path,
    level: DelegateLevel,
) -> (Gate, Arc<VecSink>, DecisionRouting) {
    let sink = Arc::new(VecSink::default());
    let routing = DecisionRouting::new();
    routing.set_model(Some(Arc::new(Stub)));
    routing.set_delegation(Delegation {
        level,
        ..Delegation::default()
    });
    let g = Gate::new(
        Policy::parse(policy).unwrap(),
        Mode::Enforce,
        ws,
        Uuid::new_v4(),
        Box::new(sink.clone()),
    )
    .with_decision(routing.clone());
    (g, sink, routing)
}

/// An answer set: the risk level at `confidence`, `needs_human` at
/// `needs`.
fn resp(level: &str, confidence: f32, needs: f32) -> DecisionResponse {
    let index = RISK_LEVELS.iter().position(|l| *l == level).unwrap();
    DecisionResponse {
        model: "jev-latest".into(),
        served_model: Some("jev-1.13.0".into()),
        answers: vec![
            Answer {
                id: RISK_QUESTION.into(),
                kind: AnswerKind::Score {
                    score: index as f32,
                    index,
                    level: level.into(),
                    probabilities: vec![(level.into(), confidence)],
                    confidence: Some(confidence),
                },
            },
            Answer {
                id: NEEDS_HUMAN_QUESTION.into(),
                kind: AnswerKind::YesNo { probability: needs },
            },
        ],
        input_tokens: Some(100),
        output_tokens: Some(2),
        cost_usd: Some(0.000_004),
        latency_ms: 9,
    }
}

/// Runs bash `cmd` through the gate; returns the ask id it paused on.
fn ask_bash(g: &Gate, ws: &Path, id: &str, cmd: &str) -> String {
    let d = g.before_with_input(
        id,
        &bash(ws, cmd),
        &format!("bash · {cmd}"),
        &json!({ "command": cmd }),
    );
    match d.effect {
        Effect::Pause { ask_id } => ask_id,
        e => panic!("{cmd}: {e:?}"),
    }
}

fn settle(g: &Gate, ask: &str, r: Result<DecisionResponse, String>) -> Routed {
    let plan = g
        .decision_plan(ask, &["user: tidy the build".into()])
        .expect("a plan");
    g.decision_settle(&plan, r)
}

fn kept(r: &Routed) -> bool {
    matches!(r, Routed::Kept { .. })
}

#[test]
fn an_ask_is_annotated_with_risk_and_confidence() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Annotate);
    let ask = ask_bash(&g, ws.path(), "c1", "cargo build");
    let r = settle(&g, &ask, Ok(resp("low", 0.94, 0.05)));
    let Routed::Kept { note } = r else {
        panic!("annotate never answers: {r:?}")
    };
    assert_eq!(note.text(), "jev: risk low 0.94");
    assert_eq!(note.needs_human, Some(5));
    // The audit's Decision row names the ask, with the question ids and
    // the confidence; nothing answered it.
    let kinds = sink.kinds();
    let row = kinds.iter().find_map(|k| match k {
        EventKind::Decision {
            purpose,
            question_ids,
            answers,
            ..
        } => Some((purpose.clone(), question_ids.clone(), answers.clone())),
        _ => None,
    });
    let (purpose, ids, answers) = row.expect("a decision row");
    assert_eq!(purpose, format!("ask:{ask}"));
    assert_eq!(
        ids,
        vec![RISK_QUESTION.to_string(), NEEDS_HUMAN_QUESTION.to_string()]
    );
    assert_eq!(answers[0].confidence, Some(0.94));
    assert!(
        !kinds
            .iter()
            .any(|k| matches!(k, EventKind::AskResolved { .. }))
    );
    // The user still answers it.
    assert!(g.resolve_ask(&ask, govrun_govern::AskAnswer::Allow).is_ok());
}

#[test]
fn delegate_low_answers_a_low_risk_ask_once_and_writes_who_answered() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    let ask = ask_bash(&g, ws.path(), "c1", "cargo build");
    let r = settle(&g, &ask, Ok(resp("low", 0.94, 0.05)));
    let Routed::Answered { decision, line, .. } = r else {
        panic!("{r:?}")
    };
    assert_eq!(decision.verdict, VerdictKind::Allow);
    assert_eq!(decision.source, Source::Decision);
    assert_eq!(decision.effect, Effect::Proceed);
    assert_eq!(line, "allowed by jev · risk low 0.94 · g shows it");
    let kinds = sink.kinds();
    assert!(kinds.iter().any(|k| matches!(k,
        EventKind::AskResolved { ask_id, answer, via: Some(v) }
            if *ask_id == ask && answer == "allow" && v == "decision:jev-latest")));
    assert!(kinds.iter().any(|k| matches!(k,
        EventKind::Verdict { verdict: VerdictKind::Allow, rule: Some(r), reason: Some(why), .. }
            if r == DECISION_RULE && why == "risk low 0.94 · delegate=low")));
    // Once: nothing was kept for the session, the next call asks again.
    assert!(g.session_permissions().all().is_empty());
    let again = ask_bash(&g, ws.path(), "c2", "cargo build");
    assert_eq!(again, "c2");
    // A ruled answer cannot be given twice.
    assert!(g.resolve_ask(&ask, govrun_govern::AskAnswer::Deny).is_err());
}

#[test]
fn a_medium_risk_ask_stays_an_ask_under_delegate_low() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    let ask = ask_bash(&g, ws.path(), "c1", "cargo build");
    let r = settle(&g, &ask, Ok(resp("medium", 0.97, 0.02)));
    assert!(kept(&r), "{r:?}");
    // Under `medium` the same answer is delegated; `high` never is.
    let (g, _, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Medium);
    let ask = ask_bash(&g, ws.path(), "c1", "cargo build");
    assert!(!kept(&settle(&g, &ask, Ok(resp("medium", 0.97, 0.02)))));
    let ask = ask_bash(&g, ws.path(), "c2", "cargo build");
    assert!(kept(&settle(&g, &ask, Ok(resp("high", 0.99, 0.0)))));
    let ask = ask_bash(&g, ws.path(), "c3", "cargo build");
    assert!(kept(&settle(&g, &ask, Ok(resp("destructive", 0.99, 0.0)))));
}

#[test]
fn low_confidence_refusal_timeout_and_error_all_keep_the_ask() {
    let ws = tempfile::tempdir().unwrap();
    let (g, sink, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    let mut n = 0;
    let mut next = || {
        n += 1;
        ask_bash(&g, ws.path(), &format!("c{n}"), "cargo build")
    };
    // Under the confidence (0.90 by default).
    let a = next();
    let r = settle(&g, &a, Ok(resp("low", 0.70, 0.05)));
    let Routed::Kept { note } = &r else {
        panic!("{r:?}")
    };
    assert_eq!(note.text(), "jev: risk low 0.70");
    // needs_human too likely.
    let a = next();
    assert!(kept(&settle(&g, &a, Ok(resp("low", 0.95, 0.2)))));
    // A refusal of both questions.
    let a = next();
    let mut refused = resp("low", 0.95, 0.0);
    for x in refused.answers.iter_mut() {
        x.kind = AnswerKind::Refusal;
    }
    let r = settle(&g, &a, Ok(refused));
    let Routed::Kept { note } = &r else {
        panic!("{r:?}")
    };
    assert_eq!(note.text(), "jev: no answer");
    // A missing answer: only the risk came back.
    let a = next();
    let mut half = resp("low", 0.95, 0.0);
    half.answers.truncate(1);
    assert!(kept(&settle(&g, &a, Ok(half))));
    // A level the gate does not know.
    let a = next();
    let mut odd = resp("low", 0.95, 0.0);
    if let AnswerKind::Score { level, .. } = &mut odd.answers[0].kind {
        *level = "fine".into();
    }
    assert!(kept(&settle(&g, &a, Ok(odd))));
    // A timeout and an error: a low flag each, the ask kept.
    let a = next();
    let r = settle(&g, &a, Err("no answer within the deadline".into()));
    let Routed::Kept { note } = &r else {
        panic!("{r:?}")
    };
    assert_eq!(note.text(), "jev: no answer");
    let a = next();
    assert!(kept(&settle(&g, &a, Err("http 500".into()))));
    let flags = sink
        .kinds()
        .iter()
        .filter(|k| matches!(k, EventKind::Flag { rule, .. } if rule == DECISION_RULE))
        .count();
    assert_eq!(flags, 2);
    assert!(
        !sink
            .kinds()
            .iter()
            .any(|k| matches!(k, EventKind::AskResolved { .. }))
    );
}

#[test]
fn a_policy_deny_is_never_consulted_and_an_allow_is_never_changed() {
    let ws = tempfile::tempdir().unwrap();
    let policy = "[tiers]\nrules = [\n  { match = { tool = \"read\" }, verdict = \"allow\" },\n  { match = { tool = \"bash\" }, verdict = \"deny\", reason = \"no shell\" },\n]\n";
    let (g, _, _) = gate_with(policy, ws.path(), DelegateLevel::Medium);
    let deny = g.before_with_input(
        "c1",
        &bash(ws.path(), "ls"),
        "bash · ls",
        &json!({"command": "ls"}),
    );
    assert_eq!(deny.verdict, VerdictKind::Deny);
    assert!(matches!(deny.effect, Effect::Refuse { .. }));
    assert!(g.decision_plan("c1", &[]).is_none(), "a deny is never sent");
    let f = ws.path().join("a.txt");
    let allow = g.before_with_input(
        "c2",
        &read(f.clone()),
        "read · a.txt",
        &json!({"file_path": f}),
    );
    assert_eq!(allow.effect, Effect::Proceed);
    assert!(
        g.decision_plan("c2", &[]).is_none(),
        "an allow is never sent"
    );
    // The user's own `/permissions bash ask` and a hook's ask are not
    // the policy's: never sent either.
    let (g, _, _) = gate_with("[tiers]\nrules = []\n", ws.path(), DelegateLevel::Medium);
    g.set_session_permission("bash", Some(VerdictKind::Ask));
    let d = g.before_with_input(
        "c3",
        &bash(ws.path(), "ls"),
        "bash · ls",
        &json!({"command": "ls"}),
    );
    assert!(matches!(d.effect, Effect::Pause { .. }));
    assert!(g.decision_plan("c3", &[]).is_none());
    // No decision model: nothing changes.
    let (g, _, routing) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Medium);
    routing.set_model(None);
    let a = ask_bash(&g, ws.path(), "c4", "cargo build");
    assert!(g.decision_plan(&a, &[]).is_none());
}

#[test]
fn excluded_tools_are_never_delegated() {
    let ws = tempfile::tempdir().unwrap();
    let wsp = ws.path().canonicalize().unwrap();
    let (g, _, routing) = gate_with(ASK_BASH, &wsp, DelegateLevel::Medium);
    let mut n = 0;
    let mut check = |cmd: &str, want: &str| {
        n += 1;
        let id = format!("b{n}");
        let d = g.before_with_input(
            &id,
            &bash(&wsp, cmd),
            &format!("bash · {cmd}"),
            &json!({ "command": cmd }),
        );
        let Effect::Pause { ask_id } = &d.effect else {
            // The floor refused it outright: nothing to delegate.
            assert!(matches!(d.source, Source::Floor(_)), "{cmd}: {d:?}");
            return;
        };
        match g.decision_plan(ask_id, &[]) {
            // The floor's own ask is never sent.
            None => assert!(matches!(d.source, Source::Floor(_)), "{cmd}: {d:?}"),
            Some(plan) => {
                assert_eq!(plan.excluded.as_deref(), Some(want), "{cmd}");
                assert!(
                    kept(&g.decision_settle(&plan, Ok(resp("none", 0.99, 0.0)))),
                    "{cmd}"
                );
            }
        }
    };
    check("git push origin main", FIXED_EXCLUSIONS[0]);
    check("rm -rf build", FIXED_EXCLUSIONS[1]);
    check("rmdir old", FIXED_EXCLUSIONS[1]);
    check("del notes.txt", FIXED_EXCLUSIONS[1]);
    check("cp a.txt /tmp/elsewhere.txt", FIXED_EXCLUSIONS[2]);
    check("curl https://example.com", FIXED_EXCLUSIONS[3]);
    check("sudo make install", FIXED_EXCLUSIONS[4]);
    check("sh -c 'make all'", FIXED_EXCLUSIONS[5]);
    // A write outside the start folder by the write tool, and a fetch.
    let outside = std::env::temp_dir().join("govrun-decision-outside.txt");
    let d = g.before_with_input(
        "w1",
        &change(ToolKind::Write, outside.clone()),
        "write",
        &json!({"file_path": outside}),
    );
    if let Effect::Pause { ask_id } = d.effect {
        let plan = g.decision_plan(&ask_id, &[]).unwrap();
        assert_eq!(plan.excluded.as_deref(), Some(FIXED_EXCLUSIONS[2]));
    }
    let d = g.before_with_input(
        "f1",
        &fetch("https://example.com/", "example.com"),
        "fetch",
        &json!({"url": "https://example.com/"}),
    );
    if let Effect::Pause { ask_id } = d.effect {
        let plan = g.decision_plan(&ask_id, &[]).unwrap();
        assert_eq!(plan.excluded.as_deref(), Some(FIXED_EXCLUSIONS[3]));
    }
    // The floor's own ask is never a decidable ask.
    let d = g.before_with_input(
        "fl",
        &bash(&wsp, "nmap -sV 10.0.0.1"),
        "bash · nmap -sV 10.0.0.1",
        &json!({"command": "nmap -sV 10.0.0.1"}),
    );
    let Effect::Pause { ask_id } = &d.effect else {
        panic!("{d:?}")
    };
    assert!(matches!(d.source, Source::Floor(_)), "{d:?}");
    assert!(g.decision_plan(ask_id, &[]).is_none());
    // The user's list adds to the fixed ones.
    routing.set_delegation(Delegation {
        level: DelegateLevel::Medium,
        exclude: vec!["terraform apply".into()],
        ..Delegation::default()
    });
    let a = ask_bash(&g, &wsp, "u1", "terraform apply -auto-approve");
    let plan = g.decision_plan(&a, &[]).unwrap();
    assert_eq!(plan.excluded.as_deref(), Some("terraform apply"));
    // And a plain call in the start folder is not excluded.
    let a = ask_bash(&g, &wsp, "u2", "cargo build");
    assert_eq!(g.decision_plan(&a, &[]).unwrap().excluded, None);
}

#[test]
fn a_repository_can_forbid_delegation_and_cannot_enable_it() {
    // `delegate = false` parses; anything that would turn delegation on,
    // or set its threshold or exclusions, is refused.
    let p = Policy::parse("[decision]\nmodel = \"jev-latest\"\ndelegate = false\n").unwrap();
    assert!(p.decision_delegate_forbidden);
    assert!(
        !Policy::parse("[decision]\nmodel = \"jev-latest\"\n")
            .unwrap()
            .decision_delegate_forbidden
    );
    for bad in [
        "[decision]\ndelegate = true\n",
        "[decision]\ndelegate = \"low\"\n",
        "[decision]\nmin_confidence = 0.5\n",
        "[decision]\nexclude = []\n",
        "[decision.\"jev-latest\"]\ndelegate = \"medium\"\n",
    ] {
        let e = Policy::parse(bad).unwrap_err().to_string();
        assert!(e.contains("decision"), "{bad}: {e}");
    }
    // The gate built from a forbidding policy: annotate only, whatever the
    // user chose.
    let ws = tempfile::tempdir().unwrap();
    let policy = format!("{ASK_BASH}\n[decision]\ndelegate = false\n");
    let (g, _, routing) = gate_with(&policy, ws.path(), DelegateLevel::Medium);
    assert_eq!(routing.effective_level(), DelegateLevel::Annotate);
    assert!(routing.forbidden().is_some());
    assert_eq!(routing.header_words(), None);
    let a = ask_bash(&g, ws.path(), "c1", "cargo build");
    assert!(kept(&settle(&g, &a, Ok(resp("none", 0.99, 0.0)))));
    // The floor's switch forbids it the same way.
    let (g, _, routing) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    routing.set_floor_forbids(true);
    let a = ask_bash(&g, ws.path(), "c1", "cargo build");
    assert!(kept(&settle(&g, &a, Ok(resp("none", 0.99, 0.0)))));
}

#[test]
fn a_model_the_repository_named_makes_no_call_until_confirmed() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _, routing) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    routing.set_unconfirmed(true);
    let a = ask_bash(&g, ws.path(), "c1", "cargo build");
    assert!(g.decision_plan(&a, &[]).is_none());
    routing.set_unconfirmed(false);
    assert!(g.decision_plan(&a, &[]).is_some());
}

#[test]
fn the_plan_state_is_scrubbed_and_names_the_rule() {
    let ws = tempfile::tempdir().unwrap();
    let (g, _, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    let cmd = "echo AKIAIOSFODNN7EXAMPLE";
    let a = ask_bash(&g, ws.path(), "c1", cmd);
    let mut lines: Vec<String> = (0..20).map(|i| format!("user: line {i}")).collect();
    for i in 0..5 {
        lines.push(format!("agent (untrusted): said {i}"));
    }
    lines.push("tool: output that never goes".into());
    let plan = g.decision_plan(&a, &lines).unwrap();
    let State::Text(t) = &plan.request.state else {
        panic!()
    };
    assert!(!t.contains("AKIAIOSFODNN7EXAMPLE"), "{t}");
    assert!(t.contains("rule: policy rule 1: shell asks"), "{t}");
    assert!(t.contains("mode: enforce"), "{t}");
    // The last twelve lines only.
    assert!(
        !t.contains("line 7\n") && t.contains("line 8\n") && t.contains("line 19\n"),
        "{t}"
    );
    // At most the last three of the agent's own lines, marked untrusted;
    // anything not a user or an agent line is dropped.
    assert!(
        !t.contains("said 1\n")
            && t.contains("agent (untrusted): said 2\n")
            && t.contains("said 4\n"),
        "{t}"
    );
    assert!(!t.contains("output that never goes"), "{t}");
    assert_eq!(plan.request.questions.len(), 2);
}

/// A hook that asks about every call.
struct AskHook;

impl govrun_govern::GateHooks for AskHook {
    fn before(&self, _: &govrun_tools::Intent) -> Option<govrun_app::Decision> {
        Some(govrun_app::Decision {
            verdict: VerdictKind::Ask,
            reason: Some("confirm every bash".into()),
        })
    }
}

#[test]
fn a_hook_or_session_ask_tied_with_a_policy_ask_is_never_sent() {
    let ws = tempfile::tempdir().unwrap();
    // The user's own `/permissions bash ask` beside a policy rule's ask.
    let (g, _, _) = gate_with(ASK_BASH, ws.path(), DelegateLevel::Low);
    g.set_session_permission("bash", Some(VerdictKind::Ask));
    let a = ask_bash(&g, ws.path(), "s1", "cargo build");
    assert!(g.decision_plan(&a, &[]).is_none(), "the session's ask");
    // A hook's ask beside a policy rule's ask: the source stays the rule.
    let routing = DecisionRouting::new();
    routing.set_model(Some(Arc::new(Stub)));
    let g = Gate::new(
        Policy::parse(ASK_BASH).unwrap(),
        Mode::Enforce,
        ws.path(),
        Uuid::new_v4(),
        Box::new(Arc::new(VecSink::default())),
    )
    .with_hooks(Box::new(AskHook))
    .with_decision(routing);
    let d = g.before_with_input(
        "h1",
        &bash(ws.path(), "cargo build"),
        "bash · cargo build",
        &json!({"command": "cargo build"}),
    );
    let Effect::Pause { ask_id } = &d.effect else {
        panic!("{d:?}")
    };
    assert!(matches!(d.source, Source::Local(_)), "{d:?}");
    assert!(g.decision_plan(ask_id, &[]).is_none(), "the hook's ask");
}

/// The exclusion an ask for bash `cmd` gets; `floor` when the safety
/// floor took the call first (its asks are never sent either).
fn exclusion_of(g: &Gate, ws: &Path, id: &str, cmd: &str) -> Option<String> {
    let d = g.before_with_input(
        id,
        &bash(ws, cmd),
        &format!("bash · {cmd}"),
        &json!({ "command": cmd }),
    );
    if matches!(d.source, Source::Floor(_)) {
        return Some("floor".into());
    }
    let Effect::Pause { ask_id } = &d.effect else {
        panic!("{cmd}: {d:?}")
    };
    g.decision_plan(ask_id, &[]).expect(cmd).excluded
}

#[test]
fn running_a_script_or_a_file_written_this_session_is_never_delegated() {
    let ws = tempfile::tempdir().unwrap();
    let wsp = ws.path().canonicalize().unwrap();
    let (g, _, _) = gate_with(ASK_BASH, &wsp, DelegateLevel::Medium);
    let run = FIXED_EXCLUSIONS[7];
    for (n, cmd) in [
        "python3 do.py",
        "python -m pytest",
        "sh x.sh",
        "bash ./x.sh",
        "node x.js",
        "ruby x.rb",
        "perl x.pl",
        "deno run x.ts",
        "bun x.ts",
        "./build.sh",
        "make",
        "make all",
        "npm run build",
        "pnpm run lint",
        "yarn run test",
        "cargo run --release",
        "go run .",
        "npx prettier .",
        "uvx ruff check",
        "pipx run black .",
        "FOO=1 python3 do.py",
        "env python3 do.py",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            exclusion_of(&g, &wsp, &format!("r{n}"), cmd).as_deref(),
            Some(run),
            "{cmd}"
        );
    }
    // Not a program of the repository's.
    for (n, cmd) in ["python3 --version", "cargo build", "cargo test", "ls -la"]
        .iter()
        .enumerate()
    {
        assert_eq!(exclusion_of(&g, &wsp, &format!("n{n}"), cmd), None, "{cmd}");
    }
    // A file the session wrote, named by a command that is no runner.
    let file = wsp.join("tool.txt");
    let w = change(ToolKind::Write, file.clone());
    let d = g.before_with_input("w1", &w, "write", &json!({"file_path": file}));
    let _ = d;
    g.after("w1", &w, &common::touched("wrote", file.clone()), None);
    assert_eq!(
        exclusion_of(&g, &wsp, "f1", "cat tool.txt").as_deref(),
        Some(FIXED_EXCLUSIONS[8])
    );
    assert_eq!(
        // Quoted: a Windows path keeps its backslashes.
        exclusion_of(&g, &wsp, "f2", &format!("wc -l '{}'", file.display())).as_deref(),
        Some(FIXED_EXCLUSIONS[8])
    );
    assert_eq!(exclusion_of(&g, &wsp, "f3", "cat other.txt"), None);
}

#[test]
fn an_outside_path_after_an_equals_sign_is_caught() {
    let ws = tempfile::tempdir().unwrap();
    let wsp = ws.path().canonicalize().unwrap();
    let (g, _, _) = gate_with(ASK_BASH, &wsp, DelegateLevel::Medium);
    let mut ours = 0;
    for (n, cmd) in [
        "dd if=a.bin of=/etc/x",
        "tar -c --file=/tmp/out.tar src",
        "cp --target-directory=/tmp a.txt",
    ]
    .iter()
    .enumerate()
    {
        let got = exclusion_of(&g, &wsp, &format!("e{n}"), cmd);
        assert!(
            got.as_deref() == Some(FIXED_EXCLUSIONS[2]) || got.as_deref() == Some("floor"),
            "{cmd}: {got:?}"
        );
        ours += usize::from(got.as_deref() == Some(FIXED_EXCLUSIONS[2]));
    }
    // On Unix the floor leaves `/tmp` (the temp folder) to the `=` split;
    // on Windows `/tmp` is no temp folder and the floor asks first.
    if cfg!(unix) {
        assert!(ours > 0, "the `=` split catches what the floor leaves");
    }
}

#[test]
fn machine_and_repository_settings_are_never_delegated() {
    let ws = tempfile::tempdir().unwrap();
    let wsp = ws.path().canonicalize().unwrap();
    let (g, _, _) = gate_with(ASK_BASH, &wsp, DelegateLevel::Medium);
    let set = FIXED_EXCLUSIONS[9];
    for (n, cmd) in [
        "npm i",
        "npm ci",
        "docker run alpine",
        "docker exec box ls",
        "crontab -l",
        "launchctl list",
        "systemctl status x",
        "git config --global user.name x",
        "git reset --hard HEAD",
        "git clean -fd",
        "git checkout -- .",
        "cat .git/config",
    ]
    .iter()
    .enumerate()
    {
        // Some of these the floor or a network rule takes first; none is
        // ever delegated.
        assert!(
            exclusion_of(&g, &wsp, &format!("c{n}"), cmd).is_some(),
            "{cmd}"
        );
    }
    // `npm i` reaches a registry, so the floor's network ask takes it
    // first (still never delegated, checked above).
    assert_eq!(
        exclusion_of(&g, &wsp, "xn", "npm i").as_deref(),
        Some("floor")
    );
    for (n, cmd) in [
        "docker run alpine",
        "crontab -l",
        "git clean -fd",
        "git reset --hard HEAD",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            exclusion_of(&g, &wsp, &format!("x{n}"), cmd).as_deref(),
            Some(set),
            "{cmd}"
        );
    }
    // A write to the repository's git hooks or config, inside the start folder.
    for (n, rel) in [".git/hooks/pre-commit", ".git/config"].iter().enumerate() {
        let f = wsp.join(rel);
        let d = g.before_with_input(
            &format!("g{n}"),
            &change(ToolKind::Write, f.clone()),
            "write",
            &json!({"file_path": f}),
        );
        if let Effect::Pause { ask_id } = d.effect {
            assert_eq!(
                g.decision_plan(&ask_id, &[]).unwrap().excluded.as_deref(),
                Some(set),
                "{rel}"
            );
        } else {
            // The floor refused it outright.
            assert!(matches!(d.source, Source::Floor(_)), "{rel}: {d:?}");
        }
    }
}

/// A job's start of `cmd` in `ws`, as the job tool's intent has it.
fn job_start(ws: &Path, cmd: &str) -> govrun_tools::Intent {
    let mut i = bash(ws, cmd);
    i.kind = ToolKind::Job;
    i.summary = format!("job · start · {cmd}");
    i
}

#[test]
fn permissions_and_delegation_exclusions_for_bash_cover_job_start() {
    let ws = tempfile::tempdir().unwrap();
    let wsp = ws.path().canonicalize().unwrap();
    let (g, _, routing) = gate_with(ASK_BASH, &wsp, DelegateLevel::Medium);
    let start = |id: &str, cmd: &str| {
        g.before_with_input(
            id,
            &job_start(&wsp, cmd),
            &format!("job · {cmd}"),
            &json!({ "action": "start", "command": cmd }),
        )
    };
    // The policy's bash ask reaches a job's start.
    assert!(matches!(
        start("j0", "cargo build").effect,
        Effect::Pause { .. }
    ));
    // `/permissions bash deny` refuses a job's start.
    g.set_session_permission("bash", Some(VerdictKind::Deny));
    let d = start("j1", "cargo build");
    assert_eq!(d.verdict, VerdictKind::Deny, "{d:?}");
    // With both set, the stricter holds: `job allow` never loosens
    // `bash ask`.
    g.set_session_permission("bash", Some(VerdictKind::Ask));
    g.set_session_permission("job", Some(VerdictKind::Allow));
    assert!(matches!(
        start("j2", "cargo build").effect,
        Effect::Pause { .. }
    ));
    g.set_session_permission("bash", None);
    g.set_session_permission("job", None);
    // A delegation exclusion of `bash` keeps a job's start for the user.
    routing.set_delegation(Delegation {
        level: DelegateLevel::Medium,
        exclude: vec!["bash".into()],
        ..Delegation::default()
    });
    let Effect::Pause { ask_id } = start("j3", "cargo build").effect else {
        panic!("no ask")
    };
    let plan = g.decision_plan(&ask_id, &[]).unwrap();
    assert_eq!(plan.excluded.as_deref(), Some("bash"));
    // A read of a job is no bash command: nothing of this reaches it.
    let read = govrun_tools::Intent {
        kind: ToolKind::Job,
        paths: Vec::new(),
        writes: false,
        network: None,
        shape: None,
        summary: "job · read · j1".into(),
    };
    g.set_session_permission("bash", Some(VerdictKind::Deny));
    let d = g.before_with_input(
        "j4",
        &read,
        "job · read · j1",
        &json!({ "action": "read", "id": "j1" }),
    );
    assert_eq!(d.verdict, VerdictKind::Allow, "{d:?}");
}
