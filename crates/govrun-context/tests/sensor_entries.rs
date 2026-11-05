use govrun_context::{Budget, EntryKind, Heuristic, Layer, Ledger, MemSpill};

#[test]
fn old_sensor_results_keep_their_summary_line_and_guides_stay_pinned() {
    let mut l = Ledger::new(Budget::new(100_000), Heuristic);
    let g = l.push(
        Layer::StablePrefix,
        EntryKind::Guide {
            rule: "sensor:E0425".into(),
        },
        "guide: E0425 · declare it first",
        None,
    );
    l.pin(g);
    let s = l.push(
        Layer::LiveToolResults,
        EntryKind::SensorResult {
            sensor: "lint".into(),
        },
        "lint · 1 finding · exit 1\n- E0425 · src/a.rs:3 · missing",
        None,
    );
    // Young: untouched.
    assert_eq!(l.demote_sensor_results().demoted, 0);
    for _ in 0..=l.budget().demote_after_turns {
        l.begin_turn();
    }
    let r = l.demote_sensor_results();
    assert_eq!(r.demoted, 1);
    assert!(r.freed > 0);
    assert_eq!(l.get(s).unwrap().text, "lint · 1 finding · exit 1");
    // Idempotent, and the tool-result demotion leaves both alone.
    assert_eq!(l.demote_sensor_results().demoted, 0);
    assert_eq!(l.demote(&MemSpill::default()).demoted, 0);
    assert_eq!(l.get(g).unwrap().text, "guide: E0425 · declare it first");
    assert!(l.assemble().prefix.iter().any(|e| e.id == g));
}
