//! Any ledger state renders to a valid Messages API alternation in which
//! every tool_use is answered by a tool_result in the next message.

use std::collections::HashSet;

use govrun_agent::render;
use govrun_context::{Budget, EntryKind, FakeSummarizer, Heuristic, Layer, Ledger, MemSpill};
use govrun_provider::{Block, Message, Role};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    NewTurn,
    User(String),
    Assistant(String),
    Call(u8),
    Result(u8, String),
    Note,
    Consume(u8),
    Demote,
    Compact,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::NewTurn),
        "[a-z ]{0,12}".prop_map(Op::User),
        "[a-z ]{0,12}".prop_map(Op::Assistant),
        (0u8..6).prop_map(Op::Call),
        ((0u8..8), "[a-z ]{0,40}").prop_map(|(i, s)| Op::Result(i, s)),
        Just(Op::Note),
        (0u8..6).prop_map(Op::Consume),
        Just(Op::Demote),
        Just(Op::Compact),
    ]
}

fn apply(ops: &[Op]) -> Ledger {
    let mut l = Ledger::new(
        Budget {
            recent_turns: 1,
            demote_after_turns: 0,
            tool_result_cap: 8,
            ..Budget::default()
        },
        Heuristic,
    );
    l.push(Layer::StablePrefix, EntryKind::System, "system", None);
    let spill = MemSpill::default();
    for op in ops {
        match op {
            Op::NewTurn => {
                l.begin_turn();
            }
            Op::User(s) => {
                l.push(Layer::RecentWindow, EntryKind::UserTurn, s.clone(), None);
            }
            Op::Assistant(s) => {
                l.push(
                    Layer::RecentWindow,
                    EntryKind::AssistantTurn,
                    s.clone(),
                    None,
                );
            }
            Op::Call(i) => {
                l.push(
                    Layer::RecentWindow,
                    EntryKind::ToolCall {
                        tool: "read".into(),
                        call_id: format!("c{i}"),
                    },
                    format!("{{\"path\":\"f{i}\"}}"),
                    None,
                );
            }
            Op::Result(i, s) => {
                l.push_tool_result("read", &format!("c{i}"), s, &spill);
            }
            Op::Note => {
                l.push(
                    Layer::RecentWindow,
                    EntryKind::Sensor {
                        tool: "loop".into(),
                    },
                    "note",
                    None,
                );
            }
            Op::Consume(i) => {
                l.mark_consumed(&format!("c{i}"));
            }
            Op::Demote => {
                l.demote(&spill);
            }
            Op::Compact => {
                l.compact(&FakeSummarizer::default());
            }
        }
    }
    l
}

fn check(messages: &[Message]) -> Result<(), String> {
    if let Some(first) = messages.first() {
        if first.role != Role::User {
            return Err("first message is not the user".into());
        }
    }
    for (i, m) in messages.iter().enumerate() {
        if m.blocks.is_empty() {
            return Err(format!("message {i} is empty"));
        }
        if i > 0 && messages[i - 1].role == m.role {
            return Err(format!("messages {} and {i} share a role", i - 1));
        }
        for b in &m.blocks {
            if let Block::Text(t) = b {
                if t.trim().is_empty() {
                    return Err(format!("empty text in message {i}"));
                }
            }
        }
        let uses: Vec<&str> = m
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if !uses.is_empty() {
            if m.role != Role::Assistant {
                return Err(format!("tool_use in a user message {i}"));
            }
            let next = messages
                .get(i + 1)
                .ok_or_else(|| format!("tool_use in message {i} has no next message"))?;
            // The results lead the next message, one per use, in order.
            let lead: Vec<&str> = next
                .blocks
                .iter()
                .map_while(|b| match b {
                    Block::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                    _ => None,
                })
                .collect();
            if lead != uses {
                return Err(format!(
                    "message {} answers {lead:?}, expected {uses:?}",
                    i + 1
                ));
            }
        }
        let results: HashSet<&str> = m
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                _ => None,
            })
            .collect();
        if !results.is_empty() {
            let prev: HashSet<&str> = i
                .checked_sub(1)
                .map(|p| {
                    messages[p]
                        .blocks
                        .iter()
                        .filter_map(|b| match b {
                            Block::ToolUse { id, .. } => Some(id.as_str()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !results.is_subset(&prev) {
                return Err(format!(
                    "message {i} answers a tool_use that is not just before it"
                ));
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn any_ledger_renders_to_a_valid_alternation(ops in proptest::collection::vec(op(), 0..40)) {
        let ledger = apply(&ops);
        let messages = render::messages(&ledger.assemble());
        if let Err(e) = check(&messages) {
            prop_assert!(false, "{e}\n{messages:#?}");
        }
    }
}

#[test]
fn stubs_point_at_the_spill_path() {
    let mut l = Ledger::new(Budget::default(), Heuristic);
    let spill = MemSpill::default();
    l.begin_turn();
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "go", None);
    l.push(
        Layer::RecentWindow,
        EntryKind::ToolCall {
            tool: "read".into(),
            call_id: "c1".into(),
        },
        "{\"path\":\"a\"}",
        None,
    );
    l.push_tool_result("read", "c1", "contents", &spill);
    l.mark_consumed("c1");
    l.demote(&spill);
    let messages = render::messages(&l.assemble());
    let Block::ToolResult {
        content, is_error, ..
    } = &messages[2].blocks[0]
    else {
        panic!("{messages:#?}");
    };
    assert!(content.contains("full output: read .govrun/spill/"));
    assert!(!is_error);
}

#[test]
fn memory_digest_goes_to_an_uncached_system_block() {
    let mut l = Ledger::new(Budget::default(), Heuristic);
    l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
    l.push(Layer::MemoryDigest, EntryKind::MemoryDigest, "facts", None);
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "hi", None);
    let a = l.assemble();
    let system = render::system(&a);
    // L0, the conduct block, then L1.
    assert_eq!(system.len(), 3);
    assert!(system[0].cache && system[1].cache && !system[2].cache);
    assert_eq!(system[1].text, govrun_govern::floor::CONDUCT);
    assert_eq!(system[2].text, "facts");
    assert_eq!(render::messages(&a).len(), 1);
}

#[test]
fn delegation_guidance_is_sent_only_with_the_agent_tool() {
    let mut l = Ledger::new(Budget::default(), Heuristic);
    l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
    l.push(Layer::MemoryDigest, EntryKind::MemoryDigest, "facts", None);
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "hi", None);
    let a = l.assemble();
    let without = render::system_for(&a, false, false);
    assert!(without.iter().all(|b| b.text != render::DELEGATION));
    assert_eq!(without, render::system(&a));
    let with = render::system_for(&a, false, true);
    // L0, the conduct block, the delegation block (cached), then L1.
    assert_eq!(with.len(), 4);
    assert_eq!(with[1].text, govrun_govern::floor::CONDUCT);
    assert_eq!(with[2].text, render::DELEGATION);
    assert!(with[2].cache);
    assert_eq!(with[3].text, "facts");
    assert!(render::DELEGATION.split_whitespace().count() < 120);
    assert!(render::DELEGATION.is_ascii());
}

#[test]
fn review_guidance_is_sent_only_while_review_is_on() {
    let mut l = Ledger::new(Budget::default(), Heuristic);
    l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
    l.push(Layer::MemoryDigest, EntryKind::MemoryDigest, "facts", None);
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "hi", None);
    let a = l.assemble();
    // Off: byte for byte what is sent today.
    let off = render::system_full(&a, false, false, false);
    assert_eq!(off, render::system(&a));
    assert!(off.iter().all(|b| b.text != render::REVIEW));
    // On: one short uncached block at the very end; everything before it
    // is what review off sends, byte for byte.
    let on = render::system_full(&a, false, false, true);
    assert_eq!(on.len(), off.len() + 1);
    assert_eq!(&on[..off.len()], &off[..]);
    let last = on.last().unwrap();
    assert_eq!(last.text, render::REVIEW);
    assert!(!last.cache, "outside the cached prefix");
    // With the delegation block and the vision line: still last.
    let both = render::system_full(&a, true, true, true);
    assert_eq!(
        &both[..both.len() - 1],
        &render::system_for(&a, true, true)[..]
    );
    assert_eq!(both.last().unwrap().text, render::REVIEW);
    assert_eq!(
        render::system_for(&a, false, true),
        render::system_full(&a, false, true, false)
    );
    let r = render::REVIEW;
    // Short enough to send uncached on every request while review is on.
    assert!(r.split_whitespace().count() < 150);
    assert!(r.is_ascii());
    // The harness holds acting steps until the agent asks: the block says
    // so, names the kinds of step, and says what to send.
    for w in [
        "decide",
        "goal_done",
        "advice",
        "routine",
        "holds",
        "clicking",
        "a move in a game",
        "alternatives",
        "not permission",
        // A yes/no on the agent's own plan gets a yes: it offers a choice
        // and asks about what could go wrong instead.
        "choice",
        "what it could lose",
        "Never ask it to confirm",
    ] {
        assert!(r.contains(w), "{w}");
    }
    // No slash command of any kind: the model is never told one.
    assert!(!r.contains('/'), "{r}");
}

/// Turning review on never moves a cache breakpoint nor changes a block up
/// to one: with a small (uncached) L1 and with a large (cached) one.
#[test]
fn review_on_keeps_every_cache_breakpoint_and_the_bytes_before_it() {
    let model = govrun_provider::ModelInfo::from_override("claude-sonnet-5", 200_000);
    for facts in ["facts".to_string(), "fact ".repeat(3000)] {
        let mut l = Ledger::new(Budget::default(), Heuristic);
        l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
        l.push(Layer::MemoryDigest, EntryKind::MemoryDigest, &facts, None);
        l.push(Layer::RecentWindow, EntryKind::UserTurn, "hi", None);
        let a = l.assemble();
        for (vision, delegation) in [(false, false), (true, true)] {
            let body = |review: bool| {
                let req = govrun_provider::Request {
                    system: render::system_full(&a, vision, delegation, review),
                    messages: render::messages(&a),
                    max_output: 1024,
                    ..Default::default()
                };
                govrun_provider::anthropic::request_body(&model, &req)["system"]
                    .as_array()
                    .unwrap()
                    .clone()
            };
            let (off, on) = (body(false), body(true));
            let marks = |s: &[serde_json::Value]| -> Vec<usize> {
                (0..s.len())
                    .filter(|&i| s[i].get("cache_control").is_some())
                    .collect()
            };
            assert!(!marks(&off).is_empty());
            assert_eq!(marks(&on), marks(&off), "{} chars of L1", facts.len());
            let last = *marks(&off).last().unwrap();
            assert_eq!(&on[..=last], &off[..=last]);
            assert_eq!(on.len(), off.len() + 1);
        }
    }
}

#[test]
fn canonical_input_sorts_keys() {
    let a = serde_json::json!({"b": 1, "a": {"d": 2, "c": 3}});
    assert_eq!(render::canonical(&a), r#"{"a":{"c":3,"d":2},"b":1}"#);
}
