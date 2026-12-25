//! The savings ledger and the spend budget in the turn loop: each source
//! counted from a scripted session at the catalog's prices, `Saved` rows
//! in the audit, the 80 % line once, the cut at the limit with no call
//! after it, and a subagent's spend counted toward its parent's budget.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use govrun_agent::{Agent, NoteKind, StopCause};
use govrun_context::Budget;
use govrun_core::EventKind;
use govrun_core::budget::{Limits, SpendBudget};
use govrun_core::savings::SavingSource;
use govrun_provider::Usage;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

/// claude-sonnet-5's catalog input price: $2.00 per million tokens, so
/// two micro-dollars a token.
const INPUT_MICRO_PER_TOKEN: u64 = 2;

/// The `Saved` rows written so far: (source, tokens, micro-dollars, count).
fn saved_rows(rig: &Rig) -> Vec<(String, u64, u64, u32)> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::Saved {
                source,
                tokens,
                usd,
                count,
            } => Some((source, tokens, (usd * 1_000_000.0).round() as u64, count)),
            _ => None,
        })
        .collect()
}

/// About 60 KB of Rust: the strategist reads it as an outline.
fn big_rs() -> String {
    (0..300)
        .map(|i| {
            format!(
                "pub fn f{i:03}() -> &'static str {{ \"{}\" }}\n",
                "abcdefghij".repeat(16)
            )
        })
        .collect()
}

#[tokio::test]
async fn a_strategist_decision_counts_its_tokens_at_the_input_price() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "big.rs")])),
        Ok(text("done")),
    ]);
    rig.file("big.rs", &big_rs());
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("look", go()).await.unwrap();
    let s = agent.savings().get(SavingSource::Strategist);
    assert_eq!(s.count, 1);
    assert!(s.tokens > 1_000, "{s:?}");
    assert_eq!(s.micro_usd, s.tokens * INPUT_MICRO_PER_TOKEN);
    assert_eq!(
        saved_rows(&rig),
        vec![("strategist".to_string(), s.tokens, s.micro_usd, 1)]
    );
}

#[tokio::test]
async fn cache_reads_count_the_catalog_difference_and_zero_sources_stay_out() {
    let mut reply = text("cached");
    reply.usage = Usage {
        input: 1_000,
        output: 5,
        cache_read: 100_000,
        cache_write: 0,
    };
    let rig = Rig::new(vec![Ok(reply)]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hi", go()).await.unwrap();
    let l = agent.savings();
    // 100k × ($2.00 − $0.20) per million.
    let c = l.get(SavingSource::Cache);
    assert_eq!((c.tokens, c.micro_usd, c.count), (100_000, 180_000, 1));
    assert_eq!(l.lines().len(), 1, "{:?}", l.lines());
    assert_eq!(l.cost_lines()[0], "saved this session ≈ $0.18");
    assert_eq!(
        saved_rows(&rig),
        vec![("cache".to_string(), 100_000, 180_000, 1)]
    );
    // A second turn with no saving writes no row.
    let rig2 = Rig::new(vec![Ok(text("plain"))]);
    let mut plain = rig2.agent(Setup::default());
    plain.run_turn("hi", go()).await.unwrap();
    assert!(plain.savings().is_empty());
    assert!(saved_rows(&rig2).is_empty());
}

fn blob(tag: &str, tokens: u32) -> String {
    let line = format!("{tag} {}", "q".repeat(69 - tag.len()));
    vec![line; (tokens / 20).max(1) as usize].join("\n")
}

#[tokio::test]
async fn a_compaction_counts_what_it_folded_once() {
    let rig = Rig::new((1..=8).map(|t| Ok(text(&format!("reply {t}")))).collect());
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
    assert!(agent.savings().get(SavingSource::Compaction).count == 0);
    let (_, result) = agent.compact(govrun_context::CompactOpts::default()).await;
    let folded = u64::from(result.before - result.after);
    let c = agent.savings().get(SavingSource::Compaction);
    assert_eq!((c.tokens, c.count), (folded, 1));
    assert_eq!(c.micro_usd, folded * INPUT_MICRO_PER_TOKEN);
    // The manual compaction wrote its row at once.
    assert!(
        saved_rows(&rig)
            .iter()
            .any(|r| r.0 == "compaction" && r.1 == folded),
        "{:?}",
        saved_rows(&rig)
    );
}

#[tokio::test]
async fn a_runaway_stop_counts_one_call_at_the_session_average() {
    let mut first = tools("", &[read("r1", "a.txt")]);
    first.usage = Usage {
        input: 3_000,
        output: 5,
        cache_read: 0,
        cache_write: 0,
    };
    let rig = Rig::new(vec![Ok(first)]);
    rig.file("a.txt", "a\n");
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_tool_calls_per_turn = 1),
        ..Setup::default()
    });
    let r = agent.run_turn("go", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::MaxToolCalls);
    let s = agent.savings().get(SavingSource::Runaway);
    assert_eq!((s.tokens, s.micro_usd, s.count), (3_000, 6_000, 1));
    assert!(saved_rows(&rig).iter().any(|r| r.0 == "runaway"));
}

fn session_budget(usd: f64) -> SpendBudget {
    SpendBudget::new(
        Limits {
            session: govrun_core::budget::micro_from_usd(usd),
            month: None,
        },
        Limits::default(),
        0,
    )
}

/// A tool call whose response costs `output` tokens at $10 per million.
fn costly(id: &str, path: &str, output: u32) -> govrun_provider::Response {
    let mut r = tools("", &[read(id, path)]);
    r.usage = usage(output);
    r
}

#[tokio::test]
async fn the_budget_warns_once_then_cuts_the_turn_and_no_call_follows_until_raised() {
    // $0.08, then $0.17: past 80 % of $0.10 after the first call, past
    // the limit after the second (its reply billed past the allowance it
    // was capped to: the after-call stop is the backstop).
    let rig = Rig::new(vec![
        Ok(costly("c1", "a.txt", 8_000)),
        Ok(costly("c2", "b.txt", 9_000)),
        Ok(text("after the raise")),
    ]);
    rig.file("a.txt", "a\n");
    rig.file("b.txt", "b\n");
    let mut agent = rig.agent(Setup::default());
    agent.set_spend_budget(session_budget(0.10));
    let r = agent.run_turn("read both", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    // The first call's read ran; the call that reached the limit ran none.
    assert_eq!(r.tool_calls, 1);
    let warnings: Vec<String> = rig
        .observer
        .notes(NoteKind::Budget)
        .into_iter()
        .filter(|n| n.starts_with("budget: "))
        .collect();
    assert_eq!(
        warnings,
        vec![
            "budget: $0.08 of $0.10 this session · the turn stops at the limit · /budget raises it"
        ]
    );
    assert_eq!(rig.provider.requests().len(), 2);
    // A new turn makes no model call while the limit holds.
    let again = agent.run_turn("again", go()).await.unwrap();
    assert_eq!(again.stop, StopCause::Budget);
    assert_eq!(rig.provider.requests().len(), 2);
    // `/budget 5`: the next turn calls the model again.
    let mut raised = agent.spend_budget();
    raised.set_session(5_000_000).unwrap();
    agent.set_spend_budget(raised);
    let r = agent.run_turn("go on", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert_eq!(rig.provider.requests().len(), 3);
}

fn outside(other: Arc<AtomicU64>, children: Arc<AtomicU64>) -> govrun_agent::OutsideSpend {
    govrun_agent::OutsideSpend {
        other: Arc::new(move || other.load(Ordering::Relaxed)),
        children: Arc::new(move || children.load(Ordering::Relaxed)),
        reserved: Arc::new(|| 0),
    }
}

#[tokio::test]
async fn a_childs_spend_counts_toward_the_parents_budget() {
    let rig = Rig::new(vec![Ok(text("never sent"))]);
    let mut parent: Agent = rig.agent(Setup::default());
    parent.set_spend_budget(session_budget(0.10));
    let children = Arc::new(AtomicU64::new(40_000));
    let summaries = Arc::new(AtomicU64::new(10_000));
    parent.set_outside_spend(outside(summaries.clone(), children.clone()));
    // The stop rule counts every child; a team sizes a share from what is
    // left before its children and subtracts them itself.
    assert_eq!(parent.budget_spent(), 50_000);
    assert_eq!(parent.budget_remaining(), Some(90_000));
    // The reading follows `/budget` and the spend without a new turn.
    let left = parent.budget_left_fn();
    parent.set_spend_budget(session_budget(0.05));
    assert_eq!(left(), Some(40_000));
    summaries.store(20_000, Ordering::Relaxed);
    assert_eq!(left(), Some(30_000));
    // The children reach the limit: the parent stops before its call.
    parent.set_spend_budget(session_budget(0.10));
    children.store(80_000, Ordering::Relaxed);
    let r = parent.run_turn("next", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert!(rig.provider.requests().is_empty());
}

#[tokio::test]
async fn a_focused_summary_makes_no_call_once_the_budget_is_reached() {
    let rig = Rig::new((1..=8).map(|t| Ok(text(&format!("reply {t}")))).collect());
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
    let calls = rig.provider.requests().len();
    // Spent already: any limit at or under the spend is reached.
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: Some(agent.session_cost().max(1)),
            month: None,
        },
        Limits::default(),
        0,
    ));
    let (_, result) = agent
        .compact(govrun_context::CompactOpts {
            focus: Some("the auth flow".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(rig.provider.requests().len(), calls, "no summary call");
    // The structured fold, which calls no model, ran instead.
    assert!(result.folded.is_some());
    assert!(
        rig.observer
            .notes(NoteKind::Compaction)
            .iter()
            .any(|n| n.contains("focused summary failed (budget reached)")),
        "{:?}",
        rig.observer.notes(NoteKind::Compaction)
    );
}

/// A summarizer whose every summary costs $1 (a model call stand-in).
struct Billing(Arc<AtomicU64>);

impl govrun_context::Summarizer for Billing {
    fn summarize(
        &self,
        entries: &[&govrun_context::Entry],
        prev: Option<&govrun_context::StructuredSummary>,
    ) -> govrun_context::StructuredSummary {
        self.0.fetch_add(1_000_000, Ordering::Relaxed);
        govrun_context::OfflineSummarizer.summarize(entries, prev)
    }
}

#[tokio::test]
async fn the_call_after_an_automatic_compaction_is_checked_against_the_budget() {
    let rig = Rig::new(Vec::new());
    let billed = Arc::new(AtomicU64::new(0));
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        summarizer: Some(Arc::new(Billing(billed.clone()))),
        ..Setup::default()
    });
    agent.set_soft_cap(20).unwrap();
    agent.set_spend_budget(session_budget(0.50));
    agent.set_outside_spend(outside(billed.clone(), Arc::default()));
    let mut ended = 0;
    let mut stopped = None;
    for t in 1..=8 {
        let r = agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
        match r.stop {
            StopCause::EndTurn => ended += 1,
            StopCause::Budget => {
                stopped = Some(t);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(stopped.is_some(), "the summary's spend stopped a turn");
    assert!(billed.load(Ordering::Relaxed) >= 1_000_000);
    // The turn whose compaction spent the rest made no model call.
    assert_eq!(rig.provider.requests().len(), ended);
}
