//! The decision model slot beside the LLM, on a prepared harness
//! with a scripted LLM and a fake decision client. The user's config is a
//! temporary file; nothing reaches the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_native::list::ListKind;
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Answer, AnswerKind, Block, DecisionInfo, DecisionModel, DecisionRequest, DecisionResponse,
    ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent, StreamSink,
    Usage,
};

const LLM: &str = "claude-haiku-4-5";
const WAIT: Duration = Duration::from_secs(10);

struct Scripted(ModelInfo);

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.0
    }

    async fn complete(
        &self,
        _req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let usage = Usage {
            input: 100,
            output: 5,
            cache_read: 0,
            cache_write: 0,
        };
        sink.event(StreamEvent::TextDelta("Done.".into()));
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("Done.".into())],
            stop: StopReason::EndTurn,
            usage,
            model: self.0.id.clone(),
        })
    }
}

fn factory() -> ProviderFactory {
    Arc::new(|info: &ModelInfo| Ok(Arc::new(Scripted(info.clone())) as Arc<dyn Provider>))
}

/// A decision client answering every yes or no with 0.94, at a fixed cost;
/// it counts the calls it gets.
struct Fake(String, Arc<AtomicUsize>);

#[async_trait::async_trait]
impl DecisionModel for Fake {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(DecisionResponse {
            model: self.0.clone(),
            served_model: Some("jev-1.13.0".into()),
            answers: req
                .questions
                .iter()
                .map(|q| Answer {
                    id: q.id.clone(),
                    kind: AnswerKind::YesNo { probability: 0.94 },
                })
                .collect(),
            input_tokens: Some(100),
            output_tokens: Some(2),
            cost_usd: Some(0.000_042),
            latency_ms: 12,
        })
    }

    fn model(&self) -> &str {
        &self.0
    }

    fn audit_route(&self) -> &'static str {
        "typesafe systemone"
    }
}

struct Rig {
    dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    user: std::path::PathBuf,
    /// Calls the fake decision client got.
    calls: Arc<AtomicUsize>,
}

/// A prepared harness (not full screen: no "key needed" card) on a temp
/// workspace, its user config a temp file, the decision factory a fake.
fn harness(policy: Option<&str>) -> (Harness, Rig) {
    harness_with(policy, "")
}

/// [`harness`] with `user_text` as the user's config from the start.
fn harness_with(policy: Option<&str>, user_text: &str) -> (Harness, Rig) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    let ws = ws.canonicalize().unwrap();
    if let Some(p) = policy {
        std::fs::write(ws.join(".govrun/policy.toml"), p).unwrap();
    }
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let user = dir.path().join("config.toml");
    std::fs::write(&user, user_text).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let setup = Setup {
        args: HarnessArgs {
            cwd: ws.clone(),
            model: Some(LLM.into()),
            ..HarnessArgs::default()
        },
        audit: audit.clone(),
        providers: factory(),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone: false,
        color: false,
        mascot: false,
        animate: false,
        launcher: false,
        version: "0.1.0".to_string(),
        sink: None,
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        opening_note: None,
        grow: None,
        budget: Some(Default::default()),
        limit_wait: Some(Default::default()),
        idle_limit: Some(None),
        remote: None,
        remote_channel: None,
        // Injected before the start reads them: never the developer's
        // config or key.
        decisions: Some(Arc::new(move |info: &DecisionInfo, _var: &str| {
            Ok(Arc::new(Fake(info.id.clone(), counted.clone())) as Arc<dyn DecisionModel>)
        })),
        user_config: Some(user.clone()),
        images: Some(Default::default()),
        notifier: None,
    };
    let h = govrun_native::prepare(setup).unwrap();
    (
        h,
        Rig {
            dir,
            ws,
            audit,
            user,
            calls,
        },
    )
}

fn said(h: &Harness, needle: &str) -> bool {
    h.pane
        .items
        .iter()
        .any(|i| matches!(i, Item::Info(t) if t.contains(needle)))
}

/// A notice under the status line holding `needle`.
fn noticed(h: &Harness, needle: &str) -> bool {
    h.pane.notices.iter().any(|n| n.text.contains(needle))
}

fn read(p: &std::path::Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

#[test]
fn a_decision_model_pick_fills_the_slot_and_leaves_the_llm_alone() {
    let (mut h, r) = harness(None);
    h.act(PaneAction::Slash("/decide model jev-latest".into()));
    h.settle(WAIT);
    assert_eq!(h.decision_id(), Some("jev-latest"));
    assert_eq!(h.pane.totals.model, LLM, "the LLM slot is untouched");
    assert!(
        read(&r.user).contains("model = \"jev-latest\""),
        "{}",
        read(&r.user)
    );
    // The user's config holds only the decision table, never `[model]`.
    assert!(!read(&r.user).contains("[model]"), "{}", read(&r.user));

    // The shared id, picked from the decision family of a save list: the
    // decision slot and the user's config, never the repository's policy.
    h.act(PaneAction::ListPick {
        kind: ListKind::Model { save: true },
        key: format!("{}gpt-6-luna", govrun_native::choices::DECISION_KEY),
    });
    h.settle(WAIT);
    assert_eq!(h.decision_id(), Some("gpt-6-luna"));
    assert_eq!(h.pane.totals.model, LLM);
    assert!(
        read(&r.user).contains("model = \"gpt-6-luna\""),
        "{}",
        read(&r.user)
    );
    assert!(
        !read(&r.ws.join(".govrun/policy.toml")).contains("decision"),
        "the policy is never written"
    );
    let _ = h.finish(govrun_native::Finish::Completed);
}

#[test]
fn slash_decision_off_clears_the_slot_and_the_header() {
    let (mut h, r) = harness(None);
    h.act(PaneAction::Slash("/decide model jev-latest".into()));
    h.settle(WAIT);
    assert_eq!(
        govrun_native::full::footer_model(&h.pane)
            .split(" · ")
            .next(),
        Some("claude-haiku-4-5 + jev")
    );
    h.act(PaneAction::Slash("/decide off".into()));
    h.settle(WAIT);
    assert_eq!(h.decision_id(), None);
    assert!(said(&h, "decision model off"));
    assert!(!govrun_native::full::footer_model(&h.pane).contains(" + "));
    assert!(!read(&r.user).contains("jev-latest"), "{}", read(&r.user));
    // `/decide model`: the decision list, `off` chosen.
    h.act(PaneAction::Slash("/decide model".into()));
    h.settle(WAIT);
    let list = h.pane.decision_pick.as_ref().expect("the decision list");
    assert_eq!(list.current, None);
    let _ = h.finish(govrun_native::Finish::Completed);
}

#[test]
fn slash_decision_test_prints_a_typed_answer_and_writes_the_audit_event() {
    let (mut h, r) = harness(Some("[decision]\nmodel = \"jev-latest\"\n"));
    // The repository's policy filled the slot at start.
    assert_eq!(h.decision_id(), Some("jev-latest"));
    h.act(PaneAction::Slash("/decide test".into()));
    h.settle(WAIT);
    assert!(
        said(
            &h,
            "decision test · jev-latest · is_ok yes (p 0.94) · confidence – · 12 ms · $0.0000"
        ),
        "{:#?}",
        h.pane.items
    );
    assert_eq!(h.pane.decisions.len(), 1);
    assert_eq!(h.pane.decisions[0].purpose, "decision test");
    assert_eq!(h.pane.decisions[0].cost_micro, 42);
    // The cost is in the spend and the budget's count at once.
    // Once, not twice: the pane's spend is the audit's sum (no LLM call yet).
    assert_eq!(h.pane.spend_micro_usd(), 42);
    assert_eq!(h.pane.budget_spent(), 42);
    assert_eq!(r.calls.load(Ordering::SeqCst), 1);
    let line = govrun_native::cost_decisions_line(&h.pane).unwrap();
    assert_eq!(line, "decisions · 1 asked · jev-latest · $0.0000");
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    let evs = r.audit.read_task(task).unwrap();
    let d: Vec<_> = evs
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Decision {
                model,
                route,
                purpose,
                question_ids,
                cost_usd,
                ..
            } => Some((
                model.clone(),
                route.clone(),
                purpose.clone(),
                question_ids.clone(),
                *cost_usd,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        d,
        vec![(
            "jev-latest".to_string(),
            "typesafe systemone".to_string(),
            "decision test".to_string(),
            vec!["is_ok".to_string()],
            0.000_042
        )]
    );
    drop(r.dir);
}

#[test]
fn the_offline_profile_ignores_the_decision_model() {
    let (mut h, r) = harness(None);
    std::fs::write(&r.user, "[search]\nprovider = \"off\"\n").unwrap();
    // A local Ollama LLM with search off: the offline profile.
    h.pane.totals.model = "qwen3:8b".into();
    h.act(PaneAction::Slash("/decide model jev-latest".into()));
    h.settle(WAIT);
    assert_eq!(h.decision_id(), None);
    // A pick the user typed: its refusal stays in the transcript.
    assert!(said(&h, govrun_native::setup::DECISION_OFFLINE));
    assert!(!noticed(&h, govrun_native::setup::DECISION_OFFLINE));
    // Search back on: not the profile, the pick stands.
    std::fs::write(&r.user, "").unwrap();
    h.act(PaneAction::Slash("/decide model jev-latest".into()));
    h.settle(WAIT);
    assert_eq!(h.decision_id(), Some("jev-latest"));
    let _ = h.finish(govrun_native::Finish::Completed);
}

#[test]
fn a_switch_to_a_local_llm_under_the_offline_profile_clears_the_slot() {
    let (mut h, r) = harness_with(None, "[search]\nprovider = \"off\"\n");
    h.act(PaneAction::Slash("/decide model jev-latest".into()));
    h.settle(WAIT);
    assert_eq!(
        h.decision_id(),
        Some("jev-latest"),
        "a cloud LLM: not the profile"
    );
    // The loop's totals after a switch to a local Ollama model (a real
    // `/model qwen3:8b` needs an Ollama server: e22 runs that path).
    h.pane.totals.model = "qwen3:8b".into();
    h.settle(WAIT);
    assert_eq!(h.decision_id(), None);
    assert!(noticed(&h, govrun_native::setup::DECISION_OFFLINE));
    h.act(PaneAction::Slash("/decide test".into()));
    h.settle(WAIT);
    assert_eq!(
        r.calls.load(Ordering::SeqCst),
        0,
        "no decision call went out"
    );
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    let evs = r.audit.read_task(task).unwrap();
    assert!(
        !evs.iter()
            .any(|e| matches!(e.kind, EventKind::Decision { .. }))
    );
    // The slot rows: picked, then cleared.
    let slots: Vec<_> = evs
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::DecisionSlot { model } => Some(model.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(slots, vec![Some("jev-latest".to_string()), None]);
}

#[test]
fn the_delegation_card_saves_to_the_user_config_and_esc_keeps_annotate() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use govrun_govern::DelegateLevel;
    use govrun_native::delegcard::DelegationCard;
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
    let (mut h, r) = harness(None);
    h.act(PaneAction::Slash("/decide model jev-latest".into()));
    h.settle(WAIT);
    // Annotate until the user chooses.
    assert_eq!(
        h.decision_routing().effective_level(),
        DelegateLevel::Annotate
    );
    // Esc: nothing saved, annotate stays.
    h.pane
        .open_deleg_card(DelegationCard::new("jev-latest", &Default::default(), None));
    let a = h.pane.on_key(key(KeyCode::Esc));
    assert_eq!(a, PaneAction::DelegationKept);
    h.act(a);
    h.settle(WAIT);
    assert!(h.pane.deleg_card.is_none());
    assert!(said(&h, "jev annotates every ask"));
    assert!(!read(&r.user).contains("delegate"), "{}", read(&r.user));
    assert_eq!(
        h.decision_routing().effective_level(),
        DelegateLevel::Annotate
    );
    // Down to `answer low-risk asks`, the confidence up one, an exclusion
    // typed, Enter: saved to the user config only.
    h.pane
        .open_deleg_card(DelegationCard::new("jev-latest", &Default::default(), None));
    h.pane.on_key(key(KeyCode::Down));
    h.pane.on_key(key(KeyCode::Down));
    h.pane.on_key(key(KeyCode::Down));
    h.pane.on_key(key(KeyCode::Right));
    h.pane.on_key(key(KeyCode::Down));
    for c in "make deploy".chars() {
        h.pane.on_key(key(KeyCode::Char(c)));
    }
    // Back up to the low row: the choice follows the cursor.
    for _ in 0..3 {
        h.pane.on_key(key(KeyCode::Up));
    }
    let a = h.pane.on_key(key(KeyCode::Enter));
    assert!(
        matches!(&a, PaneAction::SaveDelegation(d) if d.level == DelegateLevel::Low),
        "{a:?}"
    );
    h.act(a);
    h.settle(WAIT);
    let user = read(&r.user);
    assert!(
        user.contains("[decision.jev-latest]") || user.contains("[decision.\"jev-latest\"]"),
        "{user}"
    );
    assert!(user.contains("delegate = \"low\""), "{user}");
    assert!(user.contains("min_confidence = 0.91"), "{user}");
    assert!(user.contains("\"make deploy\""), "{user}");
    assert!(!read(&r.ws.join(".govrun/policy.toml")).contains("delegate"));
    assert_eq!(h.decision_routing().effective_level(), DelegateLevel::Low);
    assert!(
        h.pane.model_pair(LLM).ends_with("+ jev · answers low"),
        "{}",
        h.pane.model_pair(LLM)
    );
    // `/decide delegate annotate` turns it back.
    h.act(PaneAction::Slash("/decide delegate annotate".into()));
    h.settle(WAIT);
    assert!(read(&r.user).contains("delegate = \"annotate\""));
    assert_eq!(h.pane.model_pair(LLM), format!("{LLM} + jev"));
}

#[test]
fn a_repository_named_decision_model_waits_for_a_confirmation() {
    let policy = "[decision]\nmodel = \"jev-latest\"\n";
    let (mut h, r) = harness(Some(policy));
    assert_eq!(h.decision_id(), Some("jev-latest"));
    assert!(h.decision_routing().unconfirmed());
    assert!(said(&h, "/decide confirm"));
    h.act(PaneAction::Slash("/decide confirm".into()));
    h.settle(WAIT);
    assert!(!h.decision_routing().unconfirmed());
    let user = read(&r.user);
    assert!(user.contains("confirmed"), "{user}");
    // Saved for this repository; another repository asks again.
    assert!(govrun_native::setup::repo_decision_confirmed(
        Some(&user),
        &r.ws,
        "jev-latest"
    ));
    drop(h);
    let (h2, _r2) = harness_with(Some(policy), &user);
    assert!(h2.decision_routing().unconfirmed());
    // A repository that forbids delegation: the user's `low` does not apply.
    let (mut h4, _r4) = harness_with(
        Some("[decision]\nmodel = \"jev-latest\"\ndelegate = false\n"),
        "[decision.\"jev-latest\"]\ndelegate = \"low\"\n",
    );
    h4.act(PaneAction::Slash("/decide model jev-latest".into()));
    h4.settle(WAIT);
    assert_eq!(
        h4.decision_routing().effective_level(),
        govrun_govern::DelegateLevel::Annotate
    );
    assert!(h4.decision_routing().forbidden().is_some());
}
