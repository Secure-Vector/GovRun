mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use govrun_agent::NoteKind;
use govrun_context::Budget;
use govrun_govern::{Gate, Policy};
use govrun_team::{Join, Node, ParentView, Plan as Graph, Role, Status, TeamError, TeamPolicy};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn view(rig: &Rig, budget: Option<u64>) -> ParentView {
    view_with(rig, budget, rig.gate.clone(), rig.observer.clone())
}

fn view_with(
    rig: &Rig,
    budget: Option<u64>,
    gate: Arc<Gate>,
    observer: Arc<Recorder>,
) -> ParentView {
    ParentView {
        id: rig.root,
        depth: 0,
        tools: rig.toolbox.names(),
        model: MODEL.to_string(),
        budget_remaining: budget,
        cancel: CancellationToken::new(),
        observer,
        gate: Some(gate),
    }
}

fn answers(rig: &Rig, key: &str, text: &str) {
    rig.factory.plan(key, vec![say(text)], Duration::ZERO);
}

const LONG: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread")]
async fn a_chain_runs_in_order_and_passes_answers_on() {
    let rig = Rig::new(TeamPolicy::default());
    answers(&rig, "draft", "the draft says 42");
    answers(&rig, "check", "checked: 42 holds");
    answers(&rig, "write up", "written");
    let plan = Graph::chain(
        "flow",
        vec![
            Node::new("draft", "draft the answer"),
            Node::new("check", "check this: {deps.draft.text}"),
            Node::new("report", "write up: {deps.check.text}"),
        ],
    );
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    let tasks = rig.factory.tasks();
    assert_eq!(
        tasks,
        [
            "draft the answer",
            "check this: the draft says 42",
            "write up: checked: 42 holds"
        ]
    );
    let names: Vec<String> = rig.team.members().iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, ["flow/draft", "flow/check", "flow/report"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn branches_run_together_and_the_join_waits_for_both() {
    let rig = Rig::new(TeamPolicy::default());
    let both = Arc::new(tokio::sync::Barrier::new(2));
    for (k, a) in [("left", "L"), ("right", "R")] {
        rig.factory.plan_with(
            k,
            Plan {
                replies: vec![say(a)],
                barrier: Some(both.clone()),
                ..Plan::default()
            },
        );
    }
    let plan = Graph::new(
        "fork",
        vec![
            Node::new("l", "left"),
            Node::new("r", "right"),
            Node::new("j", "join {deps.l.text} {deps.r.text}").after(&["l", "r"]),
        ],
    );
    let run = tokio::time::timeout(
        Duration::from_secs(30),
        rig.team.run_plan_as(plan, &view(&rig, None), go()),
    )
    .await
    .expect("the branches ran at once")
    .unwrap();
    assert_eq!(run.status, Status::Done);
    assert_eq!(rig.factory.tasks().last().unwrap(), "join L R");
}

#[tokio::test(flavor = "multi_thread")]
async fn join_any_starts_on_the_first_finisher() {
    let rig = Rig::new(TeamPolicy::default());
    answers(&rig, "fast", "fast wins");
    rig.factory
        .plan("slow", vec![say("slow")], Duration::from_millis(300));
    let mut first = Node::new("first", "take {deps.a.text}").after(&["a", "b"]);
    first.join = Join::Any;
    let plan = Graph::new(
        "race",
        vec![
            Node::new("a", "fast"),
            Node::new("c", "slow"),
            Node::new("b", "never").after(&["c"]),
            first,
        ],
    );
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    let tasks = rig.factory.tasks();
    assert_eq!(tasks, ["fast", "slow", "take fast wins"]);
    assert!(!run.outputs.iter().any(|(id, _)| id == "b"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cycle_and_an_unknown_dep_are_refused_by_name() {
    let rig = Rig::new(TeamPolicy::default());
    let cyc = Graph::new(
        "loop",
        vec![
            Node::new("a", "x").after(&["b"]),
            Node::new("b", "y").after(&["a"]),
            Node::new("c", "z"),
        ],
    );
    let e = rig
        .team
        .run_plan_as(cyc, &view(&rig, None), go())
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "plan: cycle through a, b");
    let unknown = Graph::new("u", vec![Node::new("a", "x").after(&["ghost"])]);
    let e = rig
        .team
        .run_plan_as(unknown, &view(&rig, None), go())
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "plan: node a: unknown dep ghost");
    assert!(rig.factory.specs().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_node_retries_with_the_failure_and_then_gives_up() {
    let rig = Rig::new(TeamPolicy::default());
    let boom = || Plan {
        boom: true,
        ..Plan::default()
    };
    rig.factory.plan_with("flaky", boom());
    answers(
        &rig,
        "flaky\n\nThe previous attempt failed",
        "fixed on retry",
    );
    let mut n = Node::new("n", "flaky");
    n.retries = 2;
    let run = rig
        .team
        .run_plan_as(Graph::new("retry", vec![n]), &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    assert_eq!(run.retries, 1);
    let tasks = rig.factory.tasks();
    assert_eq!(tasks.len(), 2);
    assert!(tasks[1].contains("The previous attempt failed:\n[failed: the subagent panicked]"));

    // Out of retries: the plan fails after 1 + retries attempts.
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan_with("doomed", boom());
    let mut n = Node::new("n", "doomed");
    n.retries = 1;
    let run = rig
        .team
        .run_plan_as(Graph::new("retry", vec![n]), &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Failed);
    assert_eq!(rig.factory.specs().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_loop_repeats_at_most_its_bound() {
    let rig = Rig::new(TeamPolicy::default());
    answers(&rig, "implement", "patch ready");
    rig.factory
        .plan("review", vec![say("REVISE: add a test")], Duration::ZERO);
    let mut review = Node::new("review", "review {deps.implement.text}").after(&["implement"]);
    review.loop_to = Some(("implement".into(), 2));
    let plan = Graph::new(
        "review-loop",
        vec![Node::new("implement", "implement it"), review],
    );
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    let names: Vec<String> = rig.team.members().iter().map(|m| m.name.clone()).collect();
    assert_eq!(
        names,
        [
            "review-loop/implement",
            "review-loop/review",
            "review-loop/implement.2",
            "review-loop/review.2",
            "review-loop/implement.3",
            "review-loop/review.3"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gate_asks_in_enforce_mode_and_notes_in_observe_mode() {
    let rig = Rig::new(TeamPolicy::default());
    let mut n = Node::new("ship", "ship it");
    n.gate = Some("ship to production?".into());
    let plan = Graph::new("release", vec![n]);

    // Observe: a note, and the node runs.
    let run = rig
        .team
        .run_plan_as(plan.clone(), &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    assert!(rig.observer.all().iter().any(|s| matches!(
        s,
        Seen::Note(NoteKind::Guide, t) if t == "release/ship · gate: ship to production?"
    )));

    // Enforce: an ask; the node runs once it is allowed.
    let enforce = Arc::new(Gate::new(
        Policy::default(),
        govrun_govern::Mode::Enforce,
        &rig.ws,
        rig.root,
        Box::new(rig.audit.clone()),
    ));
    let watcher = Arc::new(Recorder::default());
    let p = view_with(&rig, None, enforce, watcher.clone());
    let team = rig.team.clone();
    let run = tokio::spawn(async move { team.run_plan_as(plan, &p, go()).await });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let ask = loop {
        if let Some(a) = watcher.all().iter().find_map(|s| match s {
            Seen::Ask(a) => Some(a.clone()),
            _ => None,
        }) {
            break a;
        }
        assert!(std::time::Instant::now() < deadline, "no ask within 30 s");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(ask.summary, "release/ship: ship to production?");
    assert_eq!(
        rig.factory.specs().len(),
        1,
        "nothing ran before the answer"
    );
    assert!(rig.team.answer(&ask.ask_id, true));
    let run = run.await.unwrap().unwrap();
    assert_eq!(run.status, Status::Done);
    assert_eq!(rig.factory.specs().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swarm_of_five_never_runs_more_than_two() {
    let rig = Rig::new(TeamPolicy {
        max_concurrent: 2,
        ..TeamPolicy::default()
    });
    rig.factory.plan_with(
        "handle",
        Plan {
            replies: vec![say("handled")],
            pause: Duration::from_millis(40),
            ..Plan::default()
        },
    );
    let items: Vec<String> = (1..=5).map(|i| format!("file{i}.rs")).collect();
    let plan = Graph::swarm(
        "sweep",
        Role::default(),
        "handle {item}",
        items.clone(),
        Some(Node::new("merge", "merge:\n{deps.*.text}")),
    );
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    assert!(rig.factory.tracker.most.load(Ordering::SeqCst) <= 2);
    let mut tasks = rig.factory.tasks();
    let merge = tasks.pop().unwrap();
    tasks.sort();
    let want: Vec<String> = items.iter().map(|i| format!("handle {i}")).collect();
    assert_eq!(tasks, want, "each item pulled once");
    assert!(merge.contains("## worker-1\nhandled") && merge.contains("## worker-5\nhandled"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leased_path_names_its_holder_and_frees_when_it_finishes() {
    let rig = Rig::writer(TeamPolicy::default());
    let both = Arc::new(tokio::sync::Barrier::new(2));
    // Both reach the provider together; the pauses then make the first
    // worker hold the lease (from 200 ms to 400 ms) while the second asks
    // for it at 300 ms, whatever the scheduler does.
    for (item, pause) in [("x", 200), ("y", 300)] {
        rig.factory.plan_with(
            &format!("edit {item}"),
            Plan {
                replies: vec![
                    call("", &[("l1", "agent_lease", json!({"paths": ["a.rs"]}))]),
                    say("done"),
                ],
                barrier: Some(both.clone()),
                pause: Duration::from_millis(pause),
                ..Plan::default()
            },
        );
    }
    let role = Role {
        tools: vec!["read".into(), "write".into()],
        ..Role::default()
    };
    let plan = Graph::swarm(
        "pair",
        role,
        "edit {item}",
        vec!["x".into(), "y".into()],
        None,
    );
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    let answers: Vec<String> = ["pair/worker-1", "pair/worker-2"]
        .iter()
        .map(|n| results(&rig.factory.provider(n).requests()[1])[0].1.clone())
        .collect();
    let refused: Vec<&String> = answers
        .iter()
        .filter(|r| r.contains("is leased by"))
        .collect();
    assert_eq!(refused.len(), 1, "{answers:?}");
    assert!(refused[0].contains("a.rs is leased by pair/worker-"));
    assert!(answers.iter().any(|r| r == "leased a.rs"));
    let path = govrun_govern::normalize(&rig.ws.join("a.rs"));
    assert!(
        rig.team.leases().holder(&path).is_none(),
        "released at finish"
    );

    assert!(
        rig.toolbox.get("agent_lease").is_none(),
        "only swarm workers get it"
    );

    // A worker writes only what it leased.
    let rig = Rig::writer(TeamPolicy::default());
    rig.factory.plan(
        "write",
        vec![
            call(
                "",
                &[("w1", "write", json!({"path": "b.rs", "content": "x"}))],
            ),
            call("", &[("l1", "agent_lease", json!({"paths": ["b.rs"]}))]),
            call(
                "",
                &[("w2", "write", json!({"path": "b.rs", "content": "x"}))],
            ),
            say("done"),
        ],
        Duration::ZERO,
    );
    let role = Role {
        tools: vec!["read".into(), "write".into()],
        ..Role::default()
    };
    let plan = Graph::swarm("solo", role, "write {item}", vec!["b".into()], None);
    rig.team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    let reqs = rig.factory.provider("solo/worker-1").requests();
    assert!(
        results(&reqs[1])[0].1.contains("lease "),
        "{:?}",
        results(&reqs[1])
    );
    assert!(
        results(&reqs[1])[0]
            .1
            .contains("with agent_lease before changing it")
    );
    assert!(rig.ws.join("b.rs").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_over_the_parents_share_is_refused() {
    let rig = Rig::new(TeamPolicy::default());
    let mut plan = Graph::new("big", vec![Node::new("a", "x")]);
    plan.budget_micro_usd = Some(500_000);
    let e = rig
        .team
        .run_plan_as(plan, &view(&rig, Some(1_000_000)), go())
        .await
        .unwrap_err();
    assert!(
        matches!(
            e,
            TeamError::PlanBudget {
                asked: 500_000,
                share: 400_000
            }
        ),
        "{e}"
    );
    // Within the share, each node gets its part.
    let mut plan = Graph::new("ok", vec![Node::new("a", "x"), Node::new("b", "y")]);
    plan.budget_micro_usd = Some(200_000);
    rig.team
        .run_plan_as(plan, &view(&rig, Some(1_000_000)), go())
        .await
        .unwrap();
    let budgets: Vec<Option<u64>> = rig
        .factory
        .specs()
        .iter()
        .map(|s| s.budget_micro_usd)
        .collect();
    assert_eq!(budgets, [Some(100_000), Some(100_000)]);
}

#[test]
fn a_plan_file_reports_the_bad_node() {
    let e = Graph::parse_toml(
        "name = \"f\"\n[[nodes]]\nid = \"a\"\ntask = \"x\"\n[[nodes]]\nid = \"b\"\ntask = \"y\"\nbogus = 1\n",
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .starts_with("plan: node b: unknown field `bogus`"),
        "{e}"
    );
    let e =
        Graph::parse_toml("name = \"f\"\n[[nodes]]\nid = \"a\"\ntask = \"x\"\ndeps = [\"zz\"]\n")
            .unwrap_err();
    assert_eq!(e.to_string(), "plan: node a: unknown dep zz");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.toml");
    std::fs::write(
        &path,
        "name = \"review\"\n[[nodes]]\nid = \"a\"\ntask = \"look at {plan.goal}\"\nloop_to = [\"a\", 1]\n",
    )
    .unwrap();
    let plan = Graph::load(&path).unwrap();
    assert_eq!(plan.nodes[0].loop_to, Some(("a".into(), 1)));
    assert_eq!(plan.source, govrun_team::PlanSource::File(path));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_file_runs_with_its_goal() {
    let rig = Rig::new(TeamPolicy::default());
    let dir = rig.ws.join(".govrun/plans");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("scan.toml");
    std::fs::write(
        &path,
        "name = \"scan\"\n[[nodes]]\nid = \"a\"\ntask = \"scan {plan.goal}\"\n",
    )
    .unwrap();
    let (mut parent, _) = rig.parent(vec![], Budget::default(), None);
    rig.team.bind(&mut parent);
    let run = rig
        .team
        .run_plan_file(&path, "the auth module", go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    assert_eq!(rig.factory.tasks(), ["scan the auth module"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_mid_plan_stops_the_running_node_and_starts_nothing() {
    let rig = Rig::new(TeamPolicy::default());
    let reached = Arc::new(tokio::sync::Barrier::new(2));
    rig.factory.plan_with(
        "first",
        Plan {
            replies: vec![say("late")],
            pause: LONG,
            barrier: Some(reached.clone()),
            ..Plan::default()
        },
    );
    let plan = Graph::chain(
        "halt",
        vec![Node::new("a", "first"), Node::new("b", "second")],
    );
    let cancel = go();
    let team = rig.team.clone();
    let p = view(&rig, None);
    let c = cancel.clone();
    let run = tokio::spawn(async move { team.run_plan_as(plan, &p, c).await });
    reached.wait().await;
    cancel.cancel();
    let run = tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(run.status, Status::Stopped);
    assert_eq!(rig.factory.tasks(), ["first"]);
    assert_eq!(rig.team.get("halt/a").unwrap().status, Status::Stopped);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plan_tool_returns_headings_and_a_last_line() {
    let rig = Rig::new(TeamPolicy::default());
    answers(&rig, "draft", "D");
    answers(&rig, "check", "C");
    let (mut parent, provider) = rig.parent(
        vec![
            call(
                "",
                &[(
                    "p1",
                    "plan",
                    json!({"name": "demo", "nodes": [
                        {"id": "draft", "task": "draft"},
                        {"id": "check", "task": "check {deps.draft.text}", "deps": ["draft"]}
                    ]}),
                )],
            ),
            say("ok"),
        ],
        Budget::default(),
        None,
    );
    parent.run_turn("go", go()).await.unwrap();
    let text = &results(&provider.requests()[1])[0].1;
    let members = rig.team.members();
    let tokens: u64 = members.iter().map(|m| m.tokens_in).sum();
    let cost: u64 = members.iter().map(|m| m.cost_micro_usd).sum();
    let line = format!(
        "plan demo · done · 2 nodes · 0 retries · {} in · ${:.2}",
        govrun_core::tokens_k(tokens),
        cost as f64 / 1_000_000.0
    );
    assert_eq!(*text, format!("## draft\nD\n\n## check\nC\n\n{line}"));
    let notes: Vec<String> = rig
        .observer
        .all()
        .iter()
        .filter_map(|s| match s {
            Seen::Note(NoteKind::Guide, t) if t.starts_with("plan demo") => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(notes[0], "plan demo · 2 nodes · started");
    assert!(notes[1].starts_with("plan demo · done · $"));
    // Forwarded rows carry <plan>/<node>.
    assert!(rig.team.get("demo/check").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_router_follows_next_among_its_candidates_up_to_max_hops() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan(
        "route",
        vec![
            say("NEXT: fix REVISE"),
            say("NEXT: fix REVISE"),
            say("NEXT: fix"),
        ],
        Duration::ZERO,
    );
    answers(&rig, "fixing", "fixed");
    answers(&rig, "shipping", "shipped");
    let mut router = Node::new("triage", "route");
    router.next = vec!["fix".into(), "ship".into()];
    router.max_hops = 1;
    router.loop_to = Some(("triage".into(), 2));
    let plan = Graph::new(
        "desk",
        vec![
            router,
            Node::new("fix", "fixing"),
            Node::new("ship", "shipping"),
        ],
    );
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    let tasks = rig.factory.tasks();
    assert_eq!(
        tasks.iter().filter(|t| *t == "fixing").count(),
        1,
        "{tasks:?}"
    );
    assert!(!tasks.iter().any(|t| t == "shipping"));

    // A pick outside the candidates runs nothing.
    let rig = Rig::new(TeamPolicy::default());
    answers(&rig, "route", "NEXT: elsewhere");
    let mut router = Node::new("triage", "route");
    router.next = vec!["fix".into()];
    router.max_hops = 3;
    let plan = Graph::new("desk", vec![router, Node::new("fix", "fixing")]);
    rig.team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(rig.factory.tasks(), ["route"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn consensus_builds_voters_and_a_judge_that_reads_them_all() {
    let rig = Rig::new(TeamPolicy::default());
    answers(&rig, "vote", "yes");
    let plan = Graph::consensus(
        "poll",
        Role::default(),
        "vote",
        3,
        Node::new("judge", "decide:\n{deps.*.text}"),
    );
    assert_eq!(plan.nodes.len(), 4);
    assert_eq!(plan.nodes[3].deps, ["voter-1", "voter-2", "voter-3"]);
    rig.team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(
        rig.factory.tasks().last().unwrap(),
        "decide:\n## voter-1\nyes\n\n## voter-2\nyes\n\n## voter-3\nyes"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_waits_for_room_held_by_other_members() {
    let rig = Rig::new(TeamPolicy {
        max_concurrent: 1,
        ..TeamPolicy::default()
    });
    rig.factory
        .plan("other", vec![say("other done")], Duration::from_millis(150));
    rig.team
        .spawn(
            govrun_team::SpawnInput {
                task: "other".into(),
                ..Default::default()
            },
            &view(&rig, None),
        )
        .unwrap();
    let plan = Graph::new("later", vec![Node::new("a", "mine")]);
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    assert_eq!(rig.factory.tasks(), ["other", "mine"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_with_no_room_under_its_own_parent_fails() {
    let rig = Rig::new(TeamPolicy {
        max_concurrent: 1,
        ..TeamPolicy::default()
    });
    // The caller is a member holding the only place; the plan runs under it.
    let hold = Arc::new(tokio::sync::Barrier::new(2));
    rig.factory.plan_with(
        "caller",
        Plan {
            replies: vec![say("done")],
            barrier: Some(hold.clone()),
            ..Plan::default()
        },
    );
    let caller = rig
        .team
        .spawn(
            govrun_team::SpawnInput {
                task: "caller".into(),
                ..Default::default()
            },
            &view(&rig, None),
        )
        .unwrap();
    let mut p = view(&rig, None);
    p.id = caller.id;
    p.depth = 1;
    let plan = Graph::new("inner", vec![Node::new("a", "x")]);
    let run = rig.team.run_plan_as(plan, &p, go()).await.unwrap();
    assert_eq!(run.status, Status::Failed);
    assert!(
        run.error
            .as_deref()
            .unwrap()
            .starts_with("no capacity: nothing of this plan could start"),
        "{:?}",
        run.error
    );
    hold.wait().await;
    rig.team.wait(&[], &go()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retried_worker_keeps_its_item() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan_with(
        "handle a",
        Plan {
            boom: true,
            ..Plan::default()
        },
    );
    answers(&rig, "handle a\n\nThe previous attempt failed", "ok a");
    answers(&rig, "handle b", "ok b");
    let mut plan = Graph::swarm(
        "sweep",
        Role::default(),
        "handle {item}",
        vec!["a".into(), "b".into()],
        None,
    );
    plan.nodes[0].retries = 1;
    let run = rig
        .team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert_eq!(run.status, Status::Done);
    let tasks = rig.factory.tasks();
    assert_eq!(tasks.len(), 3);
    assert!(
        tasks.iter().filter(|t| t.starts_with("handle a")).count() == 2,
        "{tasks:?}"
    );
    assert!(tasks.iter().any(|t| t == "handle b"));
}

#[tokio::test(flavor = "multi_thread")]
async fn swarm_workers_always_lease_and_never_bash_or_run_apart() {
    let rig = Rig::writer(TeamPolicy::default());
    let plan = Graph::swarm(
        "s",
        Role::default(),
        "look at {item}",
        vec!["x".into()],
        None,
    );
    assert!(plan.nodes[0].lease, "default tools lease too");
    rig.team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    assert!(rig.factory.specs()[0].lease.is_some());

    let bash = Role {
        tools: vec!["read".into(), "bash".into()],
        ..Role::default()
    };
    let e = Graph::swarm("s", bash, "{item}", vec!["x".into()], None)
        .check_shape()
        .unwrap_err();
    assert!(e.to_string().contains("cannot have bash"), "{e}");
    let apart = Role {
        mode: govrun_team::Mode::Session,
        ..Role::default()
    };
    let e = Graph::swarm("s", apart, "{item}", vec!["x".into()], None)
        .check_shape()
        .unwrap_err();
    assert!(e.to_string().contains("must run inline"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_blocked_plans_do_not_wait_on_each_other() {
    let rig = Rig::new(TeamPolicy {
        max_concurrent: 2,
        ..TeamPolicy::default()
    });
    // Both children reach their first call before either asks for a plan.
    let both = Arc::new(tokio::sync::Barrier::new(2));
    for t in ["c1", "c2"] {
        rig.factory.plan_with(
            t,
            Plan {
                replies: vec![
                    call(
                        "",
                        &[(
                            "p",
                            "plan",
                            json!({"name": format!("{t}-plan"), "nodes": [{"id": "n", "task": "inner"}]}),
                        )],
                    ),
                    say("child done"),
                ],
                barrier: Some(both.clone()),
                ..Plan::default()
            },
        );
    }
    answers(&rig, "inner", "inner done");
    for t in ["c1", "c2"] {
        rig.team
            .spawn(
                govrun_team::SpawnInput {
                    task: t.into(),
                    tools: Some(vec!["read".into(), "plan".into()]),
                    ..Default::default()
                },
                &view(&rig, None),
            )
            .unwrap();
    }
    let rows = tokio::time::timeout(Duration::from_secs(30), rig.team.wait(&[], &go()))
        .await
        .expect("no deadlock");
    assert!(rows.iter().all(|m| m.status == Status::Done));
    // Wait for the rest (a plan node started once the other child ended).
    tokio::time::timeout(Duration::from_secs(30), rig.team.wait(&[], &go()))
        .await
        .unwrap();
    let outcomes: Vec<String> = ["agent-1", "agent-2"]
        .iter()
        .map(|n| results(&rig.factory.provider(n).requests()[1])[0].1.clone())
        .collect();
    assert!(
        outcomes.iter().any(|o| o.contains("error: no capacity")),
        "{outcomes:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_waiting_plan_leaves_no_stale_waiter() {
    let rig = Rig::new(TeamPolicy {
        max_concurrent: 2,
        ..TeamPolicy::default()
    });
    let hold_x = Arc::new(tokio::sync::Barrier::new(2));
    let hold_m = Arc::new(tokio::sync::Barrier::new(2));
    for (t, b) in [("x", &hold_x), ("m", &hold_m)] {
        rig.factory.plan_with(
            t,
            Plan {
                replies: vec![say("done")],
                barrier: Some(b.clone()),
                ..Plan::default()
            },
        );
    }
    let spawn = |t: &str| {
        rig.team
            .spawn(
                govrun_team::SpawnInput {
                    task: t.into(),
                    ..Default::default()
                },
                &view(&rig, None),
            )
            .unwrap()
    };
    let x = spawn("x");
    let m = spawn("m");
    let under = |id| {
        let mut p = view(&rig, None);
        p.id = id;
        p.depth = 1;
        p.gate = Some(Arc::new(Gate::new(
            Policy::default(),
            govrun_govern::Mode::Observe,
            &rig.ws,
            id,
            Box::new(rig.audit.clone()),
        )));
        p
    };
    // A plan under x blocks (the team is full) and its future is dropped.
    let px = under(x.id);
    let blocked = rig.team.run_plan_as(
        Graph::new("first", vec![Node::new("a", "later")]),
        &px,
        go(),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), blocked)
            .await
            .is_err()
    );
    // A plan under m still counts x as able to free a place: it waits, and
    // runs once x ends.
    let team = rig.team.clone();
    let p = under(m.id);
    let second = tokio::spawn(async move {
        team.run_plan_as(
            Graph::new("second", vec![Node::new("a", "later")]),
            &p,
            go(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!second.is_finished(), "waits instead of failing");
    hold_x.wait().await;
    let run = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(run.status, Status::Done, "{:?}", run.error);
    hold_m.wait().await;
    rig.team.wait(&[], &go()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_runs_inside_a_swarm_worker() {
    let rig = Rig::new(TeamPolicy {
        max_depth: 3,
        ..TeamPolicy::default()
    });
    rig.factory.plan(
        "handle",
        vec![
            call(
                "",
                &[(
                    "p",
                    "plan",
                    json!({"name": "inner", "nodes": [{"id": "n", "task": "inner step"}]}),
                )],
            ),
            say("worker done"),
        ],
        Duration::ZERO,
    );
    answers(&rig, "inner step", "stepped");
    let role = Role {
        tools: vec!["read".into(), "plan".into()],
        ..Role::default()
    };
    let plan = Graph::swarm(
        "outer",
        role,
        "handle {item}",
        vec!["a".into(), "b".into()],
        None,
    );
    let run = tokio::time::timeout(
        Duration::from_secs(30),
        rig.team.run_plan_as(plan, &view(&rig, None), go()),
    )
    .await
    .expect("no hang")
    .unwrap();
    assert_eq!(run.status, Status::Done, "{:?}", run.error);
    let inner: Vec<_> = rig
        .team
        .members()
        .into_iter()
        .filter(|m| m.name.starts_with("inner/"))
        .collect();
    assert_eq!(inner.len(), 2);
    assert!(
        inner
            .iter()
            .all(|m| m.status == Status::Done && m.depth == 2)
    );
    let text = results(&rig.factory.provider("outer/worker-1").requests()[1])[0]
        .1
        .clone();
    assert!(text.starts_with("## n\nstepped"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leased_worker_cannot_patch_outside_its_lease() {
    let rig = Rig::writer(TeamPolicy::default());
    std::fs::write(rig.ws.join("a.rs"), "a\n").unwrap();
    std::fs::write(rig.ws.join("c.rs"), "c\n").unwrap();
    rig.factory.plan(
        "patch",
        vec![
            call("", &[("l1", "agent_lease", json!({"paths": ["a.rs"]}))]),
            call(
                "",
                &[(
                    "p1",
                    "patch",
                    json!({"edits": [
                        {"path": "a.rs", "old": "a", "new": "a1"},
                        {"path": "c.rs", "old": "c", "new": "c1"},
                    ]}),
                )],
            ),
            say("done"),
        ],
        Duration::ZERO,
    );
    let role = Role {
        tools: vec!["read".into(), "patch".into()],
        ..Role::default()
    };
    let plan = Graph::swarm("solo", role, "patch {item}", vec!["a".into()], None);
    rig.team
        .run_plan_as(plan, &view(&rig, None), go())
        .await
        .unwrap();
    let reqs = rig.factory.provider("solo/worker-1").requests();
    let refused = &results(&reqs[2])[0].1;
    assert!(
        refused.contains("lease ") && refused.contains("c.rs"),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(rig.ws.join("a.rs")).unwrap(), "a\n");
    assert_eq!(std::fs::read_to_string(rig.ws.join("c.rs")).unwrap(), "c\n");
}
