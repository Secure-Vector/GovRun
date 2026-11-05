//! `/compact` as a plan: deterministic steps with savings, the same plan
//! applied, stale plans refused.

use govrun_context::{
    Budget, CompactOpts, CompactStepKind, ContextError, EntryKind, Heuristic, Layer, Ledger,
    MemSpill, SPILL_DIR, SpillStore,
};

/// About `tokens` tokens by the heuristic, in lines of 20 tokens.
fn text(tag: &str, tokens: u32) -> String {
    let line = format!("{tag} {}", "z".repeat(70 - tag.len() - 1));
    vec![line; (tokens / 20).max(1) as usize].join("\n")
}

fn ledger(window: u32) -> Ledger {
    let mut l = Ledger::new(
        Budget {
            tool_result_cap: 50_000,
            ..Budget::new(window)
        },
        Heuristic,
    );
    l.push(Layer::StablePrefix, EntryKind::System, "system rules", None);
    l.push(Layer::StablePrefix, EntryKind::Brief, "the brief", None);
    l
}

fn call(l: &mut Ledger, id: &str, input: &str, result: &str, seen: bool) {
    let spill = MemSpill::default();
    l.push(
        Layer::RecentWindow,
        EntryKind::ToolCall {
            tool: if input.contains("command") {
                "bash".into()
            } else {
                "read".into()
            },
            call_id: id.into(),
        },
        input,
        None,
    );
    let tool = if input.contains("command") {
        "bash"
    } else {
        "read"
    };
    l.push_tool_result(tool, id, result, &spill);
    if seen {
        l.mark_consumed(id);
    }
}

/// Ten turns: a message, a reply and one seen read each; turn 8 has a
/// 5k message; turn 10 has a 5k `cargo test` output not yet seen.
fn scripted() -> Ledger {
    let mut l = ledger(100_000);
    for t in 1..=10 {
        l.begin_turn();
        let msg = if t == 8 {
            text("big-message", 5_000)
        } else {
            text(&format!("user{t}"), 500)
        };
        l.push(Layer::RecentWindow, EntryKind::UserTurn, msg, None);
        l.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            text(&format!("reply{t}"), 300),
            None,
        );
        if t == 10 {
            call(
                &mut l,
                "c10",
                r#"{"command":"cargo test"}"#,
                &text("test-output", 5_000),
                false,
            );
        } else {
            call(
                &mut l,
                &format!("c{t}"),
                &format!(r#"{{"path":"src/f{t}.rs"}}"#),
                &text(&format!("file{t}"), 1_500),
                true,
            );
        }
    }
    l
}

#[test]
fn the_plan_has_three_steps_with_counts_and_savings_and_predicts_the_result() {
    let mut l = scripted();
    let plan = l.plan_compaction(&CompactOpts::default());
    assert_eq!(plan.steps.len(), 3, "{:#?}", plan.steps);
    assert_eq!(
        plan.steps[0].kind,
        CompactStepKind::Demote {
            count: 9,
            older_than_turn: 10
        }
    );
    assert_eq!(
        plan.steps[1].kind,
        CompactStepKind::Spill {
            count: 2,
            names: vec!["a message".into(), "cargo test".into()]
        }
    );
    match &plan.steps[2].kind {
        CompactStepKind::Fold {
            turns,
            focused,
            estimated_cost_micro_usd,
            input_tokens,
        } => {
            assert_eq!(*turns, 1..=6);
            assert!(focused.is_none());
            assert_eq!(*estimated_cost_micro_usd, 0);
            assert!(*input_tokens > 0);
        }
        other => panic!("{other:?}"),
    }
    assert!(plan.steps.iter().all(|s| s.saving > 0));
    let total: u32 = plan.steps.iter().map(|s| s.saving).sum();
    assert_eq!(total, plan.before - plan.after);
    assert_eq!(
        plan.steps[0].label(),
        "demote 9 tool results older than turn 10 to stubs"
    );
    assert_eq!(
        plan.steps[1].label(),
        format!("spill 2 results over 4k to {SPILL_DIR} (a message, cargo test)")
    );
    assert_eq!(
        plan.steps[2].label(),
        "fold turns 1–6 into one summary (structured, offline)"
    );
    assert!(plan.keeps.contains(&"your first message".to_string()));
    assert!(plan.keeps.contains(&"the last 4 turns".to_string()));

    // Planning changed nothing.
    let again = l.plan_compaction(&CompactOpts::default());
    assert_eq!(plan, again);

    let spill = MemSpill::default();
    let r = l.apply_plan(&plan, None, &spill).unwrap();
    assert_eq!(r.before, plan.before);
    assert_eq!(r.after, plan.after, "the plan predicted the result");
    assert_eq!(l.request_tokens(), plan.after);
    assert_eq!((r.stubs, r.spilled), (9, 2));
    assert_eq!(r.folded, Some(1..=6));
    // The first message and the last four turns are verbatim.
    assert!(
        l.entries()
            .iter()
            .any(|e| e.kind == EntryKind::UserTurn && e.text.starts_with("user1 "))
    );
    for t in 7..=10 {
        assert!(
            l.entries()
                .iter()
                .any(|e| e.text.starts_with(&format!("reply{t} "))),
            "turn {t}"
        );
    }
    assert!(spill.len() >= 2);
}

#[test]
fn a_stale_plan_is_refused() {
    let mut l = scripted();
    let plan = l.plan_compaction(&CompactOpts::default());
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "one more", None);
    assert_eq!(
        l.apply_plan(&plan, None, &MemSpill::default()),
        Err(ContextError::StalePlan)
    );
    // A fresh plan applies.
    let plan = l.plan_compaction(&CompactOpts::default());
    assert!(l.apply_plan(&plan, None, &MemSpill::default()).is_ok());
}

#[test]
fn a_target_stops_the_plan_as_soon_as_it_is_reached() {
    let l = scripted();
    let before = l.request_tokens();
    let plan = l.plan_compaction(&CompactOpts {
        target_tokens: Some(before - 1_000),
        ..CompactOpts::default()
    });
    assert_eq!(plan.steps.len(), 1);
    assert!(matches!(
        plan.steps[0].kind,
        CompactStepKind::Demote { count: 1, .. }
    ));
    let pct = l.plan_compaction(&CompactOpts {
        target_pct: Some(99),
        ..CompactOpts::default()
    });
    assert!(pct.is_empty(), "already under 99%");
}

#[test]
fn a_focused_summary_is_the_folds_text() {
    let mut l = scripted();
    let plan = l.plan_compaction(&CompactOpts {
        focus: Some("auth".into()),
        ..CompactOpts::default()
    });
    assert!(matches!(
        &plan.steps[2].kind,
        CompactStepKind::Fold { focused: Some(t), .. } if t == "auth"
    ));
    assert!(l.fold_text(&plan).contains("reply2 "));
    let r = l
        .apply_plan(
            &plan,
            Some("auth: tokens rotate hourly".into()),
            &MemSpill::default(),
        )
        .unwrap();
    assert_eq!(r.focused.as_deref(), Some("auth"));
    assert!(
        l.entries()
            .iter()
            .any(|e| e.kind == EntryKind::Summary && e.text.contains("auth: tokens rotate hourly"))
    );
    assert!(r.note(false).ends_with("focused on \"auth\""));
}

#[test]
fn nothing_to_compact_under_ten_percent_or_without_foldable_turns() {
    let mut small = ledger(200_000);
    small.begin_turn();
    small.push(
        Layer::RecentWindow,
        EntryKind::UserTurn,
        text("hi", 12_000),
        None,
    );
    let plan = small.plan_compaction(&CompactOpts::default());
    assert!(plan.is_empty());
    assert_eq!(plan.nothing_line(), "nothing to compact · 12k of 200k");

    // 35% of the window, but only three recent turns and nothing seen.
    let mut recent = ledger(30_000);
    for t in 1..=3 {
        recent.begin_turn();
        recent.push(
            Layer::RecentWindow,
            EntryKind::UserTurn,
            text(&format!("u{t}"), 3_500),
            None,
        );
    }
    assert!(recent.plan_compaction(&CompactOpts::default()).is_empty());
}

#[test]
fn the_soft_cap_is_bounded() {
    let mut l = ledger(100_000);
    assert_eq!(l.set_soft_cap(9), None);
    assert_eq!(l.set_soft_cap(96), None);
    assert_eq!(l.budget().soft_cap_pct, 60);
    assert_eq!(l.set_soft_cap(10), Some(60));
    assert_eq!(l.set_soft_cap(95), Some(10));
    assert_eq!(l.budget().soft_cap_pct, 95);
}

#[test]
fn a_spilled_message_is_redacted_in_the_file_and_the_stub() {
    let mut l = ledger(100_000);
    l.set_redactor(std::sync::Arc::new(|t: &str| {
        t.replace("hunter2-SECRET", "[redacted]")
    }));
    for t in 1..=6 {
        l.begin_turn();
        let msg = if t == 2 {
            format!("password hunter2-SECRET\n{}", text("paste", 5_000))
        } else {
            text(&format!("user{t}"), 2_000)
        };
        l.push(Layer::RecentWindow, EntryKind::UserTurn, msg, None);
    }
    let plan = l.plan_compaction(&CompactOpts {
        target_tokens: Some(l.request_tokens() - 1_000),
        ..CompactOpts::default()
    });
    assert!(matches!(
        plan.steps[0].kind,
        CompactStepKind::Spill { count: 1, .. }
    ));
    let spill = MemSpill::default();
    l.apply_plan(&plan, None, &spill).unwrap();
    let stub = l
        .entries()
        .iter()
        .find(|e| e.text.contains(SPILL_DIR))
        .expect("stub");
    assert!(stub.text.contains("password [redacted]"), "{}", stub.text);
    assert!(!stub.text.contains("hunter2-SECRET"));
    let key = stub
        .text
        .split(&format!("{SPILL_DIR}/"))
        .nth(1)
        .and_then(|r| r.split(".txt").next())
        .unwrap()
        .to_string();
    let bytes = stub
        .text
        .trim_start_matches('[')
        .split(' ')
        .next()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let file = spill
        .get(&govrun_context::SpillHandle { key, bytes }, None)
        .expect("spilled");
    assert!(file.starts_with("password [redacted]"));
    assert!(!file.contains("hunter2-SECRET"));
}
