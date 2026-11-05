//! `!<command>` from the harness input: the bash tool runs it for the
//! user, the gate records the verdict word `user`, and the conversation
//! gets the command and its output as a user message.

#![cfg(unix)]

mod common;

use std::sync::Arc;

use common::*;
use govrun_agent::SteerQueue;
use govrun_agent::user_run::YOU;
use govrun_core::{EventKind, USER_RULE, USER_VERDICT, VerdictKind};
use govrun_provider::{Block, Request, Role};
use tokio_util::sync::CancellationToken;

fn user_texts(req: &Request) -> Vec<String> {
    req.messages
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| m.blocks.iter())
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn finished(rig: &Rig) -> Vec<(String, String, String)> {
    rig.observer
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Finished {
                tool,
                summary,
                verdict,
            } => Some((tool, summary, verdict)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_idle_run_records_user_shows_a_row_and_reaches_the_next_request() {
    let rig = Rig::new(vec![Ok(text("seen"))]);
    let mut agent = rig.agent(Setup::default());
    let run = agent
        .run_user_command("echo hi", CancellationToken::new())
        .await;
    assert_eq!(run.end, govrun_agent::user_run::RunEnd::Ran, "{run:?}");
    assert!(run.text.contains("hi"), "{run:?}");
    let rows = finished(&rig);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].0.as_str(), rows[0].2.as_str()), ("bash", YOU));

    let kinds = rig.audit.kinds();
    assert!(kinds.iter().any(|k| matches!(
        k,
        EventKind::Verdict { tool, verdict: VerdictKind::Allow, rule: Some(r), .. }
            if tool == "bash" && r == USER_RULE
    )));
    assert!(kinds.iter().any(|k| matches!(
        k,
        EventKind::ToolCall { tool, command: Some(c), .. } if tool == "bash" && c == "echo hi"
    )));
    let calls = govrun_core::calls(&rig.audit.events());
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].word, USER_VERDICT);

    agent
        .run_turn("what did I run?", CancellationToken::new())
        .await
        .unwrap();
    let reqs = rig.provider.requests();
    let users = user_texts(&reqs[0]);
    assert!(
        users
            .iter()
            .any(|t| t.starts_with("I ran `echo hi` here myself.") && t.contains("\nhi\n")),
        "{users:?}"
    );
}

#[tokio::test]
async fn a_queued_run_line_runs_before_the_model_call() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    let mut agent = rig.agent(Setup::default());
    let q = SteerQueue::new();
    agent.add_incoming(Arc::new(q.clone()));
    assert!(q.push("!echo queued"));
    agent
        .run_turn("go on", CancellationToken::new())
        .await
        .unwrap();
    assert!(q.is_empty());
    let rows = finished(&rig);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].2, YOU);
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 1);
    let users = user_texts(&reqs[0]);
    let last = users.last().unwrap();
    assert!(
        last.starts_with("I ran `echo queued` here myself.") && last.contains("\nqueued\n"),
        "{users:?}"
    );
    // The typed line itself is not sent as text.
    assert!(!users.iter().any(|t| t == "!echo queued"), "{users:?}");
}

#[tokio::test]
async fn after_a_stop_the_queued_run_lines_go_back_untaken_and_unaudited() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup::default());
    let q = SteerQueue::new();
    agent.add_incoming(Arc::new(q.clone()));
    assert!(q.push("!echo one"));
    assert!(q.push("!echo two"));
    assert!(q.push("and a note"));
    let token = CancellationToken::new();
    // Ctrl-C lands as the first run finishes.
    *rig.observer.cancel_on_finish.lock().unwrap() = Some(token.clone());
    agent.run_turn("go", token).await.unwrap();
    assert_eq!(
        q.take_all(),
        vec!["!echo two".to_string(), "and a note".to_string()]
    );
    let started = rig
        .audit
        .kinds()
        .into_iter()
        .filter(|k| matches!(k, EventKind::ToolCallStarted { .. }))
        .count();
    assert_eq!(started, 1, "only the command that ran is audited");
    assert!(rig.provider.requests().is_empty());
}

/// A floor Ask-tier hit on the user's own command asks nobody: the audit
/// row reads `flag · …` and the transcript gets the same row the launcher
/// draws, `floor · <category> · flagged`.
#[tokio::test]
async fn a_user_run_floor_ask_is_flagged_on_both_surfaces() {
    let rig = Rig::new(vec![Ok(text("seen"))]);
    let mut agent = rig.agent(Setup::default());
    agent
        .run_user_command("nmap --version", CancellationToken::new())
        .await;
    assert!(rig.observer.asks().is_empty(), "nobody is asked");
    let what = rig
        .audit
        .kinds()
        .into_iter()
        .find_map(|k| match k {
            govrun_core::EventKind::Flag { rule, what, .. }
                if rule == govrun_govern::FLOOR_RULE =>
            {
                Some(what)
            }
            _ => None,
        })
        .expect("a floor row");
    assert!(what.starts_with("flag · attack-tools: "), "{what}");
    let (word, category, _) = govrun_govern::floor_flag_word(&what).unwrap();
    assert_eq!(word, "flagged");
    assert_eq!(
        rig.observer.notes(govrun_agent::NoteKind::Floor),
        [govrun_govern::floor_row_flagged(category)]
    );
    assert_eq!(
        govrun_govern::floor_row_flagged(category),
        "floor · attack-tools · flagged"
    );
}
