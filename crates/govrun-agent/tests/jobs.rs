//! Esc ends a turn waiting on a job's read or stop, as it ends
//! one waiting on a bash command.
#![cfg(unix)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use govrun_agent::StopCause;
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// Runs `calls` (one model step each) and cancels the turn `after` the
/// last step began; returns how long the turn took after the cancel.
async fn cut(calls: Vec<serde_json::Value>, after: Duration) -> Duration {
    let mut script = Vec::new();
    for (n, input) in calls.into_iter().enumerate() {
        let id = leak(&format!("c{n}"));
        script.push(Ok(tools("", &[(id, "job", input)])));
    }
    script.push(Ok(text("Done.")));
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup::default());
    let cancel = CancellationToken::new();
    let stopper = cancel.clone();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("run the job", cancel).await;
        (r, agent.toolbox().jobs().clone())
    });
    tokio::time::sleep(after).await;
    stopper.cancel();
    let at = Instant::now();
    let (r, jobs) = tokio::time::timeout(Duration::from_secs(20), turn)
        .await
        .expect("the turn ended")
        .unwrap();
    let took = at.elapsed();
    assert_eq!(r.unwrap().stop, StopCause::Interrupted);
    let _ = tokio::task::spawn_blocking(move || jobs.stop_all()).await;
    took
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_ends_a_job_read_wait_and_a_stop() {
    // A read waiting up to 30 s for output that never comes.
    let took = cut(
        vec![
            json!({ "action": "start", "command": "sleep 300" }),
            json!({ "action": "read", "id": "j1", "wait_ms": 30000 }),
        ],
        Duration::from_millis(1500),
    )
    .await;
    assert!(
        took < Duration::from_secs(3),
        "the read held the turn {took:?}"
    );
    // A stop of a job that ignores TERM waits five seconds for KILL; Esc
    // does not wait with it.
    let took = cut(
        vec![
            // The job says when its trap is set, and the read waits for
            // that: a stop sent before the shell ran `trap` would end the
            // job at once and the turn with it (seen on a slow runner).
            json!({ "action": "start", "command": "trap '' TERM; echo ready; while :; do sleep 1; done" }),
            json!({ "action": "read", "id": "j1", "wait_ms": 10000 }),
            json!({ "action": "stop", "id": "j1" }),
        ],
        Duration::from_millis(1500),
    )
    .await;
    assert!(
        took < Duration::from_secs(3),
        "the stop held the turn {took:?}"
    );
}
