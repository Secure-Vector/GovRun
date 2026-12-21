//! `/decide review on`, held by the harness: an acting step waits until
//! the agent has asked the decision model with `decide`. Fake decision
//! model, fake page tools, scripted LLM; nothing reaches the network.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use govrun_agent::review::{HELD, HELD_VERDICT, NOT_CONSULTED};
use govrun_agent::{NoteKind, StopCause};
use govrun_core::EventKind;
use govrun_core::VerdictKind;
use govrun_govern::{DecisionRouting, DelegateLevel, Delegation, Mode};
use govrun_provider::{
    Answer, AnswerKind, DecisionModel, DecisionRequest, DecisionResponse, ProviderError,
    QuestionKind,
};
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// Every test here fails within 20 s instead of hanging.
async fn within<F: std::future::Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .expect("the test hung for 20 s")
}

const CLICK: &str = "mcp__playwright__browser_click";
const SNAPSHOT: &str = "mcp__playwright__browser_snapshot";
const WAIT_FOR: &str = "mcp__playwright__browser_wait_for";

/// Answers yes at 0.9, or fails every call when `down` is set.
struct Fake {
    calls: AtomicU64,
    down: AtomicBool,
    /// Set on the agent's first `decide`: a session permission the user
    /// changed meanwhile (the policy now asks or denies).
    then: Mutex<Option<(govrun_govern::SessionPermissions, VerdictKind)>>,
}

#[async_trait::async_trait]
impl DecisionModel for Fake {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(ProviderError::Overloaded);
        }
        if req.questions.iter().any(|q| q.id == "decide")
            && let Some((perms, v)) = self.then.lock().unwrap().take()
        {
            perms.set("mcp:playwright", Some(v));
        }
        Ok(DecisionResponse {
            model: "jev-latest".into(),
            served_model: None,
            answers: req
                .questions
                .iter()
                .map(|q| Answer {
                    id: q.id.clone(),
                    kind: match (&q.kind, q.id.as_str()) {
                        // An ask's risk: low, sure; and nobody needed.
                        (QuestionKind::Score { .. }, _) => AnswerKind::Score {
                            score: 1.0,
                            index: 1,
                            level: "low".into(),
                            probabilities: vec![("low".into(), 0.94)],
                            confidence: Some(0.94),
                        },
                        (_, "needs_human") => AnswerKind::YesNo { probability: 0.05 },
                        _ => AnswerKind::YesNo { probability: 0.9 },
                    },
                })
                .collect(),
            input_tokens: Some(10),
            output_tokens: Some(1),
            cost_usd: Some(0.000_03),
            latency_ms: 2,
        })
    }
    fn model(&self) -> &str {
        "jev-latest"
    }
    fn audit_route(&self) -> &'static str {
        "typesafe systemone"
    }
}

/// A page tool that counts its runs.
struct Page {
    name: &'static str,
    runs: Arc<Mutex<Vec<String>>>,
    kind: ToolKind,
}

#[async_trait::async_trait]
impl Tool for Page {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: self.name.into(),
            description: "the page".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let own = self.name.trim_start_matches("mcp__playwright__");
        Ok(Intent {
            kind: self.kind,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: format!("playwright.{own}"),
        })
    }
    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        self.runs
            .lock()
            .unwrap()
            .push(format!("{} {}", self.name, call.input));
        let text = format!("ran {}", self.name);
        Ok(ToolOutcome {
            summary: text.clone(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

struct Bench {
    routing: DecisionRouting,
    fake: Arc<Fake>,
    runs: Arc<Mutex<Vec<String>>>,
}

fn bench(review: bool) -> Bench {
    let fake = Arc::new(Fake {
        calls: AtomicU64::new(0),
        down: AtomicBool::new(false),
        then: Mutex::new(None),
    });
    let routing = DecisionRouting::new();
    routing.set_model(Some(fake.clone()));
    routing.set_review(review);
    Bench {
        routing,
        fake,
        runs: Arc::default(),
    }
}

fn tools_for(b: &Bench, routing: &DecisionRouting) -> Vec<Arc<dyn Tool>> {
    tools_of(b, routing, ToolKind::Mcp)
}

/// The page tools with the intent kind `kind`, and `decide`.
fn tools_of(b: &Bench, routing: &DecisionRouting, kind: ToolKind) -> Vec<Arc<dyn Tool>> {
    use govrun_tools::ToolSource;
    let mut v: Vec<Arc<dyn Tool>> = [CLICK, SNAPSHOT, WAIT_FOR]
        .into_iter()
        .map(|name| {
            Arc::new(Page {
                name,
                runs: b.runs.clone(),
                kind,
            }) as Arc<dyn Tool>
        })
        .collect();
    v.push(
        govrun_agent::decide_tool::DecideSource::new(routing.clone())
            .tool("decide")
            .expect("decide is offered"),
    );
    v
}

fn decide(id: &str) -> (&'static str, &'static str, Value) {
    (
        leak(id),
        "decide",
        json!({"question": "is the click safe?", "kind": "yes_no", "state": "board: white to move, e7 is open"}),
    )
}

fn click(id: &str, n: u32) -> (&'static str, &'static str, Value) {
    (leak(id), CLICK, json!({"ref": format!("e{n}")}))
}

/// One response per call, then the model's last words.
fn one_by_one(
    calls: Vec<(&'static str, &'static str, Value)>,
) -> Vec<Result<govrun_provider::Response, ProviderError>> {
    let mut s: Vec<_> = calls.into_iter().map(|c| Ok(tools("", &[c]))).collect();
    s.push(Ok(text("Done.")));
    s
}

async fn run(
    rig: &Rig,
    b: &Bench,
    mode: Mode,
    policy_toml: Option<&str>,
) -> govrun_agent::TurnReport {
    let mut agent = rig.agent(Setup {
        mode,
        policy: policy_toml.map(policy).unwrap_or_default(),
        decision: Some(b.routing.clone()),
        tools: tools_for(b, &b.routing),
        ..Setup::default()
    });
    agent
        .run_turn("play", CancellationToken::new())
        .await
        .unwrap()
}

fn verdicts(rig: &Rig, tool: &str) -> Vec<String> {
    rig.observer
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Finished {
                tool: t, verdict, ..
            } if t == tool => Some(verdict),
            _ => None,
        })
        .collect()
}

fn results_text(rig: &Rig) -> String {
    rig.provider
        .requests()
        .iter()
        .map(|r| serde_json::to_string(&r.messages).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

fn held_flags(rig: &Rig) -> Vec<String> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::Flag { rule, what, .. } if rule == "decide" => Some(what),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_click_with_no_decide_is_held_and_runs_after_one() {
    within(async {
        let rig = Rig::new(one_by_one(vec![
            click("c1", 1),
            decide("d1"),
            click("c2", 2),
        ]));
        let b = bench(true);
        let out = run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(out.stop, StopCause::EndTurn);
        // The first click never ran; the one after the decide did.
        assert_eq!(
            *b.runs.lock().unwrap(),
            vec![format!("{CLICK} {{\"ref\":\"e2\"}}")]
        );
        assert_eq!(verdicts(&rig, CLICK)[0], HELD_VERDICT);
        assert!(results_text(&rig).contains(HELD), "the agent is told");
        assert_eq!(b.fake.calls.load(Ordering::SeqCst), 1);
        // One muted line and one audit row.
        assert!(
            rig.observer
                .notes(NoteKind::Decision)
                .iter()
                .any(|n| n == "review · held browser_click until the decision model was asked"),
            "{:#?}",
            rig.observer.notes(NoteKind::Decision)
        );
        assert_eq!(
            held_flags(&rig),
            vec![
                "harness · session · review · held browser_click until the decision model was asked"
            ]
        );
        assert_eq!(b.routing.review_counts(), (1, 1));
    })
    .await;
}

#[tokio::test]
async fn one_decide_covers_three_acting_calls_and_the_fourth_is_held() {
    within(async {
        let rig = Rig::new(one_by_one(vec![
            decide("d1"),
            click("c1", 1),
            click("c2", 2),
            click("c3", 3),
            click("c4", 4),
        ]));
        let b = bench(true);
        run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(b.runs.lock().unwrap().len(), 3);
        let v = verdicts(&rig, CLICK);
        assert_eq!(v.len(), 4);
        assert!(v[..3].iter().all(|w| w != HELD_VERDICT), "{v:?}");
        assert_eq!(v[3], HELD_VERDICT);
    })
    .await;
}

#[tokio::test]
async fn looking_reading_editing_and_plain_shell_are_never_held() {
    within(async {
        let rig = Rig::new(one_by_one(vec![
            (leak("s1"), SNAPSHOT, json!({})),
            (leak("w1"), WAIT_FOR, json!({"time": 1})),
            (leak("r1"), "read", json!({"path": "notes.txt"})),
            (
                leak("e1"),
                "edit",
                json!({"path": "notes.txt", "old": "alpha", "new": "beta"}),
            ),
            (leak("b1"), "bash", json!({"command": "ls"})),
        ]));
        rig.file("notes.txt", "alpha\n");
        let b = bench(true);
        let out = run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(out.stop, StopCause::EndTurn);
        for t in [SNAPSHOT, WAIT_FOR, "read", "edit", "bash"] {
            let v = verdicts(&rig, t);
            assert!(!v.is_empty(), "{t} ran");
            assert!(v.iter().all(|w| w != HELD_VERDICT), "{t}: {v:?}");
        }
        assert!(!results_text(&rig).contains(HELD));
        assert!(held_flags(&rig).is_empty());
        assert_eq!(b.fake.calls.load(Ordering::SeqCst), 0, "nothing was asked");
    })
    .await;
}

#[tokio::test]
async fn a_call_the_gate_asks_about_still_asks_and_a_decide_never_runs_it() {
    within(async {
    let ask = "[[tiers.rules]]\nmatch = { server = \"playwright\" }\nverdict = \"ask\"\nreason = \"the page asks\"\n";
    // Not held before the ask: the person is asked first, a decide or
    // not, and their no stands.
    let rig = Rig::new(one_by_one(vec![decide("d1"), click("c1", 1)]));
    let b = bench(true);
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy(ask),
        decision: Some(b.routing.clone()),
        tools: tools_for(&b, &b.routing),
        ..Setup::default()
    });
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("play", CancellationToken::new()).await;
        (agent, r)
    });
    let a = rig.next_ask("the click asks").await;
    assert_eq!(a.tool, CLICK);
    assert!(
        b.runs.lock().unwrap().is_empty(),
        "nothing ran before the answer"
    );
    handle.answer(&a.ask_id, false);
    let (_agent, r) = turn.await.unwrap();
    assert_eq!(r.unwrap().stop, StopCause::EndTurn);
    assert!(b.runs.lock().unwrap().is_empty(), "the no stands");

    // With no decide at all: still the ask (never a hold in its place),
    // and the person's yes runs it.
    let rig = Rig::new(one_by_one(vec![click("c1", 1)]));
    let b = bench(true);
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy(ask),
        decision: Some(b.routing.clone()),
        tools: tools_for(&b, &b.routing),
        ..Setup::default()
    });
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("play", CancellationToken::new()).await;
        (agent, r)
    });
    let a = rig.next_ask("the click asks").await;
    handle.answer(&a.ask_id, true);
    let (_agent, r) = turn.await.unwrap();
    assert_eq!(r.unwrap().stop, StopCause::EndTurn);
    assert_eq!(b.runs.lock().unwrap().len(), 1);
    assert!(held_flags(&rig).is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_decision_model_that_fails_lifts_the_hold_with_a_line() {
    within(async {
        let rig = Rig::new(one_by_one(vec![
            click("c1", 1),
            decide("d1"),
            click("c2", 2),
        ]));
        let b = bench(true);
        b.fake.down.store(true, Ordering::SeqCst);
        let out = run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(out.stop, StopCause::EndTurn);
        assert_eq!(b.runs.lock().unwrap().len(), 1, "the click after it ran");
        assert!(
            rig.observer
                .notes(NoteKind::Decision)
                .iter()
                .any(|n| n == NOT_CONSULTED),
            "{:#?}",
            rig.observer.notes(NoteKind::Decision)
        );
    })
    .await;
}

#[tokio::test]
async fn at_the_turns_cap_holds_stop_for_the_rest_of_the_turn() {
    within(async {
    let max = govrun_govern::decide::REVIEW_CALLS_MAX as usize;
    let decides: Vec<_> = (0..=max)
        .map(|i| {
            (
                leak(&format!("d{i}")),
                "decide",
                json!({"question": format!("q{i}?"), "kind": "yes_no", "state": "board: white to move, e7 is open"}),
            )
        })
        .collect();
    let mut script = vec![Ok(tools("", &decides))];
    for i in 0..5 {
        script.push(Ok(tools("", &[click(&format!("c{i}"), i)])));
    }
    script.push(Ok(text("Done.")));
    let rig = Rig::new(script);
    let b = bench(true);
    let mut agent = rig.agent(Setup {
        mode: Mode::Observe,
        decision: Some(b.routing.clone()),
        tools: tools_for(&b, &b.routing),
        cfg: Box::new(|c| c.max_tool_calls_per_turn = 200),
        ..Setup::default()
    });
    agent
        .run_turn("play", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(b.fake.calls.load(Ordering::SeqCst) as usize, max);
    assert_eq!(b.runs.lock().unwrap().len(), 5, "no click held");
    assert!(
        rig.observer
            .notes(NoteKind::Decision)
            .iter()
            .any(|n| *n == govrun_agent::review::cap_line()),
        "{:#?}",
        rig.observer.notes(NoteKind::Decision)
    );
    })
    .await;
}

#[tokio::test]
async fn review_off_holds_nothing_and_sends_the_same_requests() {
    within(async {
        let script = || one_by_one(vec![click("c1", 1), click("c2", 2)]);
        // Review off, a decision model picked.
        let rig = Rig::new(script());
        let b = bench(false);
        run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(b.runs.lock().unwrap().len(), 2);
        assert!(held_flags(&rig).is_empty());
        // No decision routing on the gate at all: the same bytes.
        let plain = Rig::new(script());
        let pb = bench(false);
        let mut agent = plain.agent(Setup {
            mode: Mode::Observe,
            tools: tools_for(&pb, &pb.routing),
            ..Setup::default()
        });
        agent
            .run_turn("play", CancellationToken::new())
            .await
            .unwrap();
        let a: Vec<String> = rig
            .provider
            .requests()
            .iter()
            .map(|r| format!("{:?}{:?}", r.system, r.messages))
            .collect();
        let p: Vec<String> = plain
            .provider
            .requests()
            .iter()
            .map(|r| format!("{:?}{:?}", r.system, r.messages))
            .collect();
        assert_eq!(a, p);
    })
    .await;
}

#[tokio::test]
async fn held_results_count_toward_no_stuck_or_refused_rule() {
    within(async {
        // The same held click, again and again: the agent is told each time,
        // never stopped as stuck or as refused.
        let rig = Rig::new(one_by_one(
            (0..8).map(|i| click(&format!("c{i}"), 1)).collect(),
        ));
        let b = bench(true);
        let out = run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(out.stop, StopCause::EndTurn);
        assert!(b.runs.lock().unwrap().is_empty());
        assert_eq!(verdicts(&rig, CLICK).len(), 8);
        assert!(
            rig.observer.notes(NoteKind::Stuck).is_empty(),
            "{:#?}",
            rig.observer.notes(NoteKind::Stuck)
        );
    })
    .await;
}

const ALLOW_PAGE: &str = "[[tiers.rules]]\nmatch = { server = \"playwright\" }\nverdict = \"allow\"\nreason = \"the page\"\n";

/// Held, then asked, then the same call again after the user's session
/// setting for the page changed to `v`.
async fn held_then(v: VerdictKind) -> (Rig, Bench, govrun_agent::Agent, CancellationToken) {
    let rig = Rig::new(one_by_one(vec![
        click("c1", 1),
        decide("d1"),
        click("c2", 1),
    ]));
    let b = bench(true);
    let agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy(ALLOW_PAGE),
        decision: Some(b.routing.clone()),
        tools: tools_for(&b, &b.routing),
        ..Setup::default()
    });
    *b.fake.then.lock().unwrap() = Some((agent.gate_handle().session_permissions().clone(), v));
    (rig, b, agent, CancellationToken::new())
}

#[tokio::test]
async fn a_held_call_made_again_asks_when_the_page_now_asks() {
    within(async {
        let (rig, b, mut agent, go) = held_then(VerdictKind::Ask).await;
        let handle = agent.ask_handle();
        let turn = tokio::spawn(async move {
            let r = agent.run_turn("play", go).await;
            (agent, r)
        });
        let a = rig.next_ask("the second click asks").await;
        assert_eq!(a.tool, CLICK);
        assert!(
            b.runs.lock().unwrap().is_empty(),
            "nothing ran before the answer"
        );
        handle.answer(&a.ask_id, false);
        let (_agent, r) = turn.await.unwrap();
        assert_eq!(r.unwrap().stop, StopCause::EndTurn);
        assert!(
            b.runs.lock().unwrap().is_empty(),
            "the consultation allowed nothing"
        );
        assert_eq!(verdicts(&rig, CLICK)[0], HELD_VERDICT);
    })
    .await;
}

#[tokio::test]
async fn a_held_call_made_again_is_refused_when_the_page_now_denies() {
    within(async {
        let (rig, b, mut agent, go) = held_then(VerdictKind::Deny).await;
        let out = agent.run_turn("play", go).await.unwrap();
        assert_eq!(out.stop, StopCause::EndTurn);
        assert!(b.runs.lock().unwrap().is_empty());
        let v = verdicts(&rig, CLICK);
        assert_eq!(v, vec![HELD_VERDICT.to_string(), "blocked".to_string()]);
    })
    .await;
}

#[tokio::test]
async fn an_ask_the_decision_model_answered_is_still_held() {
    within(async {
    // Delegation answers the ask (not a person): review holds the step all
    // the same until the agent asks. An MCP server's tool is never
    // delegated, so the page here reads as a `read` the policy asks about.
    let ask = "[[tiers.rules]]\nmatch = { tool = \"read\" }\nverdict = \"ask\"\nreason = \"reads ask\"\n";
    let rig = Rig::new(one_by_one(vec![click("c1", 1)]));
    let b = bench(true);
    b.routing.set_delegation(Delegation {
        level: DelegateLevel::Low,
        ..Delegation::default()
    });
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy(ask),
        decision: Some(b.routing.clone()),
        tools: tools_of(&b, &b.routing, ToolKind::Read),
        ..Setup::default()
    });
    agent.run_turn("play", CancellationToken::new()).await.unwrap();
    assert!(rig.observer.asks().is_empty(), "delegation answered it");
    assert!(
        rig.observer
            .notes(NoteKind::Decision)
            .iter()
            .any(|n| n.starts_with("allowed by jev")),
        "{:#?}",
        rig.observer.notes(NoteKind::Decision)
    );
    assert!(b.runs.lock().unwrap().is_empty());
    assert_eq!(verdicts(&rig, CLICK), vec![HELD_VERDICT.to_string()]);
    })
    .await;
}

#[tokio::test]
async fn held_calls_at_the_turns_tool_cap_end_the_turn_cleanly() {
    within(async {
        let rig = Rig::new(one_by_one(
            (0..8).map(|i| click(&format!("c{i}"), i)).collect(),
        ));
        let b = bench(true);
        let mut agent = rig.agent(Setup {
            mode: Mode::Observe,
            decision: Some(b.routing.clone()),
            tools: tools_for(&b, &b.routing),
            cfg: Box::new(|c| c.max_tool_calls_per_turn = 5),
            ..Setup::default()
        });
        let out = agent
            .run_turn("play", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out.stop, StopCause::MaxToolCalls);
        assert!(b.runs.lock().unwrap().is_empty());
        assert_eq!(verdicts(&rig, CLICK).len(), 5);
    })
    .await;
}

#[tokio::test]
async fn a_decide_with_no_state_is_refused_and_covers_nothing() {
    within(async {
        let rig = Rig::new(one_by_one(vec![
            (
                leak("d1"),
                "decide",
                json!({"question": "ok?", "kind": "yes_no", "state": "  board  "}),
            ),
            click("c1", 1),
        ]));
        let b = bench(true);
        run(&rig, &b, Mode::Observe, None).await;
        assert_eq!(b.fake.calls.load(Ordering::SeqCst), 0, "not sent");
        assert!(
            results_text(&rig).contains(govrun_agent::review::NO_STATE),
            "{}",
            results_text(&rig)
        );
        assert!(b.runs.lock().unwrap().is_empty(), "the click is still held");
        assert_eq!(verdicts(&rig, CLICK), vec![HELD_VERDICT.to_string()]);
    })
    .await;
}

#[tokio::test]
async fn a_child_is_not_covered_by_the_parents_consultation() {
    within(async {
        // Children and team members get a routing of their own and no
        // `decide`; even sharing this one, a child's steps neither are held
        // nor use the parent's cover.
        let b = bench(true);
        b.routing.review_turn_started();
        b.routing.review_consulted();
        let child = Rig::new(one_by_one(
            (0..5).map(|i| click(&format!("k{i}"), i)).collect(),
        ));
        let mut agent = child.agent(Setup {
            mode: Mode::Observe,
            decision: Some(b.routing.clone()),
            // No `decide` in the child's toolbox.
            tools: tools_for(&b, &b.routing)
                .into_iter()
                .filter(|t| t.spec().name != "decide")
                .collect(),
            ..Setup::default()
        });
        let rt = agent
            .run_turn("child", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(rt.stop, StopCause::EndTurn);
        assert_eq!(b.runs.lock().unwrap().len(), 5, "never held");
        assert_eq!(b.routing.review_counts().1, 0, "nothing held");
    })
    .await;
}
