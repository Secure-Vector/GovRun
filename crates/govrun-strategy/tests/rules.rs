use std::path::{Path, PathBuf};

use govrun_strategy::*;
use serde_json::{Value, json};

/// The test workspace, absolute on this platform (Windows needs a drive).
const WS: &str = if cfg!(windows) { "C:/ws" } else { "/ws" };

struct Fx {
    call: ToolCallView,
    session: SessionStats,
    ledger: LedgerStats,
    precedent: Option<PrecedentView>,
    policy: StrategyPolicy,
    workspace: PathBuf,
    over: bool,
}

impl Fx {
    fn new(tool: &str, input: Value) -> Self {
        Self {
            call: ToolCallView {
                id: "c1".into(),
                tool: tool.into(),
                input,
                size_tokens: None,
                command_match: None,
                stamp: None,
            },
            session: SessionStats {
                turn: 3,
                ..Default::default()
            },
            ledger: LedgerStats {
                used: 10_000,
                window: 200_000,
                soft_cap_pct: 80,
                reserve: 20_000,
                ..Default::default()
            },
            precedent: None,
            policy: StrategyPolicy::default(),
            workspace: PathBuf::from(WS),
            over: false,
        }
    }
    fn size(mut self, t: u64) -> Self {
        self.call.size_tokens = Some(t);
        self
    }
    fn run(&self) -> Decision {
        decide(&Situation {
            call: &self.call,
            session: &self.session,
            ledger: &self.ledger,
            precedent: self.precedent.as_ref(),
            policy: &self.policy,
            workspace: &self.workspace,
            override_flag: self.over,
        })
    }
}

fn line(d: &Decision) -> String {
    d.reason().expect("non-pass").line.clone()
}

fn live_read(path: &str, range: Option<LineRange>, turn: u32, tokens: u64) -> ReadRecord {
    ReadRecord {
        path: PathBuf::from(path),
        range,
        turn,
        tokens,
        edited_since: false,
        residence: Residence::Live,
        stamp: None,
        lines: None,
    }
}

fn burst(fx: &mut Fx, n: u32, tokens: u64) {
    fx.session.agent_tool = true;
    fx.session.depth_allows = true;
    fx.session.read_only_streak = n;
    fx.session.read_only_streak_tokens = tokens;
    fx.session.last_model_text = "Find where the ledger is compacted.".into();
    fx.session.streak_calls = vec!["grep compact".into(), "read src/ledger.rs".into()];
}

// Rule 1

#[test]
fn rule1_big_whole_read_becomes_outline() {
    let d = Fx::new("read", json!({"path": "src/big.rs"}))
        .size(38_000)
        .run();
    match &d {
        Decision::Rewrite { call, why } => {
            assert_eq!(call.tool, OUTLINE_TOOL);
            assert_eq!(call.id, "c1");
            assert_eq!(call.input, json!({"path": "src/big.rs"}));
            assert_eq!(why.strategy, Strategy::Select);
            assert_eq!(why.saved_estimate, 38_000 - 2_000);
            assert_eq!(
                why.hint.as_deref(),
                Some("read again with a range for the part you need")
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(line(&d), "select · outline-first for src/big.rs (38k → 2k)");
}

#[test]
fn rule1_negatives_small_ranged_unknown_size() {
    let small = Fx::new("read", json!({"path": "a.rs"})).size(8_000).run();
    assert_eq!(small, Decision::Pass);
    let ranged = Fx::new("read", json!({"path": "a.rs", "start": 10, "end": 40}))
        .size(38_000)
        .run();
    assert_eq!(ranged, Decision::Pass);
    let unknown = Fx::new("read", json!({"path": "a.rs"})).run();
    assert_eq!(unknown, Decision::Pass);
}

#[test]
fn rule1_precedent_outline_served_when_unchanged() {
    let mut fx = Fx::new("read", json!({"path": "src/big.rs"})).size(38_000);
    fx.precedent = Some(PrecedentView {
        unchanged: vec!["src/big.rs".into()],
        outlines: vec![("src/big.rs".into(), "fn main() 1-20".into())],
        blocked: vec![],
    });
    let d = fx.run();
    match &d {
        Decision::ServeStub { text, why } => {
            assert!(text.starts_with("fn main() 1-20\n"));
            assert!(why.saved_estimate > 37_000);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        line(&d),
        "select · outline from precedent for src/big.rs (38k → 15)"
    );
    // Changed since precedent: fall back to a real outline.
    fx.precedent.as_mut().unwrap().unchanged.clear();
    assert!(matches!(fx.run(), Decision::Rewrite { .. }));
}

// Rule 2

#[test]
fn rule2_live_reread_served_from_context() {
    let mut fx = Fx::new("read", json!({"path": "src/a.rs", "start": 10, "end": 40}));
    fx.session.reads = vec![live_read(
        "src/a.rs",
        Some(LineRange {
            start: 1,
            end: Some(100),
        }),
        2,
        3_000,
    )];
    let d = fx.run();
    match &d {
        Decision::ServeStub { text, .. } => assert_eq!(
            text,
            "already in context (turn 2) · pass whole: true to read again"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(line(&d), "select · no re-read of src/a.rs 10-40 (930 → 16)");
}

#[test]
fn rule2_negatives_edited_uncovered_dropped_disabled() {
    let mk = |rec: ReadRecord| {
        let mut fx = Fx::new("read", json!({"path": "src/a.rs", "start": 10, "end": 40}));
        fx.session.reads = vec![rec];
        fx
    };
    let mut edited = live_read("src/a.rs", None, 2, 3_000);
    edited.edited_since = true;
    assert_eq!(mk(edited).run(), Decision::Pass);
    let narrow = live_read(
        "src/a.rs",
        Some(LineRange {
            start: 20,
            end: Some(30),
        }),
        2,
        900,
    );
    assert_eq!(mk(narrow).run(), Decision::Pass);
    let mut dropped = live_read("src/a.rs", None, 2, 3_000);
    dropped.residence = Residence::Dropped;
    assert_eq!(mk(dropped).run(), Decision::Pass);
    let mut off = mk(live_read("src/a.rs", None, 2, 3_000));
    off.policy.reread_stub = false;
    assert_eq!(off.run(), Decision::Pass);
    let other = mk(live_read("src/b.rs", None, 2, 3_000));
    assert_eq!(other.run(), Decision::Pass);
}

#[test]
fn rule2_spilled_read_rewrites_to_spill() {
    let mut fx = Fx::new("read", json!({"path": "src/a.rs"}));
    let mut rec = live_read("src/a.rs", None, 1, 6_000);
    rec.residence = Residence::Spilled {
        path: ".govrun/spill/s1/r1.txt".into(),
        range: Some(LineRange {
            start: 1,
            end: Some(80),
        }),
        tokens: 2_000,
    };
    fx.session.reads = vec![rec];
    let d = fx.run();
    match &d {
        Decision::Rewrite { call, why } => {
            assert_eq!(call.tool, "read");
            assert_eq!(
                call.input,
                json!({"path": ".govrun/spill/s1/r1.txt", "start": 1, "end": 80})
            );
            assert_eq!(why.saved_estimate, 4_000);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        line(&d),
        "select · re-read src/a.rs from its spill (6k → 2k)"
    );
}

#[test]
fn override_defeats_rules_1_and_2_once() {
    let mut fx = Fx::new("read", json!({"path": "src/big.rs"})).size(38_000);
    fx.session.reads = vec![live_read("src/big.rs", None, 1, 38_000)];
    fx.over = true;
    assert_eq!(fx.run(), Decision::Pass);
    fx.over = false;
    assert!(matches!(fx.run(), Decision::Rewrite { .. }));
    fx.call.size_tokens = Some(100);
    assert!(matches!(fx.run(), Decision::ServeStub { .. }));
}

// Rule 3

#[test]
fn rule3_command_match_goes_to_sensor_in_auto_only() {
    let mut fx = Fx::new("bash", json!({"command": "cargo test"}));
    fx.call.command_match = Some("test".into());
    fx.session.bash_runs = vec![BashRecord {
        cmd: "cargo test".into(),
        cwd: None,
        tokens: 9_000,
        spilled: false,
    }];
    let d = fx.run();
    match &d {
        Decision::Rewrite { call, .. } => {
            assert_eq!(call.tool, SENSOR_TOOL);
            assert_eq!(
                call.input,
                json!({"command": "cargo test", "entry": "test"})
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        line(&d),
        "compress · parsed output for cargo test via test (9k → 500)"
    );
    // Advise mode: the sensor rewrite becomes advice like any rewrite.
    fx.policy.mode = Mode::Advise;
    assert!(matches!(fx.run(), Decision::Advise { why, .. } if why.strategy == Strategy::Compress));
}

#[test]
fn rule3_big_known_bash_spills_small_passes() {
    let mut fx = Fx::new("bash", json!({"command": "cargo build"}));
    fx.session.bash_runs = vec![BashRecord {
        cmd: "cargo build".into(),
        cwd: None,
        tokens: 12_000,
        spilled: true,
    }];
    let d = fx.run();
    assert!(matches!(&d, Decision::RunThenShape { shapes, .. } if shapes == &[Shape::Spill]));
    assert_eq!(
        line(&d),
        "compress · spill output of cargo build (12k → 1k)"
    );
    fx.session.bash_runs[0].tokens = 3_000;
    assert_eq!(fx.run(), Decision::Pass);
    fx.session.bash_runs.clear();
    assert_eq!(fx.run(), Decision::Pass);
}

// Rule 4

#[test]
fn rule4_grep_and_glob_capped_and_encoded() {
    for tool in ["grep", "glob"] {
        let d = Fx::new(tool, json!({"pattern": "x"})).run();
        match &d {
            Decision::RunThenShape { shapes, .. } => {
                assert_eq!(shapes, &[Shape::Cap(200), Shape::Encode(Encoding::Toon)])
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            line(&d),
            format!("compress · {tool} results capped and TOON-encoded (200 → 200 rows)")
        );
    }
    assert_eq!(Fx::new("fetch", json!({"url": "x"})).run(), Decision::Pass);
}

// Rule 5

#[test]
fn rule5_isolates_a_burst() {
    let mut fx = Fx::new("grep", json!({"pattern": "compact"}));
    burst(&mut fx, 7, 24_000);
    let d = fx.run();
    match &d {
        Decision::Isolate { task, tools, why } => {
            assert!(task.starts_with("Find where the ledger is compacted."));
            assert!(task.contains("- read src/ledger.rs"));
            assert_eq!(tools, &["read", "glob", "grep"]);
            assert_eq!(why.saved_estimate, 21_000);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        line(&d),
        "isolate · 7 read-only calls moved to a child agent (24k → 3k)"
    );
    // Token threshold alone also triggers.
    fx.session.read_only_streak = 2;
    assert!(matches!(fx.run(), Decision::Isolate { .. }));
}

#[test]
fn rule5_negatives() {
    let mut fx = Fx::new("grep", json!({"pattern": "compact"}));
    burst(&mut fx, 5, 20_000);
    assert!(matches!(fx.run(), Decision::RunThenShape { .. }));
    burst(&mut fx, 7, 24_000);
    fx.session.isolated_this_turn = true;
    assert!(matches!(fx.run(), Decision::RunThenShape { .. }));
    burst(&mut fx, 7, 24_000);
    fx.session.agent_tool = false;
    assert!(matches!(fx.run(), Decision::RunThenShape { .. }));
    burst(&mut fx, 7, 24_000);
    fx.session.depth_allows = false;
    assert!(matches!(fx.run(), Decision::RunThenShape { .. }));
    let mut edit = Fx::new("edit", json!({"path": "a"}));
    burst(&mut edit, 9, 90_000);
    assert_eq!(edit.run(), Decision::Pass);
}

// Modes and switches

#[test]
fn advise_mode_converts_rewrite_stub_isolate() {
    let mut rw = Fx::new("read", json!({"path": "src/big.rs"})).size(38_000);
    rw.policy.mode = Mode::Advise;
    match rw.run() {
        Decision::Advise { note, why } => {
            assert_eq!(why.line, "select · outline-first for src/big.rs (38k → 2k)");
            assert_eq!(
                note,
                "select · outline-first for src/big.rs (38k → 2k) · read again with a range for the part you need"
            );
            assert_eq!(why.saved_estimate, 0);
        }
        other => panic!("{other:?}"),
    }
    let mut stub = Fx::new("read", json!({"path": "a.rs"}));
    stub.session.reads = vec![live_read("a.rs", None, 1, 500)];
    stub.policy.mode = Mode::Advise;
    assert!(matches!(stub.run(), Decision::Advise { .. }));
    let mut iso = Fx::new("read", json!({"path": "a.rs"}));
    burst(&mut iso, 7, 30_000);
    iso.policy.mode = Mode::Advise;
    match iso.run() {
        Decision::Advise { why, .. } => assert_eq!(why.strategy, Strategy::Isolate),
        other => panic!("{other:?}"),
    }
}

#[test]
fn off_mode_passes_everything() {
    let mut cases = vec![
        Fx::new("read", json!({"path": "src/big.rs"})).size(38_000),
        Fx::new("grep", json!({"pattern": "x"})),
    ];
    let mut b = Fx::new("bash", json!({"command": "cargo test"}));
    b.call.command_match = Some("test".into());
    cases.push(b);
    for mut fx in cases {
        fx.policy.mode = Mode::Off;
        assert_eq!(fx.run(), Decision::Pass);
    }
}

#[test]
fn disabled_strategy_falls_through() {
    let mut fx = Fx::new("grep", json!({"pattern": "x"}));
    burst(&mut fx, 7, 24_000);
    fx.policy.enabled[Strategy::Isolate.index()] = false;
    assert!(matches!(fx.run(), Decision::RunThenShape { .. }));
    fx.policy.enabled[Strategy::Compress.index()] = false;
    assert_eq!(fx.run(), Decision::Pass);
}

#[test]
fn unknown_tool_passes() {
    let mut fx = Fx::new("mystery", json!({"path": "src/big.rs"})).size(90_000);
    burst(&mut fx, 9, 90_000);
    assert_eq!(fx.run(), Decision::Pass);
}

// Rule 6: before the model call

fn ledger(used: u64) -> LedgerStats {
    LedgerStats {
        used,
        window: 200_000,
        soft_cap_pct: 80,
        reserve: 20_000,
        ..Default::default()
    }
}

#[test]
fn rule6_pressure_note_once_per_compaction_cycle() {
    let p = StrategyPolicy::default();
    let mut s = SessionStats::default();
    assert!(decide_before_model_call(&ledger(90_000), &s, &p).is_empty());
    let d = decide_before_model_call(&ledger(104_000), &s, &p);
    assert_eq!(d.len(), 1);
    match &d[0] {
        Decision::Advise { why, .. } => {
            assert_eq!(why.strategy, Strategy::Write);
            assert_eq!(
                why.line,
                "write · context at 52% · note your decisions (0 → 1 note)"
            );
        }
        other => panic!("{other:?}"),
    }
    // The agent records the note; no repeat in the same cycle.
    s.pressure_noted_at = Some(0);
    assert!(decide_before_model_call(&ledger(120_000), &s, &p).is_empty());
    // After a compaction the cycle resets.
    let mut l = ledger(110_000);
    l.compactions = 1;
    l.last_compaction_turn = Some(4);
    assert_eq!(decide_before_model_call(&l, &s, &p).len(), 1);
}

#[test]
fn rule6_no_note_when_one_was_written_this_turn() {
    let s = SessionStats {
        notes: 2,
        notes_at_turn_start: 1,
        ..Default::default()
    };
    let p = StrategyPolicy::default();
    assert!(decide_before_model_call(&ledger(120_000), &s, &p).is_empty());
}

#[test]
fn rule6_soft_cap_compacts() {
    let p = StrategyPolicy::default();
    let d = decide_before_model_call(&ledger(162_000), &SessionStats::default(), &p);
    match d.as_slice() {
        [Decision::Compact { target, why }] => {
            assert_eq!(*target, 140_000);
            assert_eq!(why.saved_estimate, 22_000);
            assert_eq!(
                why.line,
                "compress · context at 81% · compact (162k → 140k)"
            );
        }
        other => panic!("{other:?}"),
    }
    let off = StrategyPolicy {
        mode: Mode::Off,
        ..Default::default()
    };
    assert!(decide_before_model_call(&ledger(162_000), &SessionStats::default(), &off).is_empty());
    let empty = LedgerStats::default();
    assert!(decide_before_model_call(&empty, &SessionStats::default(), &p).is_empty());
}

#[test]
fn every_reason_line_has_the_shape() {
    let mut fx = Fx::new("read", json!({"path": "src/big.rs"})).size(38_000);
    let mut lines = vec![line(&fx.run())];
    fx.call.tool = "grep".into();
    lines.push(line(&fx.run()));
    for l in lines {
        let (head, tail) = l.split_once(" · ").unwrap();
        assert!(["select", "write", "compress", "isolate"].contains(&head));
        assert!(tail.ends_with(')') && tail.contains(" (") && tail.contains(" → "));
    }
}

#[test]
fn policy_round_trips_and_defaults() {
    let p: StrategyPolicy = serde_json::from_value(json!({"mode": "advise"})).unwrap();
    assert_eq!(p.mode, Mode::Advise);
    assert_eq!(p.outline_over_tokens, 8_000);
    assert_eq!(p.enabled, [true; 4]);
    let d = Fx::new("grep", json!({"pattern": "x"})).run();
    let back: Decision = serde_json::from_value(serde_json::to_value(&d).unwrap()).unwrap();
    assert_eq!(back, d);
}

// Review fixes

#[test]
fn take_override_detects_and_strips() {
    let mut v = json!({"path": "a", "whole": true, "raw": false});
    assert!(take_override(&mut v));
    assert_eq!(v, json!({"path": "a"}));
    let mut v = json!({"pattern": "x", "keep": false});
    assert!(!take_override(&mut v));
    assert_eq!(v, json!({"pattern": "x"}));
    let mut v = json!("not an object");
    assert!(!take_override(&mut v));
    for key in OVERRIDE_KEYS {
        let mut v = json!({ key: true });
        assert!(take_override(&mut v) && !has_override_keys(&v));
    }
}

#[test]
fn override_defeats_every_rule() {
    let mut bash = Fx::new("bash", json!({"command": "cargo test"}));
    bash.call.command_match = Some("test".into());
    bash.over = true;
    assert_eq!(bash.run(), Decision::Pass);
    let mut grep = Fx::new("grep", json!({"pattern": "x"}));
    grep.over = true;
    assert_eq!(grep.run(), Decision::Pass);
    let mut burst_fx = Fx::new("read", json!({"path": "a.rs"}));
    burst(&mut burst_fx, 9, 90_000);
    burst_fx.over = true;
    assert_eq!(burst_fx.run(), Decision::Pass);
    // Keys the agent forgot to strip count as the override too.
    let leftover = Fx::new("grep", json!({"pattern": "x", "raw": true}));
    assert_eq!(leftover.run(), Decision::Pass);
}

#[test]
fn stamp_mismatch_forces_a_real_read() {
    let mk = |rec_stamp, call_stamp| {
        let mut fx = Fx::new("read", json!({"path": "src/a.rs"}));
        let mut rec = live_read("src/a.rs", None, 1, 800);
        rec.stamp = rec_stamp;
        fx.session.reads = vec![rec];
        fx.call.stamp = call_stamp;
        fx.run()
    };
    assert_eq!(mk(Some(1), Some(2)), Decision::Pass);
    assert!(matches!(mk(Some(1), Some(1)), Decision::ServeStub { .. }));
    // Unstamped record: edited_since alone decides.
    assert!(matches!(mk(None, Some(2)), Decision::ServeStub { .. }));
    // Stamped then, unstamped now: file deleted or moved, no stub.
    assert_eq!(mk(Some(1), None), Decision::Pass);
    assert!(matches!(mk(None, None), Decision::ServeStub { .. }));
}

#[test]
fn paths_match_across_spellings_and_never_escape() {
    for spelling in [
        "src/a.rs".to_string(),
        "./src/a.rs".to_string(),
        format!("{WS}/src/a.rs"),
        format!("{WS}/./src/a.rs"),
    ] {
        let mut fx = Fx::new("read", json!({ "path": spelling }));
        fx.session.reads = vec![live_read("./src/./a.rs", None, 1, 800)];
        assert!(matches!(fx.run(), Decision::ServeStub { .. }), "{spelling}");
    }
    for escape in [
        "../ws/src/a.rs",
        "/other/src/a.rs",
        "../../etc/passwd",
        "src/x/../a.rs",
        &format!("{WS}/src/link/../a.rs"),
    ] {
        let mut fx = Fx::new("read", json!({ "path": escape }));
        fx.session.reads = vec![live_read(escape, None, 1, 800)];
        assert_eq!(fx.run(), Decision::Pass, "{escape}");
    }
    let mut fx = Fx::new("read", json!({"path": format!("{WS}/src/big.rs")})).size(38_000);
    fx.precedent = Some(PrecedentView {
        unchanged: vec!["./src/big.rs".into()],
        outlines: vec![("src/big.rs".into(), "o".into())],
        blocked: vec![],
    });
    assert!(matches!(fx.run(), Decision::ServeStub { .. }));
}

#[test]
fn sensor_rewrite_keeps_cwd_and_timeout_and_runs_key_on_cwd() {
    let mut fx = Fx::new(
        "bash",
        json!({"command": "cargo test", "cwd": "crates/x", "timeout_s": 90}),
    );
    fx.call.command_match = Some("test".into());
    fx.session.bash_runs = vec![
        BashRecord {
            cmd: "cargo test".into(),
            cwd: Some("./crates/x".into()),
            tokens: 7_000,
            spilled: false,
        },
        BashRecord {
            cmd: "cargo test".into(),
            cwd: None,
            tokens: 50_000,
            spilled: false,
        },
    ];
    match fx.run() {
        Decision::Rewrite { call, why } => {
            assert_eq!(
                call.input,
                json!({"command": "cargo test", "entry": "test", "cwd": "crates/x", "timeout_s": 90})
            );
            assert_eq!(why.saved_estimate, 6_500);
        }
        other => panic!("{other:?}"),
    }
    // Without a sensor match, the root run's size does not spill this cwd.
    fx.call.command_match = None;
    fx.session.bash_runs[0].tokens = 100;
    assert_eq!(fx.run(), Decision::Pass);
}

#[test]
fn boundaries_fire_only_over_the_threshold() {
    let at = Fx::new("read", json!({"path": "a.rs"})).size(8_000).run();
    assert_eq!(at, Decision::Pass);
    let over = Fx::new("read", json!({"path": "a.rs"})).size(8_001).run();
    assert!(matches!(over, Decision::Rewrite { .. }));

    let mut b = Fx::new("bash", json!({"command": "cargo build"}));
    b.session.bash_runs = vec![BashRecord {
        cmd: "cargo build".into(),
        cwd: None,
        tokens: 4_000,
        spilled: false,
    }];
    assert_eq!(b.run(), Decision::Pass);
    b.session.bash_runs[0].tokens = 4_001;
    assert!(matches!(b.run(), Decision::RunThenShape { .. }));

    let mut r = Fx::new("read", json!({"path": "a.rs"}));
    burst(&mut r, 5, 20_000);
    assert_eq!(r.run(), Decision::Pass);
    burst(&mut r, 6, 0);
    assert!(matches!(r.run(), Decision::Isolate { .. }));
    burst(&mut r, 0, 20_001);
    assert!(matches!(r.run(), Decision::Isolate { .. }));
}

#[test]
fn search_line_gets_the_real_row_count() {
    let d = Fx::new("grep", json!({"pattern": "x"})).run();
    let Decision::RunThenShape { mut why, .. } = d else {
        panic!()
    };
    finish_search_line(&mut why, "grep", 412, 200);
    assert_eq!(
        why.line,
        "compress · grep results capped and TOON-encoded (412 → 200 rows)"
    );
    assert_eq!(
        search_line("glob", 12, 200),
        "compress · glob results capped and TOON-encoded (12 → 12 rows)"
    );
    assert!(!why.line.contains("all"));
}

#[test]
fn stub_saving_is_priced_by_the_requested_lines() {
    let mut fx = Fx::new("read", json!({"path": "a.rs", "start": 1, "end": 50}));
    let mut rec = live_read("a.rs", None, 1, 4_000);
    rec.lines = Some(200);
    fx.session.reads = vec![rec];
    let d = fx.run();
    assert_eq!(d.reason().unwrap().saved_estimate, 1_000 - 16);
    assert_eq!(line(&d), "select · no re-read of a.rs 1-50 (1k → 16)");
    // Whole file without a line count: the whole read is the price.
    fx.session.reads[0].lines = None;
    assert_eq!(fx.run().reason().unwrap().saved_estimate, 4_000 - 16);
}

#[test]
fn line_range_and_policy_validation() {
    assert_eq!(LineRange::new(5, Some(4)), None);
    assert_eq!(
        LineRange::new(0, Some(4)),
        Some(LineRange {
            start: 1,
            end: Some(4)
        })
    );
    assert!(LineRange::new(5, None).is_some());
    // A backwards range is left to the tool.
    let mut fx = Fx::new("read", json!({"path": "a.rs", "start": 9, "end": 3}));
    fx.session.reads = vec![live_read("a.rs", None, 1, 800)];
    assert_eq!(fx.run(), Decision::Pass);

    assert!(StrategyPolicy::default().validate().is_ok());
    let zero_cap = StrategyPolicy {
        grep_cap: 0,
        ..Default::default()
    };
    assert!(zero_cap.validate().is_err());
    let zero_calls = StrategyPolicy {
        isolate_after_calls: 0,
        ..Default::default()
    };
    assert!(zero_calls.validate().is_err());
}

#[test]
fn dotdot_after_a_folder_never_matches_the_plain_path() {
    // `src/link` may be a symlink: `src/link/../a.rs` need not be `src/a.rs`.
    let mut fx = Fx::new("read", json!({"path": "src/link/../a.rs"}));
    fx.session.reads = vec![live_read("src/a.rs", None, 1, 800)];
    assert_eq!(fx.run(), Decision::Pass);
    assert_eq!(
        normalise(Path::new(WS), Path::new("src/link/../a.rs")),
        None
    );
    assert_eq!(
        normalise(Path::new(WS), Path::new(&format!("{WS}/./src/a.rs"))),
        Some(PathBuf::from("src/a.rs"))
    );
}
