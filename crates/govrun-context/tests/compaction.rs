//! Compaction can always shrink a tool-heavy session: old calls fold
//! together with their results or stubs, and the spill handles survive in
//! the summary.

use govrun_context::{
    Budget, Entry, EntryKind, FakeSummarizer, Heuristic, Layer, Ledger, MemSpill, SPILL_DIR,
    StructuredSummary, Summarizer,
};
use proptest::prelude::*;

#[derive(Debug, Clone)]
struct TurnPlan {
    user: usize,
    assistant: usize,
    /// (result length, consumed this turn)
    tools: Vec<(usize, bool)>,
}

fn turn_plan() -> impl Strategy<Value = TurnPlan> {
    (
        200usize..600,
        200usize..600,
        prop::collection::vec((200usize..3_000, any::<bool>()), 1..4),
    )
        .prop_map(|(user, assistant, tools)| TurnPlan {
            user,
            assistant,
            tools,
        })
}

/// A summarizer whose output does not grow with history (FakeSummarizer
/// keeps one line per folded entry, so its summary grows without bound and
/// would measure the summarizer, not the ledger).
struct Bounded;

impl Summarizer for Bounded {
    fn summarize(&self, entries: &[&Entry], _: Option<&StructuredSummary>) -> StructuredSummary {
        StructuredSummary {
            goal: "keep going".into(),
            in_progress: vec![format!("{} entries folded last", entries.len())],
            ..Default::default()
        }
    }
}

fn budget() -> Budget {
    Budget {
        window: 10_000,
        soft_cap_pct: 60,
        recent_turns: 2,
        tool_result_cap: 2_000,
        demote_after_turns: 0,
        ..Budget::default()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_long_tool_heavy_session_always_compacts_below_the_cap(
        plan in prop::collection::vec(turn_plan(), 60..90)
    ) {
        let spill = MemSpill::default();
        let mut l = Ledger::new(budget(), Heuristic);
        l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
        let mut n = 0usize;
        let mut compactions = 0;
        for t in plan {
            l.begin_turn();
            l.push(Layer::RecentWindow, EntryKind::UserTurn, "u".repeat(t.user), None);
            for (len, consumed) in t.tools {
                n += 1;
                let id = format!("c{n}");
                l.push(
                    Layer::RecentWindow,
                    EntryKind::ToolCall { tool: "read".into(), call_id: id.clone() },
                    format!("{{\"path\":\"f{n}.rs\"}}"),
                    None,
                );
                l.push_tool_result("read", &id, &"r".repeat(len), &spill);
                if consumed {
                    l.mark_consumed(&id);
                }
            }
            l.push(Layer::RecentWindow, EntryKind::AssistantTurn, "a".repeat(t.assistant), None);
            l.demote(&spill);
            if l.needs_compaction() {
                let r = l.compact(&Bounded);
                compactions += 1;
                prop_assert!(r.folded > 0, "over the cap with nothing foldable");
                prop_assert!(r.after < r.before, "{} !< {}", r.after, r.before);
                prop_assert_eq!(r.after, l.used_tokens());
                prop_assert!(!l.needs_compaction(), "still over the cap: {} > {}", l.used_tokens(), l.soft_cap());
            }
        }
        // At least ~130 tokens per turn over 60 turns fills the 6k cap, but
        // only sessions that compacted say anything about compaction.
        prop_assume!(compactions > 0);
    }
}

#[test]
fn an_old_call_folds_with_its_stub_and_keeps_the_spill_path() {
    let spill = MemSpill::default();
    let mut l = Ledger::new(budget(), Heuristic);
    l.begin_turn();
    l.push(
        Layer::RecentWindow,
        EntryKind::UserTurn,
        "look ".repeat(400),
        None,
    );
    l.push(
        Layer::RecentWindow,
        EntryKind::ToolCall {
            tool: "read".into(),
            call_id: "k1".into(),
        },
        "{\"path\":\"a.rs\"}",
        None,
    );
    l.push_tool_result("read", "k1", &"x".repeat(900), &spill);
    l.mark_consumed("k1");
    l.demote(&spill);
    for _ in 0..3 {
        l.begin_turn();
        l.push(Layer::RecentWindow, EntryKind::UserTurn, "next", None);
    }
    assert!(
        l.entries()
            .iter()
            .any(|e| matches!(e.kind, EntryKind::Stub { .. }))
    );
    let before = l.used_tokens();
    let r = l.compact(&FakeSummarizer::default());
    assert!(r.after < before);
    assert!(!l.entries().iter().any(|e| matches!(
        &e.kind,
        EntryKind::ToolCall { call_id, .. } | EntryKind::Stub { call_id, .. } if call_id == "k1"
    )));
    let s = l.summary().unwrap();
    assert_eq!(s.artifacts.len(), 1);
    assert!(s.artifacts[0].starts_with(SPILL_DIR));
    assert!(s.render().contains("## Spilled outputs"));
}
