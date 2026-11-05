//! The first instruction survives compaction word for word, and
//! the rolling summary stays bounded however often it is folded.

use govrun_context::{
    Budget, CompactOpts, EntryKind, FakeSummarizer, Heuristic, Layer, Ledger, MemSpill,
    StructuredSummary,
};

const FIRST: &str = "FIRST INSTRUCTION: never touch prod.yaml, always run tests with --locked, and target branch release/2 when you push";

fn eight_turns() -> Ledger {
    let mut l = Ledger::new(
        Budget {
            window: 2_000,
            ..Budget::default()
        },
        Heuristic,
    );
    for turn in 0..8u32 {
        l.begin_turn();
        let u = if turn == 0 {
            format!("{FIRST} {}", "z".repeat(300))
        } else {
            format!("next {turn} {}", "w".repeat(200))
        };
        l.push(Layer::RecentWindow, EntryKind::UserTurn, u, None);
        l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            format!("answer {turn} {}", "y".repeat(200)),
            None,
        );
    }
    l
}

#[test]
fn an_offline_fold_of_the_first_message_keeps_the_whole_instruction_as_the_goal() {
    let mut l = eight_turns();
    let plan = l.plan_compaction(&CompactOpts {
        auto: true,
        fold_first_message: true,
        ..CompactOpts::default()
    });
    l.apply_plan(&plan, None, &MemSpill::default()).unwrap();
    let goal = l.summary().map(|s| s.goal.clone()).unwrap_or_default();
    assert!(
        goal.contains("target branch release/2 when you push"),
        "the goal lost the end of the first instruction: {goal:?}"
    );
}

#[test]
fn a_merge_never_trades_the_goal_for_a_truncated_copy_of_it() {
    let long = format!("{FIRST} and more words after that");
    let mut base = StructuredSummary {
        goal: long.clone(),
        ..StructuredSummary::default()
    };
    let cut: String = long.chars().take(100).collect();
    base.merge(StructuredSummary {
        goal: format!("{cut}..."),
        ..StructuredSummary::default()
    });
    assert_eq!(base.goal, long);
    // A different, newer goal still replaces it.
    base.merge(StructuredSummary {
        goal: "now fix the login page".into(),
        ..StructuredSummary::default()
    });
    assert_eq!(base.goal, "now fix the login page");
}

#[test]
fn the_summary_stays_bounded_over_two_hundred_turns() {
    let mut l = Ledger::new(
        Budget {
            window: 200_000,
            ..Budget::default()
        },
        Heuristic,
    );
    let summary_tokens = |l: &Ledger| -> u32 {
        l.entries()
            .iter()
            .filter(|e| e.kind == EntryKind::Summary)
            .map(|e| e.tokens)
            .sum()
    };
    let mut sizes = Vec::new();
    for turn in 0..200u32 {
        l.begin_turn();
        l.push(
            Layer::RecentWindow,
            EntryKind::UserTurn,
            format!(
                "user instruction number {turn}: please do the thing carefully {}",
                "x".repeat(400)
            ),
            None,
        );
        l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            format!("answer {turn} {}", "y".repeat(400)),
            None,
        );
        if turn % 10 == 9 {
            let r = l.compact(&FakeSummarizer::default());
            assert!(
                r.after < r.before,
                "turn {turn}: a pass made no progress ({} -> {})",
                r.before,
                r.after
            );
            sizes.push(summary_tokens(&l));
        }
    }
    let s = l.summary().unwrap();
    for (name, n) in [
        ("done", s.done.len()),
        ("decisions", s.decisions.len()),
        ("open_items", s.open_items.len()),
        ("files_touched", s.files_touched.len()),
    ] {
        assert!(n <= 20, "{name} holds {n} entries");
    }
    assert!(s.done.iter().all(|d| d.chars().count() <= 303));
    let last = *sizes.last().unwrap();
    assert!(last < 1_500, "the summary grew to {last} tokens: {sizes:?}");
}

#[test]
fn on_a_small_window_the_summary_stays_within_a_quarter_of_the_soft_cap() {
    let mut l = Ledger::new(
        Budget {
            window: 4_096,
            ..Budget::default()
        },
        Heuristic,
    );
    let limit = l.soft_cap() / 4;
    let summary_tokens = |l: &Ledger| -> u32 {
        l.entries()
            .iter()
            .filter(|e| e.kind == EntryKind::Summary)
            .map(|e| e.tokens)
            .sum()
    };
    for turn in 0..300u32 {
        l.begin_turn();
        l.push(
            Layer::RecentWindow,
            EntryKind::UserTurn,
            format!(
                "instruction {turn}: change the parser so that {} and keep the tests green",
                "every branch handles the edge case ".repeat(4)
            ),
            None,
        );
        l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            format!(
                "done {turn}: {}",
                "changed the parser and ran the tests ".repeat(4)
            ),
            None,
        );
        if turn % 3 == 2 {
            let plan = l.plan_compaction(&CompactOpts {
                auto: true,
                fold_first_message: true,
                ..CompactOpts::default()
            });
            if plan.is_empty() {
                continue;
            }
            let r = l.apply_plan(&plan, None, &MemSpill::default()).unwrap();
            assert!(
                r.after < r.before,
                "turn {turn}: {} -> {}",
                r.before,
                r.after
            );
            let s = summary_tokens(&l);
            assert!(s <= limit, "turn {turn}: summary {s} tokens, limit {limit}");
        }
    }
}
