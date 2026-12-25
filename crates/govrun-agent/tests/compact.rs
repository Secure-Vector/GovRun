//! `/compact`: the dry run shows the plan and changes nothing, `compact`
//! applies it and returns it with the result, a focused fold is one
//! audited and priced model call with a structured fallback, and the soft
//! cap's automatic run writes the `auto ·` note.

mod common;

use common::*;
use govrun_agent::{Agent, NoteKind, SessionLine};
use govrun_context::{Budget, CompactOpts, CompactStepKind, EntryKind};
use govrun_core::EventKind;
use govrun_provider::ProviderError;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn blob(tag: &str, tokens: u32) -> String {
    let line = format!("{tag} {}", "q".repeat(69 - tag.len()));
    vec![line; (tokens / 20).max(1) as usize].join("\n")
}

/// Eight turns of about 3k tokens each on a 100k window, then `extra`
/// scripted responses.
async fn session(extra: Vec<Result<govrun_provider::Response, ProviderError>>) -> (Rig, Agent) {
    let mut script: Vec<_> = (1..=8).map(|t| Ok(text(&format!("reply {t}")))).collect();
    script.extend(extra);
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup {
        budget: Budget {
            soft_cap_pct: 95,
            ..Budget::default()
        },
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        ..Setup::default()
    });
    for t in 1..=8 {
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    (rig, agent)
}

fn compaction_lines(agent: &Agent) -> Vec<Value> {
    agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Compaction { report, .. } => Some(report),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_dry_run_changes_nothing_and_compact_applies_the_same_plan() {
    let (rig, mut agent) = session(Vec::new()).await;
    let entries = agent.ledger().entries().to_vec();
    let dry = agent.compact_plan(&CompactOpts::default());
    assert!(!dry.is_empty());
    assert_eq!(
        agent.ledger().entries(),
        &entries[..],
        "the dry run changed the ledger"
    );
    let fold = dry
        .steps
        .iter()
        .find_map(|s| match &s.kind {
            CompactStepKind::Fold { turns, .. } => Some(turns.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(fold, 1..=4);

    let usage_rows = |rig: &Rig| {
        rig.audit
            .kinds()
            .iter()
            .filter(|k| matches!(k, EventKind::ContextUsage { .. }))
            .count()
    };
    let rows = usage_rows(&rig);
    let (plan, result) = agent.compact(CompactOpts::default()).await;
    assert_eq!(plan, dry);
    assert_eq!(result.before, plan.before);
    assert!(result.after < result.before);
    assert_eq!(result.folded, Some(1..=4));
    assert_eq!(agent.ledger().request_tokens(), result.after);
    assert_eq!(agent.compactions(), 1);
    assert_eq!(usage_rows(&rig), rows + 1);
    // Manual runs are receipted on the card, not noted.
    assert!(
        !rig.observer
            .notes(NoteKind::Compaction)
            .iter()
            .any(|n| n.contains("context: compacted"))
    );
    let line = compaction_lines(&agent).pop().unwrap();
    assert_eq!(line["auto"], Value::Bool(false));
    assert_eq!(line["note"], Value::String(result.note(false)));
    assert!(result.receipt().starts_with("applied · "));
    // The first message is kept verbatim.
    assert!(
        agent
            .ledger()
            .entries()
            .iter()
            .any(|e| e.kind == EntryKind::UserTurn && e.text.starts_with("user1 "))
    );
}

#[tokio::test]
async fn a_focused_fold_uses_the_models_summary_and_records_its_cost() {
    let (rig, mut agent) = session(vec![Ok(text("auth: sessions expire after an hour"))]).await;
    let dry = agent.compact_plan(&CompactOpts {
        focus: Some("auth".into()),
        ..CompactOpts::default()
    });
    let priced = dry.steps.iter().any(|s| {
        matches!(
            s.kind,
            CompactStepKind::Fold { estimated_cost_micro_usd, .. } if estimated_cost_micro_usd > 0
        )
    });
    assert!(priced, "{:#?}", dry.steps);
    let cost = agent.session_cost();
    let calls = rig.provider.requests().len();
    let (_, result) = agent
        .compact(CompactOpts {
            focus: Some("auth".into()),
            ..CompactOpts::default()
        })
        .await;
    assert_eq!(result.focused.as_deref(), Some("auth"));
    assert_eq!(rig.provider.requests().len(), calls + 1);
    let ask = rig.provider.requests().pop().unwrap();
    assert!(ask.tools.is_empty());
    assert!(agent.session_cost() > cost, "the summary was not priced");
    assert!(
        agent
            .ledger()
            .entries()
            .iter()
            .any(|e| e.kind == EntryKind::Summary
                && e.text.contains("auth: sessions expire after an hour"))
    );
    let model_calls = rig
        .audit
        .kinds()
        .iter()
        .filter(|k| matches!(k, EventKind::ModelCall { .. }))
        .count();
    assert_eq!(model_calls, 9, "8 turns and the summary");
}

#[tokio::test]
async fn a_failed_focused_summary_falls_back_to_the_structured_fold() {
    let (rig, mut agent) = session(vec![Err(ProviderError::Overloaded)]).await;
    let (_, result) = agent
        .compact(CompactOpts {
            focus: Some("auth".into()),
            ..CompactOpts::default()
        })
        .await;
    assert_eq!(result.focused, None);
    assert_eq!(result.folded, Some(1..=4));
    let notes = rig.observer.notes(NoteKind::Compaction);
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("focused summary failed (")
                && n.ends_with("structured summary instead")),
        "{notes:?}"
    );
}

#[tokio::test]
async fn a_focused_summary_that_could_pass_the_budget_is_not_sent() {
    let (rig, mut agent) = session(vec![Ok(text("never sent"))]).await;
    let spent = agent.session_cost();
    agent.set_spend_budget(govrun_core::budget::SpendBudget::new(
        govrun_core::budget::Limits {
            session: Some(spent + 100),
            month: None,
        },
        govrun_core::budget::Limits::default(),
        0,
    ));
    let calls = rig.provider.requests().len();
    let (_, result) = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        agent.compact(CompactOpts {
            focus: Some("auth".into()),
            ..CompactOpts::default()
        }),
    )
    .await
    .expect("compaction within 20 s");
    assert_eq!(rig.provider.requests().len(), calls, "the summary was sent");
    assert_eq!(result.focused, None);
    assert_eq!(result.folded, Some(1..=4));
    let notes = rig.observer.notes(NoteKind::Compaction);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("budget: the next call could pass")),
        "{notes:?}"
    );
}

#[tokio::test]
async fn nothing_to_compact_leaves_everything_alone() {
    let rig = Rig::new(vec![Ok(text("hi"))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    let before = agent.ledger().entries().to_vec();
    let (plan, result) = agent.compact(CompactOpts::default()).await;
    assert!(plan.is_empty());
    assert!(plan.nothing_line().starts_with("nothing to compact · "));
    assert_eq!(result.before, result.after);
    assert_eq!(agent.ledger().entries(), &before[..]);
    assert_eq!(agent.compactions(), 0);
}

#[tokio::test]
async fn the_soft_cap_is_settable_within_bounds() {
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup::default());
    assert_eq!(agent.soft_cap(), 60);
    assert!(agent.set_soft_cap(5).is_err());
    assert!(agent.set_soft_cap(99).is_err());
    assert_eq!(agent.set_soft_cap(50), Ok(60));
    assert_eq!(agent.soft_cap(), 50);
}

#[tokio::test]
async fn compact_auto_off_stops_auto_folds_and_still_compacts_once_near_the_window() {
    let script: Vec<_> = (1..=60).map(|t| Ok(text(&format!("reply {t}")))).collect();
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        ..Setup::default()
    });
    agent.set_soft_cap(20).unwrap();
    agent.set_auto_compact(false);
    assert!(!agent.auto_compact_on());
    // Far past the soft cap: nothing folds by itself.
    for t in 1..=8 {
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    assert_eq!(agent.compactions(), 0);
    assert!(rig.observer.notes(NoteKind::Compaction).is_empty());
    // Near the window (the hard guard) it compacts once, with a notice,
    // rather than fail the call.
    let mut t = 8;
    while agent.compactions() == 0 && t < 60 {
        t += 1;
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    let notes = rig.observer.notes(NoteKind::Compaction);
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("auto · context: compacted · ")),
        "{notes:?}"
    );
    assert!(agent.compactions() >= 1, "{notes:?}");
    // Turned back on, the soft cap folds again.
    agent.set_auto_compact(true);
    assert!(agent.auto_compact_on());
}

#[tokio::test]
async fn the_soft_caps_automatic_run_writes_the_auto_note() {
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        ..Setup::default()
    });
    agent.set_soft_cap(20).unwrap();
    for t in 1..=8 {
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    let notes = rig.observer.notes(NoteKind::Compaction);
    let auto = notes
        .iter()
        .find(|n| n.starts_with("auto · context: compacted · "))
        .unwrap_or_else(|| panic!("{notes:?}"));
    assert!(auto.contains(" folded"), "{auto}");
    // The pane is told while it runs: on before its note, off after.
    let seen = rig.observer.all();
    let note_at = seen
        .iter()
        .position(
            |s| matches!(s, Seen::Note(_, t) if t.starts_with("auto · context: compacted · ")),
        )
        .unwrap();
    let on_at = seen[..note_at]
        .iter()
        .rposition(|s| matches!(s, Seen::Compacting(true)))
        .unwrap_or_else(|| panic!("no compacting before the note"));
    assert!(
        !seen[on_at..note_at]
            .iter()
            .any(|s| matches!(s, Seen::Compacting(false))),
        "still on at the note"
    );
    assert!(
        seen[note_at..]
            .iter()
            .any(|s| matches!(s, Seen::Compacting(false))),
        "off after it"
    );
    assert!(agent.compactions() >= 1);
    let line = compaction_lines(&agent).pop().unwrap();
    assert_eq!(line["auto"], Value::Bool(true));
}

#[tokio::test]
async fn a_focused_summary_is_redacted_and_capped_before_it_is_kept() {
    let secret = format!("sk-ant-api03-{}", "Z".repeat(40));
    let summary = format!("auth uses {secret}\n{}", "long ".repeat(4_000));
    let (_rig, mut agent) = session(vec![Ok(text(&summary))]).await;
    let (_, result) = agent
        .compact(CompactOpts {
            focus: Some("auth".into()),
            ..CompactOpts::default()
        })
        .await;
    assert_eq!(result.focused.as_deref(), Some("auth"));
    let kept = agent.ledger().summary().unwrap().done.join("\n");
    assert!(kept.contains("auth uses "), "{kept}");
    assert!(!kept.contains(&secret));
    assert!(kept.len() <= 8_000, "{}", kept.len());
    assert!(
        !agent
            .ledger()
            .entries()
            .iter()
            .any(|e| e.text.contains(&secret))
    );
    let log = std::fs::read_to_string(agent.session().path()).unwrap();
    assert!(!log.contains(&secret), "the session log holds the secret");
}

#[test]
fn a_bare_ledger_spills_redacted_text_once_redaction_is_installed() {
    use govrun_context::{Heuristic, Layer, Ledger, MemSpill, SpillHandle, SpillStore};
    govrun_agent::install_redaction();
    let secret = format!("sk-ant-api03-{}", "K".repeat(40));
    let mut l = Ledger::new(Budget::new(100_000), Heuristic);
    for t in 1..=6 {
        l.begin_turn();
        let msg = if t == 2 {
            format!("my key {secret}\n{}", blob("paste", 5_000))
        } else {
            blob(&format!("u{t}"), 2_000)
        };
        l.push(Layer::RecentWindow, EntryKind::UserTurn, msg, None);
    }
    let plan = l.plan_compaction(&CompactOpts {
        target_tokens: Some(l.request_tokens() - 1_000),
        ..CompactOpts::default()
    });
    let spill = MemSpill::default();
    l.apply_plan(&plan, None, &spill).unwrap();
    assert!(!l.entries().iter().any(|e| e.text.contains(&secret)));
    let stub = l
        .entries()
        .iter()
        .find(|e| e.text.contains(".govrun/spill/"))
        .expect("a stub");
    let key = stub
        .text
        .split(".govrun/spill/")
        .nth(1)
        .and_then(|r| r.split(".txt").next())
        .unwrap()
        .to_string();
    let file = spill
        .get(&SpillHandle { key, bytes: 0 }, None)
        .expect("spilled");
    assert!(file.starts_with("my key "));
    assert!(!file.contains(&secret));
}

#[tokio::test]
async fn tool_lines_carry_token_counts_and_old_lines_still_read() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "a.txt")])),
        Ok(text("done")),
    ]);
    rig.file("a.txt", &"line of text\n".repeat(50));
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("read it", go()).await.unwrap();
    let (tin, tout) = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .find_map(|l| match l {
            SessionLine::Tool {
                tokens_in,
                tokens_out,
                ..
            } => Some((tokens_in, tokens_out)),
            _ => None,
        })
        .unwrap();
    assert!(tin.unwrap() > 100, "{tin:?}");
    assert!(tout.unwrap() > 0);
    // A line written before the fields existed.
    let old = r#"{"t":"tool","turn":1,"call_id":"c","tool":"read","summary":"s","verdict":"allow","bytes":3}"#;
    let line: SessionLine = serde_json::from_str(old).unwrap();
    assert!(matches!(
        line,
        SessionLine::Tool {
            tokens_in: None,
            tokens_out: None,
            ..
        }
    ));
}
