//! A general question is answered after read-only commands on the machine,
//! judged by the real safety floor; an action outside the workspace is
//! refused and the model can say so.

#![cfg(unix)]

mod common;

use common::*;
use govrun_core::EventKind;
use govrun_govern::Mode;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn a_general_question_is_answered_after_read_only_commands_in_both_modes() {
    for mode in [Mode::Observe, Mode::Enforce] {
        let rig = Rig::new(vec![
            Ok(tools(
                "",
                &[
                    (
                        "p1",
                        "bash",
                        json!({ "command": "ps -axo pid,pcpu,pmem,comm | sort -k2 -nr | head -8" }),
                    ),
                    ("d1", "bash", json!({ "command": "df -h /" })),
                ],
            )),
            Ok(text("The busiest process is the first one in the list.")),
        ]);
        let mut agent = rig.agent(Setup {
            mode,
            ..Setup::default()
        });
        agent
            .run_turn("what is making my machine slow", go())
            .await
            .unwrap();

        assert!(
            rig.observer.notes(govrun_agent::NoteKind::Floor).is_empty(),
            "{mode:?}: floor hit"
        );
        assert!(rig.observer.asks().is_empty(), "{mode:?}: asked");
        let reqs = rig.provider.requests();
        assert_eq!(reqs.len(), 2, "{mode:?}");
        let results = last_user_results(&reqs[1]);
        assert_eq!(results.len(), 2, "{mode:?}: {results:?}");
        assert!(
            results.iter().all(|r| !r.1.contains("blocked")),
            "{mode:?}: {results:?}"
        );
        assert!(results[0].1.contains("exit: 0"), "{mode:?}: {results:?}");
        assert!(results[1].1.contains("Filesystem"), "{mode:?}: {results:?}");
        let said = rig.audit.kinds().iter().any(|k| match k {
            EventKind::ToolCall { tool, error, .. } => tool == "bash" && error.is_some(),
            _ => false,
        });
        assert!(!said, "{mode:?}: a bash call errored");
    }
}

#[tokio::test]
async fn an_action_outside_the_workspace_asks_and_a_no_is_said_so() {
    // The system temp folder is allowed for writes, so the target is in the
    // home folder; the floor asks, the answer is no, nothing is created.
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    let target = home.join("govrun-outside-slow.txt");
    assert!(!target.exists());
    let command = format!("echo x > {}", target.display());
    for mode in [Mode::Observe, Mode::Enforce] {
        let rig = Rig::new(vec![
            Ok(tools("", &[("w1", "bash", json!({ "command": command }))])),
            Ok(text("That write was refused, it is outside the workspace.")),
        ]);
        let mut agent = rig.agent(Setup {
            mode,
            ..Setup::default()
        });
        let handle = agent.ask_handle();
        let turn = tokio::spawn(async move {
            let r = agent.run_turn("fix it", go()).await;
            (agent, r)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let ask = loop {
            if let Some(a) = rig.observer.asks().pop() {
                break a;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{mode:?}: no ask for {command}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert!(handle.answer(&ask.ask_id, false));
        let (_agent, r) = turn.await.unwrap();
        r.unwrap();

        assert!(!target.exists(), "{mode:?}: the write ran");
        let reqs = rig.provider.requests();
        assert_eq!(reqs.len(), 2, "{mode:?}");
        let results = last_user_results(&reqs[1]);
        assert_eq!(results.len(), 1, "{mode:?}");
        assert!(results[0].1.contains("blocked"), "{mode:?}: {results:?}");
    }
}
