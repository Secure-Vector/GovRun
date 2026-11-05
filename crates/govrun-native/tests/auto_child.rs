//! Auto-approve applies only to the top-level harness a person watches:
//! a child's gate never has it, from `--auto` or from the policy.

use std::sync::{Arc, Mutex};

use govrun_native::wiring::{BuildInput, TeamSetup, build};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamSink, Usage,
};
use tokio_util::sync::CancellationToken;

struct Quiet(ModelInfo);

#[async_trait::async_trait]
impl Provider for Quiet {
    fn model(&self) -> &ModelInfo {
        &self.0
    }
    async fn complete(
        &self,
        _req: &Request,
        _sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("done".into())],
            stop: StopReason::EndTurn,
            usage: Usage::default(),
            model: self.0.id.clone(),
        })
    }
}

fn input(ws: &std::path::Path, auto: bool, child: bool) -> BuildInput {
    BuildInput {
        workspace: ws.to_path_buf(),
        // Never the real user config in a test.
        user_config: Some(ws.join("user-config.toml")),
        model: "claude-sonnet-5".into(),
        enforce: true,
        auto_approve: auto,
        manual: false,
        user_auto: None,
        auto_fallback: false,
        child,
        task_id: uuid::Uuid::new_v4(),
        audit: Arc::new(govrun_govern::VecSink::default()),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        observer: Arc::new(govrun_agent::NullObserver),
        providers: Arc::new(|info: &ModelInfo| {
            Ok(Arc::new(Quiet(info.clone())) as Arc<dyn Provider>)
        }),
        cancel: Arc::new(Mutex::new(CancellationToken::new())),
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        mode: None,
        summary_cost: None,
        team: TeamSetup::Off,
        permissions: Default::default(),
        limit_wait: Default::default(),
        decision: Default::default(),
        goal: Default::default(),
        jobs: Default::default(),
        remember: None,
    }
}

#[test]
fn a_child_gate_never_auto_approves_even_with_the_policy_and_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    std::fs::write(
        ws.join(".govrun/policy.toml"),
        "[gate]\nauto_approve = true\n[tiers]\nrules = [ { match = { tool = \"edit\" }, verdict = \"ask\" } ]\n",
    )
    .unwrap();
    // The top-level harness: on (from the policy, and from the flag).
    for flag in [false, true] {
        let built = build(input(ws, flag, false)).unwrap();
        assert!(built.deps.gate.auto_approve(), "top level, flag {flag}");
    }
    // A child started while the parent runs with --auto: off, it asks.
    let built = build(input(ws, true, true)).unwrap();
    assert!(!built.deps.gate.auto_approve());
    let intent = govrun_tools::Intent {
        kind: govrun_tools::ToolKind::Edit,
        paths: vec![ws.join("notes.txt")],
        writes: true,
        network: None,
        shape: None,
        summary: "edit notes.txt".into(),
    };
    let d = built.deps.gate.before("c1", &intent);
    assert!(
        matches!(d.effect, govrun_govern::Effect::Pause { .. }),
        "{d:?}"
    );
}

#[test]
fn auto_approve_follows_manual_flag_user_off_repo_user_on_default() {
    use govrun_native::wiring::{AutoFrom, resolve_auto};
    // (manual, auto, user, repo, fallback)
    // --manual beats everything, --auto beats both configs.
    assert_eq!(
        resolve_auto(true, true, Some(true), Some(true), true),
        (false, AutoFrom::Manual)
    );
    assert_eq!(
        resolve_auto(false, true, Some(false), Some(false), false),
        (true, AutoFrom::Flag)
    );
    // The user's off beats a repository that turns it on.
    assert_eq!(
        resolve_auto(false, false, Some(false), Some(true), true),
        (false, AutoFrom::User)
    );
    // The repository beats the user's on and the default.
    assert_eq!(
        resolve_auto(false, false, Some(true), Some(false), true),
        (false, AutoFrom::Repo)
    );
    assert_eq!(
        resolve_auto(false, false, None, Some(true), false),
        (true, AutoFrom::Repo)
    );
    // Then the user's on, then the default.
    assert_eq!(
        resolve_auto(false, false, Some(true), None, false),
        (true, AutoFrom::User)
    );
    assert_eq!(
        resolve_auto(false, false, None, None, true),
        (true, AutoFrom::Fallback)
    );
    assert_eq!(
        resolve_auto(false, false, None, None, false),
        (false, AutoFrom::Fallback)
    );

    // Through the build: no policy key, the fallback on: on; --manual: off.
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let mut on = input(ws, false, false);
    on.auto_fallback = true;
    assert!(build(on.clone()).unwrap().deps.gate.auto_approve());
    let mut manual = on.clone();
    manual.manual = true;
    assert!(!build(manual).unwrap().deps.gate.auto_approve());
    // A repository that turns it off wins over the user's on.
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    std::fs::write(
        ws.join(".govrun/policy.toml"),
        "[gate]\nauto_approve = false\n",
    )
    .unwrap();
    let mut user_on = on.clone();
    user_on.user_auto = Some(true);
    assert!(!build(user_on).unwrap().deps.gate.auto_approve());
    // A repository that turns it on loses to the user's off.
    std::fs::write(
        ws.join(".govrun/policy.toml"),
        "[gate]\nauto_approve = true\n",
    )
    .unwrap();
    let mut user_off = on;
    user_off.user_auto = Some(false);
    assert!(!build(user_off).unwrap().deps.gate.auto_approve());
}
