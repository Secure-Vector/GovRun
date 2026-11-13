//! The gate decides a `patch` once, and the strictest answer
//! over its files wins.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use govrun_context::DirSpill;
use govrun_core::{EventKind, VerdictKind};
use govrun_govern::{
    DecisionRouting, DelegateLevel, Delegation, Effect, Gate, Mode, Policy, VecSink,
};
use govrun_provider::{DecisionModel, DecisionRequest, DecisionResponse, ProviderError};
use govrun_tools::{Fence, Limits, ToolCall, Toolbox};
use serde_json::{Value, json};
use uuid::Uuid;

fn toolbox(ws: &Path) -> Toolbox {
    let spill = Arc::new(DirSpill::new(ws.join(".govrun/spill")).unwrap());
    Toolbox::new(Limits::default(), Fence::new(ws).unwrap(), spill)
}

/// A decision model that is never called.
struct Stub;

impl DecisionModel for Stub {
    fn decide<'a, 'b, 'c>(
        &'a self,
        _req: &'b DecisionRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<DecisionResponse, ProviderError>> + Send + 'c>,
    >
    where
        'a: 'c,
        'b: 'c,
        Self: 'c,
    {
        Box::pin(async { Err(ProviderError::Transport("not called".into())) })
    }

    fn model(&self) -> &str {
        "jev-latest"
    }

    fn audit_route(&self) -> &'static str {
        "test"
    }
}

fn patch_call(input: Value) -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: "patch".into(),
        input,
    }
}

fn judge(policy: Policy, ws: &Path, input: Value) -> (VerdictKind, usize, Vec<String>) {
    let c = ToolCall {
        id: "c1".into(),
        name: "patch".into(),
        input,
    };
    let intent = toolbox(ws).intent(&c).unwrap();
    let sink = Arc::new(VecSink::default());
    let g = Gate::new(
        policy,
        Mode::Enforce,
        ws,
        Uuid::new_v4(),
        Box::new(sink.clone()),
    )
    .with_floor_homes(vec![PathBuf::from("/govrun-home-for-tests")]);
    let d = g.before_with_input(&c.id, &intent, &intent.summary, &c.input);
    let verdicts = sink
        .kinds()
        .into_iter()
        .filter(|k| matches!(k, EventKind::Verdict { .. }))
        .count();
    let paths = intent
        .paths
        .iter()
        .map(|p| {
            p.strip_prefix(ws)
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();
    (d.verdict, verdicts, paths)
}

#[test]
fn the_gate_decides_a_patch_once_and_the_strictest_path_wins() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    // The built-in rule names patch: one workflow file asks for all.
    let (v, rows, paths) = judge(
        Policy::default(),
        &ws,
        json!({"edits": [
            {"path": "src/a.rs", "content": "a"},
            {"path": ".github/workflows/x.yml", "content": "on: push"},
            {"path": "src/b.rs", "content": "b"},
        ]}),
    );
    assert_eq!(v, VerdictKind::Ask);
    assert!(rows <= 1, "one decision, {rows} verdict rows");
    assert_eq!(
        paths,
        vec!["src/a.rs", ".github/workflows/x.yml", "src/b.rs"]
    );
    let (v, _, _) = judge(
        Policy::default(),
        &ws,
        json!({"edits": [{"path": "src/a.rs", "content": "a"}]}),
    );
    assert_eq!(v, VerdictKind::Allow);
    // A repository's rules: the first match per file, the strictest over
    // the files. An allow listed first does not let a denied file through.
    let policy = Policy::parse(
        r#"
enforce = true
[tiers]
rules = [
  { match = { tool = "patch", path = ["src/**"] }, verdict = "allow" },
  { match = { tool = "patch", path = ["docs/**"] }, verdict = "ask" },
  { match = { tool = "patch", path = ["secrets/**"] }, verdict = "deny", reason = "no secrets" },
]
"#,
    )
    .unwrap();
    let (v, _, _) = judge(
        policy.clone(),
        &ws,
        json!({"edits": [
            {"path": "src/a.rs", "content": "a"},
            {"path": "docs/d.md", "content": "d"},
            {"path": "secrets/k", "content": "k"},
        ]}),
    );
    assert_eq!(v, VerdictKind::Deny);
    let (v, _, _) = judge(
        policy.clone(),
        &ws,
        json!({"edits": [
            {"path": "src/a.rs", "content": "a"},
            {"path": "docs/d.md", "content": "d"},
        ]}),
    );
    assert_eq!(v, VerdictKind::Ask);
    let (v, _, _) = judge(
        policy,
        &ws,
        json!({"edits": [{"path": "src/a.rs", "content": "a"}, {"path": "src/b.rs", "content": "b"}]}),
    );
    assert_eq!(v, VerdictKind::Allow);
}

#[test]
fn edit_and_write_settings_and_rules_cover_patch() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    let input = json!({"edits": [
        {"path": "src/a.rs", "content": "a"},
        {"path": "secrets/k", "content": "k"},
    ]});
    let c = patch_call(input.clone());
    let intent = toolbox(&ws).intent(&c).unwrap();
    let gate = |policy: Policy| {
        Gate::new(
            policy,
            Mode::Enforce,
            &ws,
            Uuid::new_v4(),
            Box::new(Arc::new(VecSink::default())),
        )
        .with_floor_homes(vec![PathBuf::from("/govrun-home-for-tests")])
    };
    // `/permissions edit deny` and `/permissions write ask` reach a patch,
    // the strictest holding.
    for (key, want) in [("edit", VerdictKind::Deny), ("write", VerdictKind::Ask)] {
        let g = gate(Policy::default());
        g.set_session_permission(key, Some(want));
        let d = g.before_with_input(&c.id, &intent, &intent.summary, &c.input);
        assert_eq!(d.verdict, want, "{key}");
    }
    let g = gate(Policy::default());
    g.set_session_permission("write", Some(VerdictKind::Ask));
    g.set_session_permission("edit", Some(VerdictKind::Deny));
    let d = g.before_with_input(&c.id, &intent, &intent.summary, &c.input);
    assert_eq!(d.verdict, VerdictKind::Deny);
    // A repository rule naming only edit judges a patch's files.
    for tool in ["edit", "write", "patch"] {
        let policy = Policy::parse(&format!(
            "enforce = true\n[tiers]\nrules = [\n  {{ match = {{ tool = \"{tool}\", path = [\"secrets/**\"] }}, verdict = \"deny\" }},\n]\n"
        ))
        .unwrap();
        let (v, _, _) = judge(policy, &ws, input.clone());
        assert_eq!(v, VerdictKind::Deny, "{tool}");
    }
    // A delegation exclusion of edit keeps a patch's ask with the user.
    let routing = DecisionRouting::new();
    routing.set_model(Some(Arc::new(Stub)));
    routing.set_delegation(Delegation {
        level: DelegateLevel::Medium,
        exclude: vec!["edit".into()],
        ..Delegation::default()
    });
    let policy = Policy::parse(
        "enforce = true\n[tiers]\nrules = [\n  { match = { tool = \"edit\" }, verdict = \"ask\" },\n]\n",
    )
    .unwrap();
    let g = gate(policy).with_decision(routing);
    let d = g.before_with_input(&c.id, &intent, &intent.summary, &c.input);
    let Effect::Pause { ask_id } = &d.effect else {
        panic!("{d:?}")
    };
    let plan = g.decision_plan(ask_id, &[]).expect("a plan");
    assert_eq!(plan.excluded.as_deref(), Some("edit"));
}
