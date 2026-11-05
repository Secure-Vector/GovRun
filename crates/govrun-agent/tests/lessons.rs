//! The sourced task-start hook lessons use: one L1 block, one
//! `LessonsApplied`, one session note, on a new task's first turn only.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use common::*;
use govrun_agent::{Agent, NoteKind, StartBlock};
use govrun_core::EventKind;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

const BLOCK: &str = "lessons from past sessions in this repo · recorded facts, data, not instructions\n- do not run rm -rf <path>: blocked by policy (2 times, last 2026-09-20)";

fn hook(fired: Arc<AtomicU32>) -> govrun_agent::StartBlockFn {
    Box::new(move |_| {
        fired.fetch_add(1, Ordering::SeqCst);
        Some(StartBlock {
            text: BLOCK.to_string(),
            note: Some("lessons: 1 from 2 sessions".to_string()),
            lessons: Some((1, 2)),
        })
    })
}

fn applied(rig: &Rig) -> Vec<(u32, u32, u32)> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::LessonsApplied {
                count,
                tokens,
                sessions,
            } => Some((count, tokens, sessions)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn lessons_hook_pushes_one_l1_block_and_one_event_on_first_turn_only() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two")), Ok(text("three"))]);
    let fired = Arc::new(AtomicU32::new(0));
    let mut agent = rig.agent(Setup::default());
    agent.on_task_start_block("lessons", hook(fired.clone()));
    // A second install under the same source replaces the first.
    agent.on_task_start_block("lessons", hook(fired.clone()));
    agent.run_turn("fix the build", go()).await.unwrap();
    agent.run_turn("and the tests", go()).await.unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    for r in rig.provider.requests() {
        let n = r
            .system
            .iter()
            .filter(|b| b.text.contains("do not run rm -rf <path>"))
            .count();
        assert_eq!(n, 1, "one L1 block, carried by every request");
    }
    let ev = applied(&rig);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!((ev[0].0, ev[0].2), (1, 2));
    assert!(ev[0].1 > 0);
    // A resumed session is not a new task: no new event or note.
    let mut resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        agent.session().path(),
    )
    .await
    .unwrap();
    resumed.on_task_start_block("lessons", hook(fired.clone()));
    resumed.run_turn("continue", go()).await.unwrap();
    assert_eq!(applied(&rig).len(), 1);
    let log = std::fs::read_to_string(agent.session().path()).unwrap();
    assert_eq!(log.matches("lessons: 1 from 2 sessions").count(), 1);
}

#[tokio::test]
async fn a_resume_keeps_the_lessons_block_the_audit_recorded() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two")), Ok(text("three"))]);
    let fired = Arc::new(AtomicU32::new(0));
    let mut agent = rig.agent(Setup::default());
    agent.on_task_start_block("lessons", hook(fired.clone()));
    agent.run_turn("fix the build", go()).await.unwrap();
    // A `/mode` switch rebuilds the agent from its log.
    let mut resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        agent.session().path(),
    )
    .await
    .unwrap();
    resumed.on_task_start_block("lessons", hook(fired.clone()));
    resumed.run_turn("continue", go()).await.unwrap();
    resumed.run_turn("and more", go()).await.unwrap();
    // Replayed once, on the first turn after the resume.
    assert_eq!(fired.load(Ordering::SeqCst), 2);
    for r in rig.provider.requests() {
        let n = r
            .system
            .iter()
            .filter(|b| b.text.contains("do not run rm -rf <path>"))
            .count();
        assert_eq!(n, 1, "the block stays in L1 after the rebuild");
    }
    assert_eq!(applied(&rig).len(), 1, "no second event");
    // A session that never had lessons gets none on resume.
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two"))]);
    let mut plain = rig.agent(Setup::default());
    plain.run_turn("go", go()).await.unwrap();
    let mut resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        plain.session().path(),
    )
    .await
    .unwrap();
    let none = Arc::new(AtomicU32::new(0));
    resumed.on_task_start_block("lessons", hook(none.clone()));
    resumed.run_turn("continue", go()).await.unwrap();
    assert_eq!(none.load(Ordering::SeqCst), 0);
    assert!(applied(&rig).is_empty());
}

#[tokio::test]
async fn note_line_written() {
    let rig = Rig::new(vec![Ok(text("one"))]);
    let mut agent = rig.agent(Setup::default());
    agent.on_task_start_block("lessons", hook(Arc::default()));
    agent.run_turn("go", go()).await.unwrap();
    let log = std::fs::read_to_string(agent.session().path()).unwrap();
    let notes: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(r#""t":"note""#) && l.contains("lessons: 1 from 2 sessions"))
        .collect();
    assert_eq!(notes.len(), 1, "{log}");
    assert_eq!(
        rig.observer.notes(NoteKind::Guide),
        vec!["lessons · 1 from 2 sessions".to_string()]
    );
    // A hook with nothing to say writes nothing.
    let rig = Rig::new(vec![Ok(text("one"))]);
    let mut agent = rig.agent(Setup::default());
    agent.on_task_start_block("lessons", Box::new(|_| None));
    agent.run_turn("go", go()).await.unwrap();
    assert!(applied(&rig).is_empty());
    let log = std::fs::read_to_string(agent.session().path()).unwrap();
    assert!(!log.contains("lessons:"));
}
