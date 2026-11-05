//! Consumed results stay in context until its use reaches the
//! demotion threshold; a large one goes at once; artifacts name the file
//! that exists.

use govrun_context::{
    Budget, DEMOTE_AT_PCT, DirSpill, EntryKind, Layer, Ledger, MemSpill, SpillStore, TokenCounter,
};

/// One token per character: makes the numbers in these tests exact.
struct PerChar;
impl TokenCounter for PerChar {
    fn count(&self, text: &str) -> u32 {
        text.chars().count() as u32
    }
}

/// `n` read results of `tokens` each, all consumed, in one turn.
fn consumed_results(l: &mut Ledger, n: usize, tokens: usize, spill: &dyn SpillStore) {
    let turn = l.begin_turn();
    l.push(Layer::RecentWindow, EntryKind::UserTurn, "go", None);
    for i in 0..n {
        // Unique across calls: a spill handle is kept per call id.
        let id = format!("t{turn}c{i}");
        l.push(
            Layer::RecentWindow,
            EntryKind::ToolCall {
                tool: "read".into(),
                call_id: id.clone(),
            },
            format!("{{\"path\": \"f{i}.txt\"}}"),
            None,
        );
        l.push_tool_result("read", &id, &"x".repeat(tokens), spill);
        l.mark_consumed(&id);
    }
}

fn stubs(l: &Ledger) -> usize {
    l.entries()
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::Stub { .. }))
        .count()
}

#[test]
fn the_default_threshold_sits_under_the_soft_cap() {
    let b = Budget::default();
    assert_eq!(b.demote_at_pct, DEMOTE_AT_PCT);
    assert_eq!(b.demote_at_pct, 40);
    assert!(b.demote_at_pct < b.soft_cap_pct);
    assert_eq!(b.demote_large_tokens, 8_000);
}

#[test]
fn no_demotion_below_the_threshold() {
    let spill = MemSpill::default();
    let mut l = Ledger::new(Budget::new(64_000), PerChar);
    consumed_results(&mut l, 10, 500, &spill);
    let pct = l.request_tokens() * 100 / 64_000;
    assert_eq!(pct, 8, "about 8% of the window in use");
    // Due for demotion and over the 1k batch, but under 40%: kept.
    assert!(l.demotable_tokens() >= 5_000);
    assert_eq!(l.demote_due(&spill, 1_000).demoted, 0);
    assert_eq!(stubs(&l), 0);
}

#[test]
fn demotion_starts_at_the_threshold() {
    let spill = MemSpill::default();
    let mut l = Ledger::new(Budget::new(1_000_000), PerChar);
    consumed_results(&mut l, 10, 500, &spill);
    let used = u64::from(l.request_tokens());
    // Just under 40%: nothing moves.
    let under = (used * 100 / 40 + 1) as u32;
    l.set_window(under);
    assert_eq!(u64::from(l.request_tokens()) * 100 / u64::from(under), 39);
    assert_eq!(l.demote_due(&spill, 1_000).demoted, 0);
    // At 40%: every consumed result becomes a stub.
    let at = (used * 100 / 40) as u32;
    l.set_window(at);
    let r = l.demote_due(&spill, 1_000);
    assert_eq!(r.demoted, 10);
    assert!(r.freed > 4_000);
    assert_eq!(stubs(&l), 10);
}

#[test]
fn a_threshold_of_zero_keeps_the_batch_rule() {
    let spill = MemSpill::default();
    let mut l = Ledger::new(
        Budget {
            demote_at_pct: 0,
            ..Budget::new(1_000_000)
        },
        PerChar,
    );
    consumed_results(&mut l, 1, 500, &spill);
    // Under the 1k batch: kept.
    assert_eq!(l.demote_due(&spill, 1_000).demoted, 0);
    consumed_results(&mut l, 2, 600, &spill);
    assert_eq!(l.demote_due(&spill, 1_000).demoted, 3);
}

#[test]
fn a_large_result_is_demoted_at_once() {
    let spill = MemSpill::default();
    // The default result cap: a 9k-token output is trimmed to its head
    // and tail on the way in; its full size decides.
    let mut l = Ledger::new(Budget::new(1_000_000), PerChar);
    consumed_results(&mut l, 3, 500, &spill);
    // 36k bytes, about 9k tokens by the spill's four bytes a token.
    consumed_results(&mut l, 1, 36_000, &spill);
    assert!(l.request_tokens() * 100 / 1_000_000 < 2);
    let live = l
        .entries()
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::ToolResult { .. }))
        .map(|e| e.tokens)
        .max()
        .unwrap();
    assert!(live < 8_000, "the large result is trimmed live: {live}");
    let r = l.demote_due(&spill, 1_000);
    assert_eq!(r.demoted, 1, "only the large result goes");
    assert!(r.freed > 1_000);
    let stub = l
        .entries()
        .iter()
        .find(|e| matches!(e.kind, EntryKind::Stub { .. }))
        .unwrap();
    assert!(matches!(&stub.kind, EntryKind::Stub { bytes: 36_000, .. }));
    // Stubbed once: the next pass finds nothing more.
    assert_eq!(l.demote_due(&spill, 1_000).demoted, 0);
    // A large result not yet seen stays: the model has not read it.
    l.begin_turn();
    l.push_tool_result("read", "fresh", &"y".repeat(36_000), &spill);
    assert_eq!(l.demote_due(&spill, 1_000).demoted, 0);
}

#[test]
fn the_spill_path_names_the_session_folder_the_file_is_in() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().join(".govrun/spill");
    let store = DirSpill::new(&root).unwrap();
    assert_eq!(store.folder(), None);
    store.bind_session("sess-1");
    assert_eq!(store.folder().as_deref(), Some("sess-1"));
    let mut l = Ledger::new(Budget::new(100_000), PerChar);
    l.set_spill_folder(store.folder());
    let h = store.put("c1", "some output");
    let path = l.spill_path(&h.key);
    assert_eq!(path, format!(".govrun/spill/sess-1/{}.txt", h.key));
    assert!(ws.path().join(&path).is_file());
    // No folder bound: the flat path, where such spills go.
    assert_eq!(
        govrun_context::spill_path(None, &h.key),
        format!(".govrun/spill/{}.txt", h.key)
    );
}

#[test]
fn find_spill_reaches_a_key_in_any_session_folder() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().join(".govrun/spill");
    let store = DirSpill::new(&root).unwrap();
    store.bind_session("s1");
    let h = store.put("c1", "kept output");
    let found = govrun_context::find_spill(&root, None, &h.key).unwrap();
    assert_eq!(found, root.join("s1").join(format!("{}.txt", h.key)));
    // Only keys this store makes reach the file system.
    assert!(govrun_context::find_spill(&root, None, "../../etc/passwd").is_none());
    assert!(govrun_context::find_spill(&root, None, "0123456789abcdef").is_none());
}
