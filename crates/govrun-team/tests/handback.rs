mod common;

use std::time::Duration;

use common::*;
use govrun_context::Budget;
use govrun_team::TeamPolicy;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

/// The parent runs one `agent` call for `child_task` with `tools`, then
/// ends; returns what the agent call gave back.
async fn hand_back(rig: &Rig, child_task: &str, tools: Option<&[&str]>) -> String {
    let mut input = json!({"task": child_task, "name": "work"});
    if let Some(t) = tools {
        input["tools"] = json!(t);
    }
    let (mut parent, provider) = rig.parent(
        vec![call("", &[agent_call("c1", input)]), say("thanks")],
        Budget::default(),
        None,
    );
    parent.run_turn("go", go()).await.unwrap();
    let reqs = provider.requests();
    results(&reqs[1])[0].1.clone()
}

/// The lines after the member's `agent …` line.
fn tail(content: &str) -> Vec<String> {
    content
        .lines()
        .skip_while(|l| !l.starts_with("agent work-1 · "))
        .skip(1)
        .map(str::to_string)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_edits_two_files_hands_back_the_changed_line() {
    let rig = Rig::writer(TeamPolicy::default());
    std::fs::create_dir_all(rig.ws.join("src")).unwrap();
    std::fs::write(rig.ws.join("src/a.rs"), "fn a() {}\n").unwrap();
    rig.factory.plan(
        "edit two",
        vec![
            call("", &[("r1", "read", json!({"path": "src/a.rs"}))]),
            call(
                "",
                &[
                    (
                        "e1",
                        "edit",
                        json!({"path": "src/a.rs", "old": "fn a() {}", "new": "fn a() { 1; }"}),
                    ),
                    (
                        "w1",
                        "write",
                        json!({"path": "src/b.rs", "content": "fn b() {}\n"}),
                    ),
                ],
            ),
            say("edited both\nnot done: nothing"),
        ],
        Duration::ZERO,
    );
    let content = hand_back(&rig, "edit two", Some(&["read", "edit", "write"])).await;
    let lines = tail(&content);
    assert_eq!(lines[0], "changed: src/a.rs, src/b.rs", "{content}");
    assert_eq!(lines.last().unwrap(), "not done: nothing", "{content}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_test_command_hands_back_its_exit_and_counts() {
    let rig = Rig::writer(TeamPolicy::default());
    rig.factory.plan(
        "run tests",
        vec![
            call(
                "",
                &[(
                    "b1",
                    "bash",
                    json!({"command": "echo 'test result: ok. 3 passed; 0 failed; 0 ignored'"}),
                )],
            ),
            say("tests pass"),
        ],
        Duration::ZERO,
    );
    let content = hand_back(&rig, "run tests", Some(&["bash"])).await;
    let lines = tail(&content);
    assert_eq!(
        lines[0], "ran: echo 'test result: ok. 3 passed; 0 failed; 0 ignored' · exit 0 · 3 passed",
        "{content}"
    );
    assert!(!content.contains("changed:"), "{content}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_denied_call_in_a_child_shows_as_blocked() {
    let rig = Rig::writer(TeamPolicy::default());
    // The floor blocks writes into the harness's own folder.
    let outside = ".govrun/policy.toml".to_string();
    rig.factory.plan(
        "write outside",
        vec![
            call(
                "",
                &[("w1", "write", json!({"path": outside, "content": "x"}))],
            ),
            say("could not write"),
        ],
        Duration::ZERO,
    );
    let content = hand_back(&rig, "write outside", Some(&["write"])).await;
    let lines = tail(&content);
    assert_eq!(lines[0], "changed: none · ran: none", "{content}");
    assert_eq!(
        lines[1], "blocked: 1 call denied · write .govrun/policy.toml",
        "{content}"
    );
    assert_eq!(lines[2], "not done: not stated", "{content}");
    assert_eq!(lines.len(), 3, "{content}");
    assert!(!rig.ws.join(&outside).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_not_done_line_is_taken_from_the_child_text_or_not_stated() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan(
        "stated",
        vec![say("found it\nNot done: the docs page")],
        Duration::ZERO,
    );
    let content = hand_back(&rig, "stated", None).await;
    assert_eq!(
        tail(&content),
        vec!["changed: none · ran: none", "not done: the docs page"],
        "{content}"
    );

    let rig = Rig::new(TeamPolicy::default());
    rig.factory
        .plan("silent", vec![say("found it")], Duration::ZERO);
    let content = hand_back(&rig, "silent", None).await;
    assert_eq!(
        tail(&content),
        vec!["changed: none · ran: none", "not done: not stated"],
        "{content}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_wait_renders_the_same_handback_block() {
    let rig = Rig::new(TeamPolicy::default());
    rig.factory.plan(
        "later",
        vec![say("answer\nnot done: tests")],
        Duration::ZERO,
    );
    let (mut parent, provider) = rig.parent(
        vec![
            call(
                "",
                &[agent_call(
                    "c1",
                    json!({"task": "later", "name": "work", "wait": false}),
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
    let waited = &results(&reqs[2])[0].1;
    assert_eq!(
        tail(waited),
        vec!["changed: none · ran: none", "not done: tests"],
        "{waited}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_task_gets_the_not_done_instruction_once() {
    let rig = Rig::new(TeamPolicy::default());
    let content = hand_back(&rig, "look around", None).await;
    assert!(content.contains("not done: not stated"), "{content}");
    let child = rig.factory.provider("work-1").requests();
    let sent = request_text(&child[0]);
    assert_eq!(
        sent.matches(govrun_team::handback::NOT_DONE_ASK).count(),
        1,
        "{sent}"
    );
    assert!(
        sent.trim_end()
            .ends_with(govrun_team::handback::NOT_DONE_ASK)
    );
    // The parent holds the agent tool and gets the delegation guidance;
    // the read-only child does not.
    let has =
        |r: &govrun_provider::Request| r.system.iter().any(|b| b.text == govrun_team::DELEGATION);
    assert!(!has(&child[0]));

    // A task that already asks for the line is sent as written.
    let rig = Rig::new(TeamPolicy::default());
    let asked = "look around, then say not done: what is left";
    hand_back(&rig, asked, None).await;
    let child = rig.factory.provider("work-1").requests();
    let sent = request_text(&child[0]);
    assert!(
        !sent.contains(govrun_team::handback::NOT_DONE_ASK),
        "{sent}"
    );
    assert!(sent.contains(asked));

    let (mut parent, provider) = rig.parent(vec![say("hi")], Budget::default(), None);
    parent.run_turn("hi", go()).await.unwrap();
    assert!(has(&provider.requests()[0]));
}

#[test]
fn handback_caps_paths_at_eight_and_commands_at_five() {
    use govrun_agent::facts::CallRecord;
    let ws = std::path::Path::new("/ws");
    let rec = |tool: &str, input: serde_json::Value, path: Option<&str>| CallRecord {
        tool: tool.into(),
        input,
        ok: true,
        error: None,
        paths: path.map(|p| vec![ws.join(p)]).unwrap_or_default(),
        files_touched: path.map(|p| vec![ws.join(p)]).unwrap_or_default(),
        exit: Some(0),
        shape: Vec::new(),
    };
    let mut h = govrun_team::Handback::default();
    for i in 0..10 {
        let p = format!("f{i}.rs");
        h.record(
            ws,
            &rec("write", json!({"path": p}), Some(&p)),
            "",
            "allowed",
        );
    }
    for i in 0..7 {
        let c = format!("echo {i}");
        h.record(ws, &rec("bash", json!({"command": c}), None), "", "allowed");
    }
    let lines = h.lines();
    assert_eq!(
        lines[0],
        "changed: f0.rs, f1.rs, f2.rs, f3.rs, f4.rs, f5.rs, f6.rs, f7.rs, +2 more"
    );
    assert_eq!(lines[1], "ran: +2 earlier");
    assert_eq!(lines[2], "ran: echo 2 · exit 0");
    assert_eq!(lines[6], "ran: echo 6 · exit 0");
    assert_eq!(lines[7], "not done: not stated");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_test_run_renders_passed_and_failed_counts() {
    let rig = Rig::writer(TeamPolicy::default());
    let cmd = "echo 'test result: FAILED. 1 passed; 2 failed; 0 ignored'; exit 101";
    rig.factory.plan(
        "failing tests",
        vec![
            call("", &[("b1", "bash", json!({"command": cmd}))]),
            say("two fail\nnot done: the two failures"),
        ],
        Duration::ZERO,
    );
    let content = hand_back(&rig, "failing tests", Some(&["bash"])).await;
    assert_eq!(
        tail(&content),
        vec![
            format!("ran: {cmd} · exit 101 · 1 passed, 2 failed"),
            "not done: the two failures".to_string(),
        ],
        "{content}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ran_command_with_a_token_is_redacted() {
    let rig = Rig::writer(TeamPolicy::default());
    let key = "hunter2hunter2";
    rig.factory.plan(
        "with key",
        vec![
            call(
                "",
                &[(
                    "b1",
                    "bash",
                    json!({"command": format!("echo https://bob:{key}@example.com/x")}),
                )],
            ),
            say("done"),
        ],
        Duration::ZERO,
    );
    let content = hand_back(&rig, "with key", Some(&["bash"])).await;
    let block = tail(&content).join("\n");
    assert!(!block.contains(key), "{block}");
    assert!(block.contains("[redacted:url-password]"), "{block}");
}
