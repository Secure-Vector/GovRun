//! Ledger behaviour tests.

use govrun_context::{
    Budget, EntryId, EntryKind, FakeSummarizer, Heuristic, Layer, Ledger, MemSpill, SpillStore,
    StructuredSummary, Summarizer, TokenCounter,
};
use proptest::prelude::*;

/// One token per character: makes the numbers in these tests exact.
struct PerChar;
impl TokenCounter for PerChar {
    fn count(&self, text: &str) -> u32 {
        text.chars().count() as u32
    }
}

fn ledger(window: u32) -> Ledger {
    Ledger::new(Budget::new(window), PerChar)
}

fn user(l: &mut Ledger, text: &str) -> EntryId {
    l.push(Layer::RecentWindow, EntryKind::UserTurn, text, None)
}

fn call(l: &mut Ledger, tool: &str, id: &str, args: &str) -> EntryId {
    l.push(
        Layer::RecentWindow,
        EntryKind::ToolCall {
            tool: tool.into(),
            call_id: id.into(),
        },
        args,
        None,
    )
}

#[test]
fn demotion_stubs_with_handle_and_frees_tokens() {
    let spill = MemSpill::default();
    let mut l = ledger(100_000);
    l.begin_turn();
    user(&mut l, "fix it");
    call(&mut l, "read", "c1", "{\"path\": \"src/lib.rs\"}");
    let big = "x".repeat(1_500);
    let id = l.push_tool_result("read", "c1", &big, &spill);
    let before = l.used_tokens();

    // Not consumed, not old: stays.
    assert_eq!(l.demote(&spill).demoted, 0);

    l.mark_consumed("c1");
    let r = l.demote(&spill);
    assert_eq!(r.demoted, 1);
    assert!(r.freed > 1_000);
    assert_eq!(l.used_tokens(), before - r.freed);
    let e = l.get(id).unwrap();
    match &e.kind {
        EntryKind::Stub {
            call_id,
            handle,
            bytes,
        } => {
            assert_eq!(call_id, "c1");
            assert_eq!(*bytes, 1_500);
            assert_eq!(handle.bytes, 1_500);
            assert_eq!(spill.get(handle, None).unwrap(), big);
            assert_eq!(
                e.text,
                format!(
                    "read · {{\"path\": \"src/lib.rs\"}} · 1500 bytes · spill {}",
                    handle.key
                )
            );
        }
        other => panic!("not a stub: {other:?}"),
    }
    assert!(!e.text.contains('\n'));
    // Idempotent.
    assert_eq!(l.demote(&spill).demoted, 0);
}

#[test]
fn demotion_by_age_and_pinned_kept() {
    let spill = MemSpill::default();
    let mut l = ledger(100_000);
    l.begin_turn();
    let a = l.push_tool_result("grep", "a", "result a", &spill);
    let b = l.push_tool_result("grep", "b", "result b", &spill);
    l.pin(b);
    l.begin_turn();
    l.begin_turn();
    assert_eq!(l.demote(&spill).demoted, 0, "age 2 is not older than 2");
    l.begin_turn();
    assert_eq!(l.demote(&spill).demoted, 1);
    assert!(matches!(l.get(a).unwrap().kind, EntryKind::Stub { .. }));
    assert!(matches!(
        l.get(b).unwrap().kind,
        EntryKind::ToolResult { .. }
    ));
}

#[test]
fn oversized_result_spills_and_keeps_head_and_tail() {
    let spill = MemSpill::default();
    let mut l = ledger(100_000);
    let cap = l.budget().tool_result_cap as usize;
    let content: String = (0..10_000)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();
    let id = l.push_tool_result("bash", "c9", &content, &spill);
    let e = l.get(id).unwrap();
    let head = &content[..cap * 6 / 10];
    let tail = &content[content.len() - cap * 2 / 10..];
    assert!(e.text.starts_with(head));
    assert!(e.text.ends_with(tail));
    let marker = format!(
        "omitted bytes {}..{} of 10000",
        head.len(),
        content.len() - tail.len()
    );
    assert!(
        e.text.contains(&marker),
        "{}",
        &e.text[head.len()..head.len() + 120]
    );
    assert_eq!(l.spilled(), 1);
    let key = e.source.as_deref().unwrap().strip_prefix("spill ").unwrap();
    assert!(e.text.contains(key));
    assert!(e.tokens <= l.budget().tool_result_cap);
    let handle = govrun_context::SpillHandle {
        key: key.into(),
        bytes: 10_000,
    };
    assert_eq!(spill.get(&handle, None).unwrap(), content);
}

#[test]
fn small_result_is_not_spilled() {
    let spill = MemSpill::default();
    let mut l = ledger(100_000);
    let id = l.push_tool_result("bash", "c", "ok", &spill);
    assert_eq!(l.get(id).unwrap().text, "ok");
    assert!(spill.is_empty());
    assert_eq!(l.spilled(), 0);
}

#[test]
fn needs_compaction_flips_at_soft_cap_and_on_window_change() {
    let mut l = ledger(1_000); // soft cap 600
    assert_eq!(l.soft_cap(), 600);
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "s".repeat(600),
        None,
    );
    assert!(!l.needs_compaction());
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "u", None);
    assert!(l.needs_compaction());

    let mut l = ledger(10_000);
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "s".repeat(700),
        None,
    );
    assert!(!l.needs_compaction());
    l.set_window(1_000);
    assert!(l.needs_compaction());
}

#[test]
fn compaction_folds_only_eligible_entries() {
    let mut l = ledger(100_000);
    let sys = l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
    let mut old = Vec::new();
    let mut pinned = None;
    for t in 1..=8 {
        l.begin_turn();
        let u = user(&mut l, &format!("turn {t} {}", "u".repeat(300)));
        let a = l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            format!("answer {t} {}", "a".repeat(300)),
            Some(format!("src/f{t}.rs")),
        );
        if t == 2 {
            l.pin(a);
            pinned = Some(a);
        } else if t <= 4 {
            old.push(u);
            old.push(a);
        }
    }
    let before_ids: Vec<EntryId> = l.entries().iter().map(|e| e.id).collect();
    let s = FakeSummarizer {
        goal: "ship the ledger".into(),
        in_progress: vec!["editing src/ledger.rs".into()],
    };
    let r = l.compact(&s);
    assert!(r.after < r.before, "{r:?}");
    // turns 1..=4 are outside the recent window of 4 (turns 5..=8); turn 2's
    // assistant entry is pinned, so 7 entries fold.
    assert_eq!(r.folded, 7);
    for id in &old {
        assert!(l.get(*id).is_none());
    }
    assert!(l.get(pinned.unwrap()).is_some());
    assert!(l.get(sys).is_some());
    for id in before_ids {
        let e = l.get(id);
        if let Some(e) = e {
            assert!(e.pinned || e.turn >= 5 || e.layer == Layer::StablePrefix);
        }
    }
    let summary = l.summary().unwrap();
    assert_eq!(summary.goal, "ship the ledger");
    assert_eq!(r.reground[0], "src/ledger.rs");
    assert!(r.reground.contains(&"src/f1.rs".to_string()));
    assert_eq!(
        l.entries()
            .iter()
            .filter(|e| e.kind == EntryKind::Summary)
            .count(),
        1
    );

    // Nothing old left: a second compaction is a no-op.
    let r2 = l.compact(&s);
    assert_eq!(r2.folded, 0);
    assert_eq!(r2.after, r2.before);

    // Two more turns: the new old turns and the previous summary fold into one.
    for _ in 0..2 {
        l.begin_turn();
        user(&mut l, "more");
    }
    let r3 = l.compact(&s);
    assert!(r3.folded >= 3);
    assert_eq!(
        l.entries()
            .iter()
            .filter(|e| e.kind == EntryKind::Summary)
            .count(),
        1
    );
}

#[test]
fn prefix_hash_stable_and_changes_on_brief_edit() {
    let mut l = ledger(100_000);
    l.push(Layer::StablePrefix, EntryKind::System, "identity", None);
    let brief = l.push(Layer::StablePrefix, EntryKind::Brief, "brief v1", None);
    l.push(Layer::MemoryDigest, EntryKind::MemoryDigest, "facts", None);
    let h1 = l.assemble().prefix_hash;
    // Body changes do not move the prefix.
    l.begin_turn();
    user(&mut l, "hello");
    let a = l.assemble();
    assert_eq!(a.prefix_hash, h1);
    assert_eq!(a.prefix.len(), 2);
    assert!(a.body.iter().all(|e| e.layer != Layer::StablePrefix));
    l.replace_text(brief, "brief v2");
    assert_ne!(l.assemble().prefix_hash, h1);
}

#[test]
fn assemble_is_in_layer_order() {
    let spill = MemSpill::default();
    let mut l = ledger(100_000);
    l.push_tool_result("t", "c", "r", &spill);
    user(&mut l, "u");
    l.push(Layer::RollingSummary, EntryKind::Summary, "s", None);
    l.push(Layer::MemoryDigest, EntryKind::RepoMap, "m", None);
    l.push(Layer::StablePrefix, EntryKind::System, "p", None);
    let a = l.assemble();
    let layers: Vec<Layer> = a.prefix.iter().chain(&a.body).map(|e| e.layer).collect();
    let mut sorted = layers.clone();
    sorted.sort();
    assert_eq!(layers, sorted);
    assert_eq!(layers.len(), 5);
}

#[test]
fn manifest_total_is_sum_of_entries() {
    let spill = MemSpill::default();
    let mut l = ledger(10_000);
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "sys",
        Some("brief.md".into()),
    );
    l.begin_turn();
    user(&mut l, "hello there");
    l.push_tool_result("read", "c", "file text", &spill);
    let m = l.manifest();
    assert_eq!(m.total, m.entries.iter().map(|e| e.tokens).sum::<u32>());
    assert_eq!(m.total, l.used_tokens());
    assert_eq!(m.window, 10_000);
    assert_eq!(m.turn, 1);
    assert_eq!(m.entries[0].source.as_deref(), Some("brief.md"));
    let json = serde_json::to_value(&m).unwrap();
    assert_eq!(json["entries"][2]["kind"]["kind"], "tool_result");
}

#[test]
fn context_line_at_0_41_and_100_percent() {
    let mut l = ledger(200_000);
    assert_eq!(
        l.context_line("09:00"),
        "Context ░░░░░░░░░░ 0% · 0k of 200k · compacts at 60% · last compaction never · 0 spilled"
    );
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "s".repeat(82_000),
        None,
    );
    assert_eq!(
        l.context_line("09:00"),
        "Context ▓▓▓▓▓░░░░░ 41% · 82k of 200k · compacts at 60% · last compaction never · 0 spilled"
    );
    assert_eq!(
        l.context_line_plain("09:00"),
        "Context #####----- 41% · 82k of 200k · compacts at 60% · last compaction never · 0 spilled"
    );
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "s".repeat(118_000),
        None,
    );
    assert_eq!(
        l.context_line("09:00"),
        "Context ▓▓▓▓▓▓▓▓▓▓ 100% · 200k of 200k · compacts at 60% · last compaction never · 0 spilled"
    );
}

#[test]
fn context_line_stamps_compaction_and_counts_spills() {
    let spill = MemSpill::default();
    let mut l = ledger(200_000);
    for _ in 0..6 {
        l.begin_turn();
        user(&mut l, "a turn");
    }
    l.push_tool_result("bash", "c", &"y".repeat(5_000), &spill);
    l.compact(&FakeSummarizer::default());
    assert!(
        l.context_line("21:40")
            .ends_with("last compaction 21:40 · 1 spilled")
    );
    // The stamp sticks; a later clock does not move it.
    assert!(l.context_line("22:05").contains("last compaction 21:40"));
}

#[test]
fn recalibrate_scales_counts_and_clamps() {
    let mut l = Ledger::new(Budget::new(100_000), Heuristic);
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "a".repeat(700),
        None,
    );
    assert_eq!(l.used_tokens(), 200);
    l.recalibrate(300);
    assert!((l.calibration_factor() - 1.5).abs() < 1e-9);
    assert_eq!(l.used_tokens(), 300);
    l.recalibrate(10_000);
    assert_eq!(l.calibration_factor(), 2.0);
    l.recalibrate(1);
    assert_eq!(l.calibration_factor(), 0.5);
}

fn every_live_result_has_its_call(l: &Ledger) -> bool {
    l.entries()
        .iter()
        .filter(|e| e.layer == Layer::LiveToolResults)
        .all(|e| {
            let id = match &e.kind {
                EntryKind::ToolResult { call_id, .. } | EntryKind::Stub { call_id, .. } => call_id,
                _ => return true,
            };
            l.entries()
                .iter()
                .any(|c| matches!(&c.kind, EntryKind::ToolCall { call_id, .. } if call_id == id))
        })
}

/// Records what it was given.
struct Recorder(std::sync::Mutex<Vec<(Vec<EntryKind>, Option<StructuredSummary>)>>);

impl Summarizer for Recorder {
    fn summarize(
        &self,
        entries: &[&govrun_context::Entry],
        previous: Option<&StructuredSummary>,
    ) -> StructuredSummary {
        self.0.lock().unwrap().push((
            entries.iter().map(|e| e.kind.clone()).collect(),
            previous.cloned(),
        ));
        let n = self.0.lock().unwrap().len();
        StructuredSummary {
            goal: format!("goal {n}"),
            in_progress: vec![format!("step {n}")],
            done: vec![format!("done {n}")],
            ..Default::default()
        }
    }
}

#[test]
fn old_summary_is_base_not_candidate() {
    let rec = Recorder(std::sync::Mutex::new(Vec::new()));
    let mut l = ledger(100_000);
    for _ in 0..6 {
        l.begin_turn();
        user(&mut l, "turn text");
    }
    l.compact(&rec);
    for _ in 0..3 {
        l.begin_turn();
        user(&mut l, "turn text");
    }
    l.compact(&rec);
    let calls = rec.0.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for (kinds, _) in calls.iter() {
        assert!(kinds.iter().all(|k| *k != EntryKind::Summary), "{kinds:?}");
    }
    assert!(calls[0].1.is_none());
    assert_eq!(calls[1].1.as_ref().unwrap().goal, "goal 1");
    let s = l.summary().unwrap();
    assert_eq!(s.goal, "goal 2");
    assert_eq!(s.in_progress, vec!["step 2"]);
    assert_eq!(s.done, vec!["done 1", "done 2"]);
    assert_eq!(
        l.entries()
            .iter()
            .filter(|e| e.kind == EntryKind::Summary)
            .count(),
        1
    );
}

#[test]
fn tool_call_with_live_result_is_not_folded() {
    let spill = MemSpill::default();
    let mut l = ledger(100_000);
    l.begin_turn();
    user(&mut l, "go");
    let c = call(&mut l, "read", "k1", "{\"path\": \"a.rs\"}");
    let r = l.push_tool_result("read", "k1", "body", &spill);
    l.pin(r);
    for _ in 0..6 {
        l.begin_turn();
        user(&mut l, "next");
    }
    l.compact(&FakeSummarizer::default());
    assert!(l.get(r).is_some());
    assert!(l.get(c).is_some(), "call folded while its result is live");
}

// ------------------------------------------------------------------ proptest

#[derive(Debug, Clone)]
enum Op {
    User(usize),
    Assistant(usize),
    Tool(usize),
    Consume(usize),
    Pin(usize),
    Demote,
    Compact,
    Turn,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (1usize..400).prop_map(Op::User),
        (1usize..400).prop_map(Op::Assistant),
        (1usize..9_000).prop_map(Op::Tool),
        any::<usize>().prop_map(Op::Consume),
        any::<usize>().prop_map(Op::Pin),
        Just(Op::Demote),
        Just(Op::Compact),
        Just(Op::Turn),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn protected_entries_always_assembled(ops in prop::collection::vec(op(), 1..80)) {
        let spill = MemSpill::default();
        let mut l = Ledger::new(Budget::new(50_000), Heuristic);
        l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
        let mut calls: Vec<String> = Vec::new();
        let mut pinned: Vec<EntryId> = Vec::new();
        let mut n = 0usize;
        for o in ops {
            match o {
                Op::User(len) => { l.push(Layer::RecentWindow, EntryKind::UserTurn, "u".repeat(len), None); }
                Op::Assistant(len) => { l.push(Layer::RecentWindow, EntryKind::AssistantTurn, "a".repeat(len), Some("src/x.rs".into())); }
                Op::Tool(len) => {
                    n += 1;
                    let id = format!("c{n}");
                    l.push(Layer::RecentWindow, EntryKind::ToolCall { tool: "read".into(), call_id: id.clone() }, "{}", None);
                    l.push_tool_result("read", &id, &"r".repeat(len), &spill);
                    calls.push(id);
                }
                Op::Consume(i) => if !calls.is_empty() { l.mark_consumed(&calls[i % calls.len()]); },
                Op::Pin(i) => {
                    let ids: Vec<EntryId> = l.entries().iter().map(|e| e.id).collect();
                    let id = ids[i % ids.len()];
                    l.pin(id);
                    pinned.push(id);
                }
                Op::Demote => { l.demote(&spill); }
                Op::Compact => {
                    let before = l.used_tokens();
                    let r = l.compact(&FakeSummarizer::default());
                    prop_assert_eq!(r.before, before);
                }
                Op::Turn => { l.begin_turn(); }
            }

            let assembled = l.assemble().ids();
            let turn = l.current_turn();
            let recent = u32::from(l.budget().recent_turns);
            if let Some(u) = l.current_user_message() {
                prop_assert!(assembled.contains(&u));
            }
            for e in l.entries() {
                if e.layer == Layer::RecentWindow && e.turn + recent > turn {
                    prop_assert!(assembled.contains(&e.id));
                }
            }
            for id in &pinned {
                prop_assert!(l.get(*id).is_some(), "pinned entry {:?} dropped", id);
                prop_assert!(assembled.contains(id));
            }
            prop_assert_eq!(l.manifest().total, l.used_tokens());
            prop_assert!(every_live_result_has_its_call(&l));
        }
    }

    #[test]
    fn compaction_keeps_calls_of_live_results(ops in prop::collection::vec(op(), 1..80)) {
        let spill = MemSpill::default();
        let mut l = Ledger::new(Budget::new(50_000), Heuristic);
        let mut n = 0usize;
        for o in ops {
            match o {
                Op::User(len) => { l.push(Layer::RecentWindow, EntryKind::UserTurn, "u".repeat(len), None); }
                Op::Tool(len) => {
                    n += 1;
                    let id = format!("c{n}");
                    l.push(Layer::RecentWindow, EntryKind::ToolCall { tool: "read".into(), call_id: id.clone() }, "{}", None);
                    l.push_tool_result("read", &id, &"r".repeat(len), &spill);
                }
                Op::Consume(i) => { if n > 0 { l.mark_consumed(&format!("c{}", i % n + 1)); } }
                Op::Demote => { l.demote(&spill); }
                Op::Turn => { l.begin_turn(); }
                _ => {
                    l.compact(&FakeSummarizer::default());
                    prop_assert!(every_live_result_has_its_call(&l));
                }
            }
        }
        l.compact(&FakeSummarizer::default());
        prop_assert!(every_live_result_has_its_call(&l));
    }

    #[test]
    fn recent_window_survives_compaction(turns in 1u32..12, per_turn in 1usize..4) {
        let mut l = Ledger::new(Budget::new(50_000), Heuristic);
        let mut by_turn: Vec<(u32, EntryId)> = Vec::new();
        for _ in 0..turns {
            let t = l.begin_turn();
            for _ in 0..per_turn {
                by_turn.push((t, l.push(Layer::RecentWindow, EntryKind::AssistantTurn, "text", None)));
            }
        }
        l.compact(&FakeSummarizer::default());
        let recent = u32::from(l.budget().recent_turns);
        for (t, id) in by_turn {
            let kept = l.get(id).is_some();
            prop_assert_eq!(kept, t + recent > turns);
        }
    }
}

#[test]
fn context_line_used_reads_the_given_count_not_the_estimate() {
    let mut l = ledger(200_000);
    l.push(
        Layer::StablePrefix,
        EntryKind::System,
        "s".repeat(82_000),
        None,
    );
    assert_eq!(
        l.context_line_used("09:00", 120_000),
        "Context ▓▓▓▓▓▓░░░░ 60% · 120k of 200k · compacts at 60% · last compaction never · 0 spilled"
    );
}

#[test]
fn rewind_to_drops_later_turns_and_renumbers() {
    let mut l = ledger(200_000);
    l.push(Layer::StablePrefix, EntryKind::System, "system", None);
    let mut ids = Vec::new();
    for t in 1..=4u32 {
        assert_eq!(l.begin_turn(), t);
        let u = user(&mut l, &format!("ask {t}"));
        let a = l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            format!("answer {t}"),
            None,
        );
        call(&mut l, "read", &format!("c{t}"), "{}");
        let r = l.push(
            Layer::LiveToolResults,
            EntryKind::ToolResult {
                tool: "read".into(),
                call_id: format!("c{t}"),
            },
            "result",
            None,
        );
        ids.push((u, a, r));
    }
    assert_eq!(l.rewind_reach(), 1);
    // Nothing after the current turn to rewind.
    assert_eq!(l.rewind_to(5), Ok(0));
    assert_eq!(l.current_turn(), 4);
    // Back to before turn 3: turns 3 and 4 go, the prefix stays.
    assert_eq!(l.rewind_to(3), Ok(8));
    assert_eq!(l.current_turn(), 2);
    for (t, (u, a, r)) in ids.iter().enumerate() {
        let kept = t < 2;
        assert_eq!(l.get(*u).is_some(), kept);
        assert_eq!(l.get(*a).is_some(), kept);
        assert_eq!(l.get(*r).is_some(), kept);
    }
    assert!(l.entries().iter().any(|e| e.kind == EntryKind::System));
    // The next turn is turn 3 again, and carries that number.
    assert_eq!(l.begin_turn(), 3);
    let again = user(&mut l, "ask 3 again");
    assert_eq!(l.get(again).unwrap().turn, 3);
    // A turn whose message a fold took is refused with the reach.
    for _ in 0..6 {
        l.begin_turn();
        user(&mut l, "more");
    }
    l.compact(&FakeSummarizer::default());
    let reach = l.rewind_reach();
    assert!(reach > 1, "{reach}");
    assert_eq!(l.rewind_to(1), Err(reach));
    assert_eq!(l.current_turn(), 9);
}
