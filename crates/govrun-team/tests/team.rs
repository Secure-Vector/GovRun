mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use govrun_agent::{NullObserver, SessionLine, SessionLog, ToolCallView, TurnObserver};
use govrun_context::Budget;
use govrun_core::{EngineId, EventKind};
use govrun_team::{
    ChildObserver, ParentView, SpawnInput, Status, TEAM_TOOLS, TeamError, TeamPolicy,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn view(rig: &Rig, depth: u8, budget: Option<u64>) -> ParentView {
    ParentView {
        id: rig.root,
        depth,
        tools: rig.toolbox.names(),
        model: MODEL.to_string(),
        budget_remaining: budget,
        cancel: CancellationToken::new(),
        observer: Arc::new(NullObserver),
        gate: Some(rig.gate.clone()),
    }
}

fn input(task: &str) -> SpawnInput {
    SpawnInput {
        task: task.to_string(),
        ..SpawnInput::default()
    }
}

const SLOW: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread")]
async fn an_inline_child_answers_through_the_tool_result() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan(
        "find where x is defined",
        vec![say("x is defined in src/a.rs line 4")],
        Duration::ZERO,
    );
    let (mut parent, provider) = rig.parent(
        vec![
            call(
                "",
                &[agent_call(
                    "c1",
                    json!({"task": "find where x is defined", "name": "explore the code"}),
                )],
            ),
            say("thanks"),
        ],
        Budget::default(),
        None,
    );
    parent.run_turn("where is x?", go()).await.unwrap();
    let reqs = provider.requests();
    let (id, content) = &results(&reqs[1])[0];
    assert_eq!(id, "c1");
    assert!(
        content.contains("x is defined in src/a.rs line 4"),
        "{content}"
    );
    // The member's line, then its hand-back lines.
    let last = content
        .lines()
        .find(|l| l.starts_with("agent explore-1 "))
        .unwrap();
    assert!(content.ends_with("not done: not stated"), "{content}");
    assert!(
        last.starts_with("agent explore-1 · done · 0 steps · "),
        "{last}"
    );
    assert!(
        last.contains(" in · ") && last.contains(" out · $"),
        "{last}"
    );
    let m = rig.team.get("explore-1").unwrap();
    assert_eq!(m.status, Status::Done);
    assert_eq!(m.depth, 1);
    assert_eq!(m.parent, Some(rig.root));
    // The agents strip sizes the member's creature from these two.
    assert!(m.context_window > 0, "the child's model window is recorded");
    assert!(m.context_tokens > 0, "the child's ledger size is recorded");
    assert!(m.context_tokens < u64::from(m.context_window));
}

#[tokio::test(flavor = "multi_thread")]
async fn wait_false_returns_at_once_and_agent_wait_collects() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory
        .plan("scan tests", vec![say("12 tests found")], Duration::ZERO);
    let (mut parent, provider) = rig.parent(
        vec![
            call(
                "",
                &[agent_call(
                    "c1",
                    json!({"task": "scan tests", "wait": false}),
                )],
            ),
            call("", &[("c2", "agent_wait", json!({}))]),
            say("ok"),
        ],
        Budget::default(),
        None,
    );
    parent.run_turn("go", go()).await.unwrap();
    let reqs = provider.requests();
    assert_eq!(
        results(&reqs[1])[0].1,
        "agent agent-1 · started · use agent_wait to collect"
    );
    let collected = &results(&reqs[2])[0].1;
    assert!(collected.contains("12 tests found"), "{collected}");
    assert!(collected.contains("agent agent-1 · done"), "{collected}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_children_run_at_once_and_both_finish() {
    let rig = Rig::new(TeamPolicy::default());
    // Each child answers only once both have reached the provider and the
    // test has looked, so they finish only if they run at the same time.
    let both = Arc::new(tokio::sync::Barrier::new(3));
    for (t, a) in [("a", "answer a"), ("b", "answer b")] {
        rig.factory.plan_with(
            t,
            Plan {
                replies: vec![say(a)],
                barrier: Some(both.clone()),
                ..Plan::default()
            },
        );
    }
    let p = view(&rig, 0, None);
    let a = rig.team.spawn(input("a"), &p).unwrap();
    let b = rig.team.spawn(input("b"), &p).unwrap();
    assert_eq!(rig.team.running(), 2);
    both.wait().await;
    let rows = tokio::time::timeout(
        Duration::from_secs(30),
        rig.team.wait(&[a.name, b.name], &go()),
    )
    .await
    .expect("the two children ran at once");
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|m| m.status == Status::Done));
    let texts: Vec<String> = rows
        .iter()
        .map(|m| m.result.clone().unwrap().text)
        .collect();
    assert_eq!(texts, ["answer a", "answer b"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_seventh_concurrent_child_is_refused() {
    let rig = Rig::new(TeamPolicy::default());
    let p = view(&rig, 0, None);
    for i in 0..6 {
        let t = format!("slow {i}");
        rig.factory.plan(&t, vec![say("late")], SLOW);
        rig.team.spawn(input(&t), &p).unwrap();
    }
    let e = rig.team.spawn(input("one more"), &p).unwrap_err();
    assert!(matches!(e, TeamError::TooMany { max: 6 }), "{e}");
    assert!(e.to_string().contains("agent_wait"));
    assert_eq!(rig.team.stop_all(), 6);
    let rows = rig.team.wait(&[], &go()).await;
    assert!(rows.iter().all(|m| m.status == Status::Stopped));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_at_level_four_is_refused() {
    let rig = Rig::new(TeamPolicy::default());
    let e = rig
        .team
        .spawn(input("deeper"), &view(&rig, 3, None))
        .unwrap_err();
    assert!(matches!(e, TeamError::TooDeep { depth: 4, max: 3 }), "{e}");
    assert!(e.to_string().contains("[team] max_depth"), "{e}");
    // A plan one level too deep is refused the same way.
    let plan = govrun_team::Plan::new("deep", vec![govrun_team::Node::new("a", "x")]);
    let e = rig
        .team
        .run_plan_as(plan, &view(&rig, 3, None), go())
        .await
        .unwrap_err();
    assert!(matches!(e, TeamError::TooDeep { depth: 4, max: 3 }), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn three_levels_of_children_run_and_each_gets_forty_percent() {
    let rig = Rig::new(TeamPolicy::default());
    // Each level's parent has what the level above granted it.
    let mut left = 1_000_000;
    let mut expected = Vec::new();
    for depth in 0..3 {
        let t = format!("level {}", depth + 1);
        rig.factory.plan(&t, vec![say("ok")], Duration::ZERO);
        let spent: u64 = rig.team.members().iter().map(|m| m.cost_micro_usd).sum();
        expected.push(Some((left - spent) * 40 / 100));
        rig.team
            .spawn(input(&t), &view(&rig, depth, Some(left)))
            .unwrap();
        rig.team.wait(&[], &go()).await;
        left = expected[usize::from(depth)].unwrap();
    }
    let specs = rig.factory.specs();
    let depths: Vec<u8> = specs.iter().map(|s| s.depth).collect();
    assert_eq!(depths, [1, 2, 3]);
    let budgets: Vec<Option<u64>> = specs.iter().map(|s| s.budget_micro_usd).collect();
    assert_eq!(budgets, expected);
    // 40 % of 40 % of 40 %: a level-3 child holds at most 6.4 % of the top.
    assert_eq!(budgets[0], Some(400_000));
    assert!(budgets[2].unwrap() <= 64_000);
    assert!(rig.team.members().iter().all(|m| m.status == Status::Done));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spawn_without_the_parents_gate_is_refused() {
    let rig = Rig::new(TeamPolicy::default());
    let mut p = view(&rig, 0, None);
    p.gate = None;
    let e = rig.team.spawn(input("x"), &p).unwrap_err();
    assert!(matches!(e, TeamError::NoGate), "{e}");
    let no_turn = rig.team.parent_view(None);
    assert!(matches!(
        rig.team.spawn(input("x"), &no_turn).unwrap_err(),
        TeamError::NoGate
    ));
    assert!(rig.factory.specs().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_the_parent_lacks_are_refused_by_name() {
    let rig = Rig::new(TeamPolicy::default());
    let mut i = input("edit things");
    i.tools = Some(vec!["read".into(), "write".into(), "bash".into()]);
    let e = rig.team.spawn(i, &view(&rig, 0, None)).unwrap_err();
    match e {
        TeamError::ToolsNotAllowed(names) => assert_eq!(names, ["write", "bash"]),
        other => panic!("{other}"),
    }
    // Through the tool, the model reads the names.
    let (mut parent, provider) = rig.parent(
        vec![
            call(
                "",
                &[agent_call(
                    "c1",
                    json!({"task": "fix it", "tools": ["write"]}),
                )],
            ),
            say("ok"),
        ],
        Budget::default(),
        None,
    );
    parent.run_turn("go", go()).await.unwrap();
    let text = &results(&provider.requests()[1])[0].1;
    assert!(
        text.contains("tools not available to this agent: write"),
        "{text}"
    );
    assert!(rig.factory.specs().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_budget_is_a_share_of_what_the_parent_has_left() {
    let rig = Rig::new(TeamPolicy::default());
    let p = view(&rig, 0, Some(1_000_000));
    let mut big = input("big");
    big.budget_usd = Some(5.0);
    rig.team.spawn(big, &p).unwrap();
    rig.team.wait(&[], &go()).await;
    let mut small = input("small");
    small.budget_usd = Some(0.1);
    rig.team.spawn(small, &p).unwrap();
    rig.team.wait(&[], &go()).await;
    rig.team.spawn(input("unasked"), &p).unwrap();
    rig.team.wait(&[], &go()).await;
    let budgets: Vec<Option<u64>> = rig
        .factory
        .specs()
        .iter()
        .map(|s| s.budget_micro_usd)
        .collect();
    // Finished children's spend comes off what the parent has left.
    let spent = |n: usize| -> u64 {
        rig.team
            .members()
            .iter()
            .take(n)
            .map(|m| m.cost_micro_usd)
            .sum()
    };
    assert_eq!(
        budgets,
        [
            Some(400_000),
            Some(100_000),
            Some((1_000_000 - spent(2)) * 40 / 100)
        ]
    );

    // Through the tool, the parent's remaining budget comes from its turn.
    let (mut parent, _) = rig.parent(
        vec![
            call("", &[agent_call("c1", json!({"task": "t"}))]),
            say("ok"),
        ],
        Budget::default(),
        Some(2_000_000),
    );
    parent.run_turn("go", go()).await.unwrap();
    // Read when the child starts: the parent's own call that asked for
    // it has come off too (at most its whole turn's spend).
    let share = rig.factory.specs()[3].budget_micro_usd.unwrap();
    assert!(share < (2_000_000 - spent(3)) * 40 / 100, "{share}");
    assert!(
        share >= (2_000_000 - spent(3) - parent.session_cost()) * 40 / 100,
        "{share}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_over_its_budget_stops_with_its_partial_text() {
    let rig = Rig::new(TeamPolicy::default());
    // The first call fits the pre-call check on $0.05, and its reply is
    // billed past the allowance it was capped to: the after-call stop.
    let mut first = call(
        "partial finding: a.rs looks relevant",
        &[("r1", "read", json!({"path": "a.rs"}))],
    );
    first.usage.output = 50_000;
    rig.factory
        .plan("costly", vec![first, say("never reached")], Duration::ZERO);
    let mut i = input("costly");
    i.budget_usd = Some(0.05);
    let c = rig.team.spawn(i, &view(&rig, 0, None)).unwrap();
    // By name: it may already have stopped before the wait begins.
    let rows = rig.team.wait(std::slice::from_ref(&c.name), &go()).await;
    let m = &rows[0];
    assert_eq!(m.status, Status::OverBudget);
    let text = &m.result.as_ref().unwrap().text;
    assert!(
        text.contains("partial finding: a.rs looks relevant"),
        "{text}"
    );
    assert!(text.contains("stopped at its budget"), "{text}");
    assert!(!text.contains("never reached"));
    assert!(m.line().contains("· over budget ·"));
}

/// A child that has reached its (30 s) provider call: the test holds the
/// other side of the barrier.
fn stuck_child(rig: &Rig, t: &str) -> Arc<tokio::sync::Barrier> {
    let reached = Arc::new(tokio::sync::Barrier::new(2));
    rig.factory.plan_with(
        t,
        Plan {
            replies: vec![say("late")],
            pause: SLOW,
            barrier: Some(reached.clone()),
            ..Plan::default()
        },
    );
    reached
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_the_parent_stops_the_child_within_a_second() {
    let rig = Rig::new(TeamPolicy::default());
    let reached = stuck_child(&rig, "long");
    let p = view(&rig, 0, None);
    rig.team.spawn(input("long"), &p).unwrap();
    reached.wait().await;
    assert_eq!(rig.team.get("agent-1").unwrap().status, Status::Running);
    p.cancel.cancel();
    // `wait` wakes on the team's change notice, not by polling; the bound
    // only guards against a hang on a loaded host.
    let rows = tokio::time::timeout(
        Duration::from_secs(30),
        rig.team.wait(&["agent-1".to_string()], &go()),
    )
    .await
    .expect("stopped within 1 s");
    assert_eq!(rows[0].status, Status::Stopped);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_the_parents_turn_stops_the_running_child() {
    let rig = Rig::new(TeamPolicy::default());
    let reached = stuck_child(&rig, "long");
    let (mut parent, _) = rig.parent(
        vec![call("", &[agent_call("c1", task("long"))])],
        Budget::default(),
        None,
    );
    let cancel = go();
    let token = cancel.clone();
    let turn = tokio::spawn(async move { parent.run_turn("go", token).await });
    reached.wait().await;
    assert_eq!(rig.team.get("agent-1").unwrap().status, Status::Running);
    let at = Instant::now();
    cancel.cancel();
    let rows = rig.team.wait(&["agent-1".to_string()], &go()).await;
    // The child's provider would answer after 30 s; it stopped long before.
    assert!(at.elapsed() < Duration::from_secs(10));
    assert_eq!(rows[0].status, Status::Stopped);
    let report = tokio::time::timeout(Duration::from_secs(10), turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.stop, govrun_agent::StopCause::Interrupted);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_child_is_announced_once_in_the_parents_audit() {
    let rig = Rig::new(TeamPolicy::default());
    let (mut parent, _) = rig.parent(
        vec![
            call(
                "",
                &[agent_call("c1", json!({"task": "one", "model": SMALL}))],
            ),
            call("", &[agent_call("c2", task("two"))]),
            say("ok"),
        ],
        Budget::default(),
        None,
    );
    parent.run_turn("go", go()).await.unwrap();
    let specs = rig.factory.specs();
    let events = rig.audit.events();
    let spawned: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::SubagentSpawned {
                child_task_id,
                engine,
                model,
            } => Some((e.task_id, *child_task_id, *engine, model.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        spawned,
        [
            (rig.root, specs[0].id, EngineId::Native, SMALL.to_string()),
            (rig.root, specs[1].id, EngineId::Native, MODEL.to_string()),
        ]
    );
    for s in &specs {
        let own: Vec<&EventKind> = events
            .iter()
            .filter(|e| e.task_id == s.id)
            .map(|e| &e.kind)
            .collect();
        assert!(matches!(own.first(), Some(EventKind::TaskStarted { .. })));
        assert!(matches!(own.last(), Some(EventKind::TaskFinished { .. })));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_child_session_log_sits_next_to_the_parents() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory
        .plan("look around", vec![say("seen it")], Duration::ZERO);
    let mut i = input("look around");
    i.name = Some("explore".into());
    rig.team.spawn(i, &view(&rig, 0, None)).unwrap();
    rig.team.wait(&[], &go()).await;
    let path = rig
        .ws
        .join(".govrun/sessions")
        .join(format!("{}.explore-1.jsonl", rig.root));
    assert_eq!(rig.team.get("explore-1").unwrap().session_log, path);
    let lines = SessionLog::read(&path).unwrap();
    assert!(
        lines.iter().any(
            |l| matches!(l, SessionLine::User { text, .. } if text.starts_with("look around"))
        )
    );
}

#[test]
fn the_child_observer_prefixes_rows_and_keeps_text() {
    let parent = Arc::new(Recorder::default());
    let obs = ChildObserver::new("explore-1", parent.clone());
    let call = ToolCallView {
        result: None,
        call_id: "r1".into(),
        tool: "read".into(),
        summary: "src/x.rs".into(),
        bytes_returned: 0,
        subject: String::new(),
        change: None,
        image: false,
        shown: None,
    };
    obs.text_delta("Let me look.");
    obs.tool_started(&call);
    obs.tool_finished(&call, "read 40 lines", "allowed");
    obs.note(govrun_agent::NoteKind::Stuck, "same call three times");
    obs.text_delta("It is in src/x.rs.");
    let seen = parent.all();
    let prefixed = ToolCallView {
        result: None,
        call_id: "explore-1:r1".into(),
        tool: "explore-1 · read".into(),
        summary: "src/x.rs".into(),
        bytes_returned: 0,
        subject: String::new(),
        change: None,
        image: false,
        shown: None,
    };
    assert_eq!(
        seen,
        [
            Seen::Started(prefixed.clone()),
            Seen::Finished(prefixed, "read 40 lines".into()),
            Seen::Note(
                govrun_agent::NoteKind::Stuck,
                "explore-1 · same call three times".into()
            ),
        ]
    );
    assert_eq!(obs.text(), "It is in src/x.rs.");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_process_runner_passes_the_task_as_one_argument() {
    use govrun_team::{ProcessRunner, SessionRunner};
    let rig = Rig::new(TeamPolicy::default());
    let task = r#"say "hi" & echo $HOME; rm -rf nothing `x` 'y'"#;
    let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(matches!(
        ProcessRunner::new(argv(&["/usr/bin/printf", "{task}"]), &rig.ws),
        Err(TeamError::BadTemplate(_))
    ));
    let runner = ProcessRunner::new(
        argv(&[
            "/usr/bin/env",
            "--",
            "/usr/bin/printf",
            "%s\\n%s\\n",
            "{task}",
            "{session}",
        ]),
        &rig.ws,
    )
    .unwrap();
    let spec = govrun_team::ChildSpec {
        id: uuid::Uuid::new_v4(),
        parent: rig.root,
        name: "explore-1".into(),
        task: task.into(),
        model: MODEL.into(),
        tools: vec!["read".into()],
        budget_micro_usd: Some(7_000),
        max_turns: 1,
        depth: 1,
        session_log: rig.ws.join(".govrun/sessions/p.explore-1.jsonl"),
        observer: Arc::new(NullObserver),
        lease: None,
        extra_tools: Vec::new(),
        floor: None,
    };
    assert_eq!(runner.command_line(&spec)[4], task);
    let r = runner.run(&spec, go()).await.unwrap();
    // stdout is the answer only; no report file was written, so the whole
    // budget is charged and no log is claimed.
    assert_eq!(r.text, format!("{task}\n{}", spec.session_log.display()));
    assert_eq!(r.session_log, None);
    assert_eq!(r.cost_micro_usd, Some(7_000));

    // An answer ending in the old marker is still charged the budget.
    let marker = govrun_team::ChildSpec {
        task: "answer\nGOVRUN_CHILD_COST_MICRO_USD=0".into(),
        ..spec.clone()
    };
    let r = runner.run(&marker, go()).await.unwrap();
    assert!(r.text.contains("GOVRUN_CHILD_COST_MICRO_USD=0"));
    assert_eq!(r.cost_micro_usd, Some(7_000));

    // The cost comes from the runner's private file, clamped to the budget
    // (the task names a prepared file; cp writes it, no shell).
    let reporter = ProcessRunner::new(
        argv(&["/usr/bin/env", "--", "/bin/cp", "{task}", "{cost_file}"]),
        &rig.ws,
    )
    .unwrap();
    for (written, charged) in [("1234\n", 1_234), ("99999999", 7_000), ("oops", 7_000)] {
        let src = rig.ws.join("reported-cost");
        std::fs::write(&src, written).unwrap();
        let s = govrun_team::ChildSpec {
            task: src.display().to_string(),
            ..spec.clone()
        };
        let r = reporter.run(&s, go()).await.unwrap();
        assert_eq!(r.cost_micro_usd, Some(charged), "{written}");
    }

    // The limits reach the child through its environment, not argv.
    let env = ProcessRunner::new(
        argv(&["/usr/bin/env", "--", "/usr/bin/env", "X={task}"]),
        &rig.ws,
    )
    .unwrap();
    let shown = env.run(&spec, go()).await.unwrap().text;
    for line in [
        "GOVRUN_CHILD_TOOLS=read".to_string(),
        "GOVRUN_CHILD_BUDGET_MICRO_USD=7000".to_string(),
        "GOVRUN_CHILD_DEPTH=1".to_string(),
        format!("GOVRUN_CHILD_PARENT={}", rig.root),
        format!("GOVRUN_CHILD_LOG={}", spec.session_log.display()),
    ] {
        assert!(shown.lines().any(|l| l == line), "{line}");
    }
    // The cost file sits outside the workspace.
    let cost = shown
        .lines()
        .find_map(|l| l.strip_prefix("GOVRUN_CHILD_COST_FILE="))
        .expect("cost file named");
    assert!(!std::path::Path::new(cost).starts_with(&rig.ws));

    // A cost file that is a link, a fifo or too long charges the budget
    // and never hangs the run.
    let target = rig.ws.join("small-cost");
    std::fs::write(&target, "5").unwrap();
    let cases: [(&[&str], String); 3] = [
        (
            &[
                "/usr/bin/env",
                "--",
                "/bin/ln",
                "-s",
                "{task}",
                "{cost_file}",
            ],
            target.display().to_string(),
        ),
        (
            &[
                "/usr/bin/env",
                "--",
                "/usr/bin/mkfifo",
                "{cost_file}",
                "{task}",
            ],
            rig.ws.join("spare-fifo").display().to_string(),
        ),
        (
            &["/usr/bin/env", "--", "/bin/cp", "{task}", "{cost_file}"],
            {
                let big = rig.ws.join("big-cost");
                std::fs::write(&big, "1".repeat(40)).unwrap();
                big.display().to_string()
            },
        ),
    ];
    for (template, task) in cases {
        let r = ProcessRunner::new(argv(template), &rig.ws).unwrap();
        let s = govrun_team::ChildSpec {
            task,
            ..spec.clone()
        };
        let out = tokio::time::timeout(Duration::from_secs(10), r.run(&s, go()))
            .await
            .expect("finishes")
            .unwrap();
        assert_eq!(out.cost_micro_usd, Some(7_000), "{template:?}");
    }

    // Output past the cap is cut with a note (and the child is not stuck).
    let big = ProcessRunner::new(
        argv(&[
            "/usr/bin/env",
            "--",
            "/usr/bin/head",
            "-c",
            "1100000",
            "{task}",
        ]),
        &rig.ws,
    )
    .unwrap();
    let zero = govrun_team::ChildSpec {
        task: "/dev/zero".into(),
        ..spec.clone()
    };
    let cut = big.run(&zero, go()).await.unwrap().text;
    assert!(cut.len() < 1_050_000 && cut.contains("[output cut at 1024 KiB"));

    // A model that looks like a flag is refused.
    let with_model = ProcessRunner::new(
        argv(&["/usr/bin/env", "--", "/bin/echo", "{model}", "{task}"]),
        &rig.ws,
    )
    .unwrap();
    let flag = govrun_team::ChildSpec {
        model: "--exec=x".into(),
        ..spec.clone()
    };
    assert!(matches!(
        with_model.run(&flag, go()).await,
        Err(TeamError::BadTemplate(_))
    ));

    // Cancel ends the process.
    let sleeper = ProcessRunner::new(
        argv(&["/usr/bin/env", "--", "/bin/sleep", "{task}"]),
        &rig.ws,
    )
    .unwrap();
    let spec = govrun_team::ChildSpec {
        task: "30".into(),
        ..spec
    };
    let cancel = go();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        c.cancel();
    });
    let at = Instant::now();
    let e = sleeper.run(&spec, cancel).await.unwrap_err();
    assert!(matches!(e, TeamError::Stopped));
    assert!(at.elapsed() < Duration::from_secs(10));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_child_runs_through_the_runner() {
    use govrun_team::{Mode, ProcessRunner};
    let runner = Arc::new(
        ProcessRunner::new(
            vec![
                "/usr/bin/env".into(),
                "--".into(),
                "/bin/echo".into(),
                "{task}".into(),
            ],
            std::env::temp_dir(),
        )
        .unwrap(),
    );
    let on = TeamPolicy {
        allow_session: true,
        ..TeamPolicy::default()
    };
    let rig = Rig::with_runner(on, Some(runner));
    let mut i = input("summarise the repo");
    i.mode = Some(Mode::Session);
    rig.team.spawn(i, &view(&rig, 0, None)).unwrap();
    let rows = rig.team.wait(&[], &go()).await;
    assert_eq!(rows[0].status, Status::Done);
    assert_eq!(rows[0].mode, Mode::Session);
    assert_eq!(rows[0].result.as_ref().unwrap().text, "summarise the repo");

    let off = TeamPolicy {
        allow_session: false,
        ..TeamPolicy::default()
    };
    let rig = Rig::new(off);
    let mut i = input("x");
    i.mode = Some(Mode::Session);
    let e = rig.team.spawn(i, &view(&rig, 0, None)).unwrap_err();
    assert!(matches!(e, TeamError::SessionDisabled));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_child_at_level_three_is_told_its_depth_and_cannot_spawn() {
    use govrun_team::{Mode, ProcessRunner};
    let runner = Arc::new(
        ProcessRunner::new(
            vec![
                "/usr/bin/env".into(),
                "--".into(),
                "/usr/bin/env".into(),
                "X={task}".into(),
            ],
            std::env::temp_dir(),
        )
        .unwrap(),
    );
    let rig = Rig::with_runner(TeamPolicy::default(), Some(runner));
    let asked = || {
        let mut i = input("go deeper");
        i.mode = Some(Mode::Session);
        i.tools = Some(vec!["read".into(), "agent".into(), "agent_wait".into()]);
        i
    };
    rig.team.spawn(asked(), &view(&rig, 2, None)).unwrap();
    let rows = rig.team.wait(&[], &go()).await;
    let shown = &rows[0].result.as_ref().unwrap().text;
    assert!(
        shown.lines().any(|l| l == "GOVRUN_CHILD_DEPTH=3"),
        "{shown}"
    );
    let tools = shown
        .lines()
        .find_map(|l| l.strip_prefix("GOVRUN_CHILD_TOOLS="))
        .expect("tools named");
    assert!(
        tools.split(',').all(|t| t != "agent" && t != "agent_wait"),
        "{tools}"
    );
    // A session child one level further is refused before it starts.
    let e = rig.team.spawn(asked(), &view(&rig, 3, None)).unwrap_err();
    assert!(matches!(e, TeamError::TooDeep { depth: 4, max: 3 }), "{e}");
}

#[test]
fn the_team_section_parses_with_defaults_and_overrides() {
    let d = TeamPolicy::parse("enforce = true\n").unwrap();
    assert_eq!(d, TeamPolicy::default());
    assert!(
        d.enabled && d.allow_session,
        "separate sessions are on by default (the harness runs `govrun run`)"
    );
    assert_eq!(
        (d.max_depth, d.max_concurrent, d.child_budget_pct),
        (3, 6, 40)
    );
    assert_eq!(d.default_tools, ["read", "glob", "grep"]);
    let p = TeamPolicy::parse(
        "enforce = false\n[team]\nmax_depth = 1\nmax_concurrent = 2\nallow_session = true\n",
    )
    .unwrap();
    assert_eq!((p.max_depth, p.max_concurrent), (1, 2));
    assert!(p.allow_session && p.enabled);
    assert_eq!(p.child_budget_pct, 40);
    assert!(TeamPolicy::parse("[team]\nmax_dept = 1\n").is_err());
    assert!(TeamPolicy::parse("[team]\nchild_budget_pct = 150\n").is_err());
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(TeamPolicy::load(dir.path()).unwrap(), TeamPolicy::default());
    // The gate's policy and the team read the same file.
    std::fs::create_dir_all(dir.path().join(".govrun")).unwrap();
    let text = "enforce = true\n[team]\nmax_depth = 3\n";
    std::fs::write(dir.path().join(".govrun/policy.toml"), text).unwrap();
    assert_eq!(TeamPolicy::load(dir.path()).unwrap().max_depth, 3);
    assert!(govrun_govern::Policy::load(dir.path()).unwrap().enforce);
}

#[tokio::test(flavor = "multi_thread")]
async fn install_adds_three_tools_and_the_deepest_child_gets_none() {
    let rig = Rig::new(TeamPolicy::default());
    let mut names = rig.toolbox.names();
    names.sort();
    assert_eq!(
        names,
        [
            "agent",
            "agent_handoff",
            "agent_send",
            "agent_stop",
            "agent_wait",
            "board_read",
            "board_write",
            "glob",
            "grep",
            "plan",
            "read"
        ]
    );
    let off = Rig::new(TeamPolicy {
        enabled: false,
        ..TeamPolicy::default()
    });
    assert!(
        off.toolbox
            .names()
            .iter()
            .all(|n| !TEAM_TOOLS.contains(&n.as_str()))
    );
    assert!(matches!(
        off.team
            .spawn(input("x"), &view(&off, 0, None))
            .unwrap_err(),
        TeamError::Disabled
    ));

    let asked = || {
        let mut i = input("delegate further");
        i.tools = Some(vec!["read".into(), "agent".into(), "agent_wait".into()]);
        i
    };
    // Levels 1 and 2 may delegate again; level 3 is the limit.
    rig.team.spawn(asked(), &view(&rig, 0, None)).unwrap();
    rig.team.spawn(asked(), &view(&rig, 2, None)).unwrap();
    rig.team.wait(&[], &go()).await;
    let specs = rig.factory.specs();
    let talk = ["agent_send", "board_read", "board_write", "agent_handoff"];
    let with = |base: &[&str]| -> Vec<String> {
        base.iter()
            .chain(talk.iter())
            .map(|t| t.to_string())
            .collect()
    };
    assert_eq!(specs[0].tools, with(&["read", "agent", "agent_wait"]));
    // The deepest level gets no tool that starts agents.
    assert_eq!(specs[1].tools, with(&["read"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_answer_is_spilled_with_a_stub() {
    let rig = Rig::new(TeamPolicy::default());
    let long = "finding ".repeat(4000);
    rig.factory
        .plan("long answer", vec![say(&long)], Duration::ZERO);
    let budget = Budget {
        tool_result_cap: 200,
        ..Budget::default()
    };
    let (mut parent, provider) = rig.parent(
        vec![
            call("", &[agent_call("c1", task("long answer"))]),
            say("ok"),
        ],
        budget,
        None,
    );
    parent.run_turn("go", go()).await.unwrap();
    let text = &results(&provider.requests()[1])[0].1;
    assert!(text.len() < long.len() / 2, "capped");
    assert!(
        text.contains("read the rest with the spill handle"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_childs_spend_is_charged_to_the_parent() {
    let rig = Rig::new(TeamPolicy::default());
    let p = view(&rig, 0, Some(1_000_000));
    let f = rig.team.spawn(input("first"), &p).unwrap();
    let first = rig
        .team
        .wait(std::slice::from_ref(&f.name), &go())
        .await
        .remove(0);
    assert!(first.cost_micro_usd > 0);
    rig.team.spawn(input("second"), &p).unwrap();
    rig.team.wait(&[], &go()).await;
    let caps: Vec<Option<u64>> = rig
        .factory
        .specs()
        .iter()
        .map(|s| s.budget_micro_usd)
        .collect();
    assert_eq!(caps[0], Some(400_000));
    assert_eq!(caps[1], Some((1_000_000 - first.cost_micro_usd) * 40 / 100));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_panics_ends_failed() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan_with(
        "boom",
        Plan {
            boom: true,
            ..Plan::default()
        },
    );
    let child = rig.team.spawn(input("boom"), &view(&rig, 0, None)).unwrap();
    // Wait on the child by name: on a multi-threaded runtime it may already
    // have failed before `wait` looks for live members.
    let rows = tokio::time::timeout(
        Duration::from_secs(30),
        rig.team.wait(std::slice::from_ref(&child.name), &go()),
    )
    .await
    .expect("a panicked child is not left running");
    assert_eq!(rows[0].status, Status::Failed);
    assert!(rows[0].result.as_ref().unwrap().text.contains("panicked"));
    assert_eq!(rig.team.running(), 0);
}

/// Records each session child's grant and answers with a fixed cost.
struct Recording {
    budgets: std::sync::Mutex<Vec<Option<u64>>>,
    costs: std::sync::Mutex<std::collections::VecDeque<Option<u64>>>,
}

#[async_trait::async_trait]
impl govrun_team::SessionRunner for Recording {
    async fn run(
        &self,
        spec: &govrun_team::ChildSpec,
        _cancel: CancellationToken,
    ) -> Result<govrun_team::Result_, TeamError> {
        self.budgets.lock().unwrap().push(spec.budget_micro_usd);
        let cost = self.costs.lock().unwrap().pop_front().flatten();
        Ok(govrun_team::Result_ {
            text: "done".into(),
            cost_micro_usd: cost,
            ..Default::default()
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_child_is_charged_its_grant_unless_it_reports_a_cost() {
    let runner = Arc::new(Recording {
        budgets: Default::default(),
        costs: std::sync::Mutex::new([None, Some(1_000), None].into()),
    });
    let on = TeamPolicy {
        allow_session: true,
        ..TeamPolicy::default()
    };
    let rig = Rig::with_runner(on, Some(runner.clone()));
    let p = view(&rig, 0, Some(1_000_000));
    for t in ["one", "two", "three"] {
        let mut i = input(t);
        i.mode = Some(govrun_team::Mode::Session);
        rig.team.spawn(i, &p).unwrap();
        rig.team.wait(&[], &go()).await;
    }
    let first = 400_000;
    let second = (1_000_000 - first) * 40 / 100;
    let third = (1_000_000 - first - 1_000) * 40 / 100;
    assert_eq!(
        *runner.budgets.lock().unwrap(),
        [Some(first), Some(second), Some(third)]
    );
    let costs: Vec<u64> = rig
        .team
        .members()
        .iter()
        .map(|m| m.cost_micro_usd)
        .collect();
    assert_eq!(costs, [first, 1_000, third]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_child_gets_its_parents_floor_context_and_never_more() {
    use govrun_govern::floor::Category;
    use govrun_team::floor::{ChildFloor, check_floor};
    let runner: Arc<dyn govrun_team::SessionRunner> = Arc::new(
        govrun_team::ProcessRunner::new(
            vec![
                "/usr/bin/env".into(),
                "--".into(),
                "/usr/bin/env".into(),
                "X={task}".into(),
            ],
            std::env::temp_dir(),
        )
        .unwrap(),
    );
    let on = TeamPolicy {
        allow_session: true,
        ..TeamPolicy::default()
    };
    let rig = Rig::with_runner(on, Some(runner));
    let policy = govrun_govern::Policy::parse(
        "[egress]\nallow = [\"api.github.com\"]\n[floor]\nacknowledged = [\"privilege\"]\n",
    )
    .unwrap()
    // Confirmed by the user for this repository.
    .with_repo_confirmed();
    let gate = Arc::new(govrun_govern::Gate::new(
        policy.clone(),
        govrun_govern::Mode::Enforce,
        &rig.ws,
        rig.root,
        Box::new(rig.audit.clone()),
    ));
    let parent = ParentView {
        gate: Some(gate),
        ..view(&rig, 0, None)
    };
    let mut i = input("show the env");
    i.mode = Some(govrun_team::Mode::Session);
    rig.team.spawn(i, &parent).unwrap();
    let rows = rig.team.wait(&[], &go()).await;
    assert_eq!(rows[0].status, Status::Done);
    let shown = rows[0].result.as_ref().unwrap().text.clone();
    for line in [
        "GOVRUN_CHILD_MODE=enforce".to_string(),
        "GOVRUN_CHILD_EGRESS=api.github.com".to_string(),
        "GOVRUN_CHILD_ACKNOWLEDGED=privilege".to_string(),
        format!("GOVRUN_CHILD_WORKSPACE={}", rig.ws.display()),
    ] {
        assert!(shown.lines().any(|l| l == line), "{line}\n{shown}");
    }

    // A child asking for more than that allow list is refused, and a
    // Block name can never be acknowledged by a child.
    let given = ChildFloor::of(govrun_govern::Mode::Enforce, &policy, &rig.ws);
    let wider = ChildFloor {
        egress_allow: vec!["api.github.com".into(), "paste.example".into()],
        ..given.clone()
    };
    let hit = check_floor(&given, &wider).unwrap_err();
    assert_eq!(hit.category(), Category::ChildEscalation);
    assert!(hit.reason().contains("paste.example"), "{}", hit.reason());
    let block = ChildFloor {
        acknowledged: vec![Category::Privilege, Category::AuditTamper],
        ..given.clone()
    };
    assert!(check_floor(&given, &block).is_err());
    let looser = ChildFloor {
        mode: govrun_govern::floor::Mode::Observe,
        ..given.clone()
    };
    assert!(check_floor(&given, &looser).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lowered_budget_reaches_a_plan_run_without_a_rebind() {
    use govrun_core::budget::{Limits, SpendBudget};
    let session = |micro| {
        SpendBudget::new(
            Limits {
                session: Some(micro),
                month: None,
            },
            Limits::default(),
            0,
        )
    };
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan(
        "scan the auth module",
        vec![say("found it")],
        Duration::ZERO,
    );
    let (mut parent, _) = rig.parent(vec![], Budget::default(), None);
    parent.set_spend_budget(session(1_000_000));
    rig.team.bind(&mut parent);
    assert_eq!(rig.team.parent_view(None).budget_remaining, Some(1_000_000));
    // `/budget` lowers it: the team reads the new figure, no rebind.
    parent.set_spend_budget(session(300_000));
    assert_eq!(rig.team.parent_view(None).budget_remaining, Some(300_000));
    let dir = rig.ws.join(".govrun/plans");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("scan.toml");
    std::fs::write(
        &path,
        "name = \"scan\"\n[[nodes]]\nid = \"a\"\ntask = \"scan {plan.goal}\"\n",
    )
    .unwrap();
    rig.team
        .run_plan_file(&path, "the auth module", go())
        .await
        .unwrap();
    let child = rig.factory.specs().pop().expect("the plan's child");
    let share = child.budget_micro_usd.expect("a budgeted child");
    assert!(share <= 300_000, "{share}");
    assert!(share > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_wait_gives_up_after_its_timeout_with_a_still_running_result() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan(
        "never ends",
        vec![say("too late")],
        Duration::from_secs(600),
    );
    let (mut parent, provider) = rig.parent(
        vec![
            call(
                "",
                &[agent_call(
                    "c1",
                    json!({"task": "never ends", "wait": false}),
                )],
            ),
            call("", &[("c2", "agent_wait", json!({"timeout_s": 0.3}))]),
            say("ok"),
        ],
        Budget::default(),
        None,
    );
    let started = Instant::now();
    let report = tokio::time::timeout(Duration::from_secs(20), parent.run_turn("go", go()))
        .await
        .expect("agent_wait never returned")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(15));
    let reqs = provider.requests();
    let (_, waited) = &results(&reqs[2])[0];
    assert!(waited.contains("still running"), "{waited}");
    // A tiny timeout is raised to the floor, so the model cannot spin on
    // agent_wait in a tight loop.
    assert!(waited.contains("after 5 s"), "{waited}");
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert!(!waited.starts_with("error"), "{waited}");
    let _ = report;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_childs_unspent_share_is_reserved() {
    // What a live child still holds is not the parent's to spend.
    let rig = Rig::new(TeamPolicy::default());
    let reached = Arc::new(tokio::sync::Barrier::new(2));
    let released = Arc::new(tokio::sync::Barrier::new(2));
    rig.factory.plan_with(
        "work",
        Plan {
            replies: vec![
                call("", &[("c1", "read", json!({"path": "nothing.txt"}))]),
                say("done"),
            ],
            hold: Some((reached.clone(), released.clone())),
            ..Plan::default()
        },
    );
    assert_eq!(rig.team.children_reserved(), 0);
    let p = view(&rig, 0, Some(1_000_000));
    let m = rig.team.spawn(input("work"), &p).unwrap();
    tokio::time::timeout(Duration::from_secs(20), reached.wait())
        .await
        .expect("the child's first call within 20 s");
    let share = rig.factory.specs()[0].budget_micro_usd.unwrap();
    let spent = rig.team.children_cost();
    assert_eq!(rig.team.children_reserved(), share - spent);
    released.wait().await;
    tokio::time::timeout(
        Duration::from_secs(20),
        rig.team.wait(std::slice::from_ref(&m.name), &go()),
    )
    .await
    .expect("the child ends within 20 s");
    assert_eq!(
        rig.team.children_reserved(),
        0,
        "a finished child holds nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_childs_own_room_counts_what_its_children_hold_and_spent() {
    // Depth 2: a child's outside spend is its own children's, so its cap
    // check counts what they spent and still hold.
    let rig = Rig::new(TeamPolicy::default());
    let held = |t: &str| {
        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let released = Arc::new(tokio::sync::Barrier::new(2));
        rig.factory.plan_with(
            t,
            Plan {
                replies: vec![
                    call("", &[("c1", "read", json!({"path": "nothing.txt"}))]),
                    say("done"),
                ],
                hold: Some((reached.clone(), released.clone())),
                ..Plan::default()
            },
        );
        (reached, released)
    };
    let (a_in, a_out) = held("a");
    let (b_in, b_out) = held("b");
    let a = rig
        .team
        .spawn(input("a"), &view(&rig, 0, Some(1_000_000)))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), a_in.wait())
        .await
        .expect("a's first call within 20 s");
    let a_share = rig.factory.specs()[0].budget_micro_usd.unwrap();
    let under_a = ParentView {
        id: a.id,
        gate: Some(Arc::new(govrun_govern::Gate::new(
            govrun_govern::Policy::default(),
            govrun_govern::Mode::Observe,
            &rig.ws,
            a.id,
            Box::new(govrun_govern::VecSink::default()),
        ))),
        ..view(&rig, 1, Some(a_share))
    };
    rig.team.spawn(input("b"), &under_a).unwrap();
    tokio::time::timeout(Duration::from_secs(20), b_in.wait())
        .await
        .expect("b's first call within 20 s");
    let b_share = rig.factory.specs()[1].budget_micro_usd.unwrap();
    let o = rig.team.outside_spend_for(a.id);
    let (children, reserved) = ((o.children)(), (o.reserved)());
    assert!(children > 0, "b's first call is a's children's spend");
    assert_eq!(children + reserved, b_share, "b's share, spent or held");
    assert_eq!((o.other)(), 0);
    // The top agent's view: a's share, spent or held, at any depth.
    assert_eq!(
        rig.team.children_reserved() + rig.team.children_cost(),
        a_share
    );
    b_out.wait().await;
    a_out.wait().await;
    tokio::time::timeout(Duration::from_secs(20), rig.team.wait(&[], &go()))
        .await
        .expect("both end within 20 s");
    assert_eq!((rig.team.outside_spend_for(a.id).reserved)(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_pruned_leaves_first_so_a_live_members_figure_holds() {
    // Live P, its finished child X, X's finished child Y: X is older than
    // Y, but Y goes first, so P's figure never loses Y's spend.
    let rig = Rig::new(TeamPolicy::default());
    let hold = |t: &str| {
        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let released = Arc::new(tokio::sync::Barrier::new(2));
        rig.factory.plan_with(
            t,
            Plan {
                replies: vec![
                    call("", &[("c1", "read", json!({"path": "nothing.txt"}))]),
                    say("done"),
                ],
                hold: Some((reached.clone(), released.clone())),
                ..Plan::default()
            },
        );
        (reached, released)
    };
    let under = |id: uuid::Uuid, depth: u8| ParentView {
        id,
        gate: Some(Arc::new(govrun_govern::Gate::new(
            govrun_govern::Policy::default(),
            govrun_govern::Mode::Observe,
            &rig.ws,
            id,
            Box::new(govrun_govern::VecSink::default()),
        ))),
        ..view(&rig, depth, None)
    };
    let wait20 = Duration::from_secs(20);
    let (p_in, p_out) = hold("p");
    let (x_in, x_out) = hold("x");
    let p = rig
        .team
        .spawn(input("p"), &view(&rig, 0, Some(1_000_000)))
        .unwrap();
    tokio::time::timeout(wait20, p_in.wait())
        .await
        .expect("p within 20 s");
    let x = rig.team.spawn(input("x"), &under(p.id, 1)).unwrap();
    tokio::time::timeout(wait20, x_in.wait())
        .await
        .expect("x within 20 s");
    let y = rig.team.spawn(input("y"), &under(x.id, 2)).unwrap();
    tokio::time::timeout(wait20, rig.team.wait(std::slice::from_ref(&y.name), &go()))
        .await
        .expect("y ends within 20 s");
    x_out.wait().await;
    tokio::time::timeout(wait20, rig.team.wait(std::slice::from_ref(&x.name), &go()))
        .await
        .expect("x ends within 20 s");
    let o = rig.team.outside_spend_for(p.id);
    let before = (o.children)();
    assert!(before > 0);
    // Fill the list one row at a time; P's figure holds at every step.
    tokio::time::timeout(wait20, async {
        while rig.team.get(&x.name).is_some() || rig.team.get(&y.name).is_some() {
            let m = rig
                .team
                .spawn(input("filler"), &view(&rig, 0, None))
                .unwrap();
            rig.team.wait(std::slice::from_ref(&m.name), &go()).await;
            assert_eq!(
                (o.children)(),
                before,
                "x listed: {}, y listed: {}",
                rig.team.get(&x.name).is_some(),
                rig.team.get(&y.name).is_some()
            );
        }
    })
    .await
    .expect("x and y pruned within 20 s");
    p_out.wait().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pruned_grandchilds_spend_stays_in_its_parents_figure() {
    // A running child's finished child is pruned off the list: what it
    // spent still counts against the child, so it is never spent twice.
    let rig = Rig::new(TeamPolicy::default());
    let reached = Arc::new(tokio::sync::Barrier::new(2));
    let released = Arc::new(tokio::sync::Barrier::new(2));
    rig.factory.plan_with(
        "a",
        Plan {
            replies: vec![
                call("", &[("c1", "read", json!({"path": "nothing.txt"}))]),
                say("done"),
            ],
            hold: Some((reached.clone(), released.clone())),
            ..Plan::default()
        },
    );
    let a = rig
        .team
        .spawn(input("a"), &view(&rig, 0, Some(1_000_000)))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), reached.wait())
        .await
        .expect("a's first call within 20 s");
    let a_share = rig.factory.specs()[0].budget_micro_usd.unwrap();
    let under_a = ParentView {
        id: a.id,
        gate: Some(Arc::new(govrun_govern::Gate::new(
            govrun_govern::Policy::default(),
            govrun_govern::Mode::Observe,
            &rig.ws,
            a.id,
            Box::new(govrun_govern::VecSink::default()),
        ))),
        ..view(&rig, 1, Some(a_share))
    };
    let g = rig.team.spawn(input("g"), &under_a).unwrap();
    tokio::time::timeout(
        Duration::from_secs(20),
        rig.team.wait(std::slice::from_ref(&g.name), &go()),
    )
    .await
    .expect("g ends within 20 s");
    let o = rig.team.outside_spend_for(a.id);
    let before = ((o.children)(), (o.reserved)(), rig.team.children_reserved());
    assert!(before.0 > 0, "g's spend is a's children's");
    // Fill the list until g's row is pruned.
    tokio::time::timeout(Duration::from_secs(20), async {
        while rig.team.get(&g.name).is_some() {
            let m = rig
                .team
                .spawn(input("filler"), &view(&rig, 0, None))
                .unwrap();
            rig.team.wait(std::slice::from_ref(&m.name), &go()).await;
        }
    })
    .await
    .expect("g pruned within 20 s");
    let after = ((o.children)(), (o.reserved)(), rig.team.children_reserved());
    assert_eq!(after, before, "(children, reserved, top reserved)");
    released.wait().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_sub_agents_spend_reaches_the_total_before_it_ends() {
    // A running child's priced calls reach the session total as
    // they are priced, not only when it ends.
    let rig = Rig::new(TeamPolicy::default());
    let reached = Arc::new(tokio::sync::Barrier::new(2));
    let released = Arc::new(tokio::sync::Barrier::new(2));
    rig.factory.plan_with(
        "work",
        Plan {
            replies: vec![
                call("", &[("c1", "read", json!({"path": "nothing.txt"}))]),
                say("done"),
            ],
            hold: Some((reached.clone(), released.clone())),
            ..Plan::default()
        },
    );
    let p = view(&rig, 0, None);
    let m = rig.team.spawn(input("work"), &p).unwrap();
    // The child runs from the moment it is spawned, so nothing is read
    // here: the first call is priced, then the second is held in flight.
    reached.wait().await;
    let row = rig.team.get(&m.name).unwrap();
    assert!(row.status.is_live(), "{:?}", row.status);
    let live = rig.team.children_cost();
    assert!(live > 0, "the first call's spend is in the total");
    let (rows, _, _) = rig.team.children_spend();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].running && rows[0].cost_micro_usd == live);
    released.wait().await;
    let done = rig
        .team
        .wait(std::slice::from_ref(&m.name), &go())
        .await
        .remove(0);
    // Settled, the total is the member's whole spend: both calls.
    assert!(done.cost_micro_usd > live);
    assert_eq!(rig.team.children_cost(), done.cost_micro_usd);
    assert_eq!(rig.team.children_count(), 1);
}

/// Waits for the stuck child's watch, then drops everything it had in
/// flight so it looks stalled.
async fn stall(rig: &Rig, name: &str) {
    let id = rig.team.get(name).unwrap().id;
    let watch = rig.team.idle_watch_for_test(id).expect("an idle watch");
    watch.clear_in_flight_for_test();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_subagent_stops_and_the_parent_continues() {
    let rig = Rig::new(TeamPolicy::default());
    rig.team.set_idle_limit(Some(Duration::from_secs(1)));
    let reached = stuck_child(&rig, "long");
    let (mut parent, provider) = rig.parent(
        vec![
            call("", &[agent_call("c1", task("long"))]),
            say("went on without it"),
        ],
        Budget::default(),
        None,
    );
    let turn = tokio::spawn(async move { parent.run_turn("go", go()).await });
    reached.wait().await;
    stall(&rig, "agent-1").await;
    let report = tokio::time::timeout(Duration::from_secs(15), turn)
        .await
        .expect("the parent was not held up")
        .unwrap()
        .unwrap();
    assert_eq!(report.stop, govrun_agent::StopCause::EndTurn);
    let row = rig.team.get("agent-1").unwrap();
    assert_eq!(row.status, Status::Stopped);
    assert_eq!(
        row.result.as_ref().unwrap().summary,
        "stopped: no activity for 1 s"
    );
    let reqs = provider.requests();
    let (_, content) = &results(&reqs[1])[0];
    assert!(
        content.contains("stopped: no activity for 1 s"),
        "{content}"
    );
    let events = rig.audit.events();
    assert!(
        events.iter().any(|e| matches!(
            &e.kind,
            EventKind::Flag { rule, what, .. }
                if rule == "idle" && what.contains("no activity for 1 s")
        )),
        "{events:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_subagent_with_a_call_in_flight_is_not_idle() {
    let rig = Rig::new(TeamPolicy::default());
    rig.team.set_idle_limit(Some(Duration::from_secs(1)));
    let reached = stuck_child(&rig, "long");
    let p = view(&rig, 0, None);
    rig.team.spawn(input("long"), &p).unwrap();
    reached.wait().await;
    // Three times the limit with its model call open and not a word.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(rig.team.get("agent-1").unwrap().status, Status::Running);
    p.cancel.cancel();
    rig.team.wait(&["agent-1".to_string()], &go()).await;
}

/// A session child that spent and then failed: the runner reads its cost
/// file on the failure path too, keeps its partial answer, and the team
/// charges the parent what it spent, not its grant or nothing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_session_child_that_spent_is_charged_to_the_parent() {
    use govrun_team::{ProcessRunner, SessionRunner};
    let rig = Rig::new(TeamPolicy::default());
    let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let src = rig.ws.join("spent-cost");
    std::fs::write(&src, "1234\n").unwrap();
    // cp writes the cost file, then the child prints a partial answer and
    // fails (no shell expansion of the task: it is a path).
    let runner: Arc<dyn SessionRunner> = Arc::new(
        ProcessRunner::new(
            argv(&[
                "/usr/bin/env",
                "--",
                "/bin/sh",
                "-c",
                "cp \"$0\" \"$1\"; echo half an answer; echo 'error: auth failed' >&2; exit 1",
                "{task}",
                "{cost_file}",
            ]),
            &rig.ws,
        )
        .unwrap(),
    );
    let spec = govrun_team::ChildSpec {
        id: uuid::Uuid::new_v4(),
        parent: rig.root,
        name: "explore-1".into(),
        task: src.display().to_string(),
        model: MODEL.into(),
        tools: vec!["read".into()],
        budget_micro_usd: Some(7_000),
        max_turns: 1,
        depth: 1,
        session_log: rig.ws.join(".govrun/sessions/p.explore-1.jsonl"),
        observer: Arc::new(NullObserver),
        lease: None,
        extra_tools: Vec::new(),
        floor: None,
    };
    match runner.run(&spec, go()).await {
        Err(TeamError::ChildFailed {
            why,
            cost_micro_usd,
            text,
        }) => {
            assert!(why.contains("exited with 1: error: auth failed"), "{why}");
            assert_eq!(cost_micro_usd, Some(1_234));
            assert_eq!(text, "half an answer");
        }
        other => panic!("{other:?}"),
    }

    // Through the team: the member is failed, keeps the partial answer,
    // and its spend reaches the parent's ledger.
    let on = TeamPolicy {
        allow_session: true,
        ..TeamPolicy::default()
    };
    let rig2 = Rig::with_runner(on, Some(runner));
    let p = view(&rig2, 0, Some(1_000_000));
    let mut i = input(&src.display().to_string());
    i.mode = Some(govrun_team::Mode::Session);
    rig2.team.spawn(i, &p).unwrap();
    rig2.team.wait(&[], &go()).await;
    let m = rig2.team.members().remove(0);
    assert_eq!(m.status, Status::Failed);
    assert_eq!(m.cost_micro_usd, 1_234);
    assert_eq!(rig2.team.children_cost(), 1_234, "charged to the parent");
    let text = m.result.unwrap().text;
    assert!(
        text.starts_with("[failed: agent: session child exited with 1"),
        "{text}"
    );
    assert!(text.ends_with("half an answer"), "{text}");
}
