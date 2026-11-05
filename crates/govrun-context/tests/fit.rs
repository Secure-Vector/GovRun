//! The hard guard: the request is fitted under `window - reserve` before
//! every call, cheapest measure first, and never at the expense of L0/L1,
//! the first user message or the last four turns.

use govrun_context::{
    Budget, ContextError, EntryKind, FakeSummarizer, FitAction, Heuristic, Layer, Ledger, MemSpill,
    SPILL_DIR,
};

/// About `tokens` tokens by the heuristic, in lines of 20 tokens.
fn text(tag: &str, tokens: u32) -> String {
    let line = format!("{tag} {}", "x".repeat(70 - tag.len() - 1));
    let n = (tokens / 20).max(1) as usize;
    vec![line; n].join("\n")
}

const SYSTEM: &str = "You are a careful coding agent.";

fn base(window: u32) -> Ledger {
    let mut l = Ledger::new(
        Budget {
            soft_cap_pct: 100,
            tool_result_cap: 50_000,
            ..Budget::new(window)
        },
        Heuristic,
    );
    l.push(Layer::StablePrefix, EntryKind::System, SYSTEM, None);
    l
}

/// `n` turns: user, assistant, one call and its seen result.
fn conversation(l: &mut Ledger, n: u32, user: u32, assistant: u32, result: u32) {
    let spill = MemSpill::default();
    for t in 1..=n {
        l.begin_turn();
        l.push(
            Layer::RecentWindow,
            EntryKind::UserTurn,
            text(&format!("user{t}"), user),
            None,
        );
        l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            text(&format!("assistant{t}"), assistant),
            None,
        );
        let id = format!("c{t}");
        l.push(
            Layer::RecentWindow,
            EntryKind::ToolCall {
                tool: "read".into(),
                call_id: id.clone(),
            },
            format!("{{\"path\":\"f{t}.rs\"}}"),
            None,
        );
        l.push_tool_result("read", &id, &text(&format!("result{t}"), result), &spill);
        l.mark_consumed(&id);
    }
}

fn user_text(l: &Ledger, t: u32) -> Option<String> {
    l.entries()
        .iter()
        .find(|e| e.kind == EntryKind::UserTurn && e.text.starts_with(&format!("user{t} ")))
        .map(|e| e.text.clone())
}

#[test]
fn under_the_limit_nothing_happens() {
    let mut l = base(200_000);
    conversation(&mut l, 3, 100, 100, 100);
    let before = l.entries().to_vec();
    let r = l
        .fit(
            200_000,
            16_000,
            &FakeSummarizer::default(),
            &MemSpill::default(),
        )
        .unwrap();
    assert!(r.actions.is_empty());
    assert_eq!(l.entries(), &before[..]);
}

#[test]
fn seen_results_are_demoted_first_and_only_as_far_as_needed() {
    let mut l = base(30_000);
    conversation(&mut l, 20, 200, 200, 1_500);
    // About 38k; limit 14k.
    let r = l
        .fit(
            30_000,
            16_000,
            &FakeSummarizer::default(),
            &MemSpill::default(),
        )
        .unwrap();
    assert!(
        matches!(
            r.actions.as_slice(),
            [FitAction::Compacted(c)] if c.stubs > 0 && c.spilled == 0 && c.folded.is_none()
        ),
        "{:?}",
        r.actions
    );
    assert!(r.after <= 14_000);
    // The newest results were not needed, so they stayed.
    let live = l
        .entries()
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::ToolResult { .. }))
        .count();
    assert!(live > 0, "demotion went further than needed");
}

#[test]
fn a_huge_entry_is_spilled_with_a_head_and_its_path() {
    let mut l = base(30_000);
    conversation(&mut l, 1, 100, 100, 100);
    l.begin_turn();
    l.push(
        Layer::RecentWindow,
        EntryKind::UserTurn,
        text("paste", 20_000),
        None,
    );
    let spill = MemSpill::default();
    let r = l
        .fit(30_000, 16_000, &FakeSummarizer::default(), &spill)
        .unwrap();
    assert!(
        r.actions
            .iter()
            .any(|a| matches!(a, FitAction::Compacted(c) if c.spilled == 1)),
        "{:?}",
        r.actions
    );
    let stub = l
        .entries()
        .iter()
        .find(|e| e.text.contains(SPILL_DIR) && e.kind == EntryKind::UserTurn)
        .expect("stub");
    assert!(stub.text.lines().count() <= 21);
    assert!(stub.tokens < 1_000);
    assert!(!spill.is_empty());
}

#[test]
fn compaction_then_drops_keep_the_first_message_the_last_four_turns_and_l0() {
    let mut l = base(40_000);
    conversation(&mut l, 30, 1_000, 800, 100);
    // About 60k of conversation; limit 24k.
    let r = l
        .fit(
            40_000,
            16_000,
            &FakeSummarizer::default(),
            &MemSpill::default(),
        )
        .unwrap();
    assert!(r.after <= 24_000, "{} > limit", r.after);
    assert!(
        r.actions
            .iter()
            .any(|a| matches!(a, FitAction::Compacted(c) if c.folded.is_some()))
    );
    let dropped = r
        .actions
        .iter()
        .find_map(|a| match a {
            FitAction::Dropped { turns, .. } => Some(turns.clone()),
            _ => None,
        })
        .expect("a drop");
    assert!(dropped.windows(2).all(|w| w[0] < w[1]), "oldest first");
    let note = r
        .actions
        .iter()
        .find(|a| matches!(a, FitAction::Dropped { .. }))
        .unwrap()
        .note();
    assert!(note.starts_with("context: dropped turns "), "{note}");
    assert!(note.contains("(oldest)"));
    assert_eq!(l.drops(), dropped.len() as u32);
    assert!(user_text(&l, 1).is_some(), "first user message dropped");
    for t in 27..=30 {
        assert!(user_text(&l, t).is_some(), "turn {t} lost");
    }
    assert_eq!(l.entries()[0].text, SYSTEM);
}

#[test]
fn l0_and_l1_are_trimmed_last_and_then_the_window_is_too_small() {
    let mut l = base(20_000);
    l.push(
        Layer::StablePrefix,
        EntryKind::Brief,
        text("brief", 6_000),
        None,
    );
    l.push(
        Layer::MemoryDigest,
        EntryKind::RepoMap,
        text("map", 3_000),
        None,
    );
    l.push(
        Layer::MemoryDigest,
        EntryKind::MemoryDigest,
        text("fact", 3_000),
        None,
    );
    conversation(&mut l, 2, 100, 100, 100);
    // Limit 4k; the brief alone is 6k.
    let r = l.fit_with(
        20_000,
        16_000,
        &FakeSummarizer::default(),
        &MemSpill::default(),
    );
    let kinds: Vec<&str> = r
        .actions
        .iter()
        .map(|a| match a {
            FitAction::TrimmedRepoMap { .. } => "map",
            FitAction::TrimmedDigest { .. } => "digest",
            _ => "other",
        })
        .collect();
    assert!(kinds.ends_with(&["map", "digest"]), "{kinds:?}");
    let digest = l
        .entries()
        .iter()
        .find(|e| e.kind == EntryKind::MemoryDigest)
        .unwrap();
    assert_eq!(digest.text.lines().count(), 40);
    match r.error {
        Some(ContextError::WindowTooSmall { needed, window }) => {
            assert_eq!(window, 20_000);
            assert!(needed > 20_000);
            let msg = r.error.as_ref().unwrap().to_string();
            assert!(msg.starts_with("this model's window (20k) is too small for the brief"));
            assert!(msg.ends_with("pick a larger model with /model"));
        }
        other => panic!("{other:?}"),
    }
    // Brief untouched.
    assert!(
        l.entries()
            .iter()
            .any(|e| e.kind == EntryKind::Brief && e.tokens >= 5_000)
    );
}

#[test]
fn a_learned_estimate_ratio_trips_the_guard_earlier() {
    let mut l = base(40_000);
    conversation(&mut l, 12, 1_000, 400, 100);
    let used = l.request_tokens();
    // Fits at ratio 1.0 with a limit just above.
    let window = used + 16_000 + 500;
    let mut same = base(40_000);
    conversation(&mut same, 12, 1_000, 400, 100);
    assert!(
        same.fit(
            window,
            16_000,
            &FakeSummarizer::default(),
            &MemSpill::default()
        )
        .unwrap()
        .actions
        .is_empty()
    );
    // The provider keeps reporting 1.4x our estimate.
    for _ in 0..3 {
        // The provider counts 1.4x what the plain heuristic counts.
        let est = l.request_tokens();
        let raw = f64::from(est) / l.calibration_factor();
        l.calibrate(est, (raw * 1.4) as u32);
    }
    let f = l.calibration_factor();
    assert!(f > 1.25 && f < 1.4, "ratio {f}");
    let r = l
        .fit(
            window,
            16_000,
            &FakeSummarizer::default(),
            &MemSpill::default(),
        )
        .unwrap();
    assert!(!r.actions.is_empty(), "the guard did not trip");
}

#[test]
fn the_context_line_and_the_percentage_read_the_request_estimate() {
    let mut l = base(200_000);
    l.push(
        Layer::RecentWindow,
        EntryKind::UserTurn,
        text("u", 80_000),
        None,
    );
    l.set_overhead(2_000);
    let total = l.request_tokens();
    assert_eq!(total, l.used_tokens() + 2_000);
    let line = l.context_line("10:00");
    assert!(
        line.starts_with(&format!(
            "Context ▓▓▓▓▓░░░░░ 41% · {}k of 200k",
            (total + 500) / 1000
        )),
        "{line}"
    );
}
