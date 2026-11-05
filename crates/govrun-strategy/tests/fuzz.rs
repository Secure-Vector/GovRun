//! Random situations: `decide` never panics and never rewrites a call to a
//! tool the harness does not know.

use std::path::PathBuf;

use govrun_strategy::*;
use serde_json::{Value, json};

/// xorshift64*, seeded; enough for a deterministic fuzz.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
    fn coin(&mut self) -> bool {
        self.next() & 1 == 1
    }
    fn num(&mut self) -> u64 {
        match self.below(4) {
            0 => 0,
            1 => self.below(10_000),
            2 => self.below(200_000),
            _ => self.next(),
        }
    }
}

const TOOLS: [&str; 16] = [
    "read",
    "edit",
    "write",
    "glob",
    "grep",
    "bash",
    "fetch",
    "todo",
    "agent",
    "agent_wait",
    "agent_stop",
    "outline",
    "sense",
    "",
    "rm -rf",
    "réad",
];
const PATHS: [&str; 6] = ["src/a.rs", "src/big.rs", "", "ü/ñ.rs", "../x", "a\nb"];

fn rand_value(r: &mut Rng) -> Value {
    match r.below(7) {
        0 => Value::Null,
        1 => json!(r.num()),
        2 => json!(-1),
        3 => json!(r.pick(&PATHS)),
        4 => json!([1, "x"]),
        5 => json!({"nested": true}),
        _ => json!(r.coin()),
    }
}

fn rand_input(r: &mut Rng) -> Value {
    if r.below(8) == 0 {
        return rand_value(r);
    }
    let mut m = serde_json::Map::new();
    for key in ["path", "start", "end", "command", "pattern"] {
        if r.coin() {
            let v = match key {
                "path" if r.coin() => json!(r.pick(&PATHS)),
                "start" | "end" if r.coin() => json!(r.num()),
                "command" if r.coin() => {
                    json!(r.pick(&["cargo test", "ls", "é".repeat(80).as_str()]))
                }
                _ => rand_value(r),
            };
            m.insert(key.to_string(), v);
        }
    }
    Value::Object(m)
}

fn rand_range(r: &mut Rng) -> Option<LineRange> {
    r.coin().then(|| LineRange {
        start: r.next() as u32,
        end: r.coin().then(|| r.next() as u32),
    })
}

fn rule_of(d: &Decision) -> usize {
    let Some(why) = d.reason() else { return 0 };
    match why.strategy {
        Strategy::Select if why.line.contains("outline") => 1,
        Strategy::Select => 2,
        Strategy::Compress if why.line.ends_with("rows)") => 4,
        Strategy::Compress => 3,
        Strategy::Isolate => 5,
        Strategy::Write => 6,
    }
}

#[test]
fn random_situations_never_panic_or_rewrite_unknown_tools() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let workspace = PathBuf::from("/ws");
    let mut reached = [0u32; 7];
    for _ in 0..20_000 {
        let tool = r.pick(&TOOLS).to_string();
        let mut input = rand_input(&mut r);
        if let Some(m) = input.as_object_mut() {
            for key in OVERRIDE_KEYS {
                if r.below(6) == 0 {
                    m.insert(key.to_string(), rand_value(&mut r));
                }
            }
        }
        let stripped = r.below(10) != 0;
        let override_flag = if stripped {
            take_override(&mut input)
        } else {
            false
        };
        if stripped {
            assert!(!has_override_keys(&input));
        }
        let call = ToolCallView {
            id: format!("c{}", r.below(100)),
            tool: tool.clone(),
            input,
            size_tokens: r.coin().then(|| r.num()),
            command_match: r.coin().then(|| r.pick(&["test", "", "build"]).to_string()),
            stamp: r.coin().then(|| r.below(3)),
        };
        let reads = (0..r.below(4))
            .map(|_| ReadRecord {
                path: PathBuf::from(r.pick(&PATHS)),
                range: rand_range(&mut r),
                turn: r.next() as u32,
                tokens: r.num(),
                edited_since: r.coin(),
                residence: match r.below(3) {
                    0 => Residence::Live,
                    1 => Residence::Dropped,
                    _ => Residence::Spilled {
                        path: PathBuf::from(r.pick(&PATHS)),
                        range: rand_range(&mut r),
                        tokens: r.num(),
                    },
                },
                stamp: r.coin().then(|| r.below(3)),
                lines: r.coin().then(|| r.next() as u32),
            })
            .collect();
        let bash_runs = (0..r.below(3))
            .map(|_| BashRecord {
                cmd: r.pick(&["cargo test", "ls"]).to_string(),
                cwd: r.coin().then(|| r.pick(&PATHS).to_string()),
                tokens: r.num(),
                spilled: r.coin(),
            })
            .collect();
        let session = SessionStats {
            turn: r.next() as u32,
            calls_this_turn: r.next() as u32,
            read_only_streak: r.below(12) as u32,
            read_only_streak_tokens: r.num(),
            reads,
            bash_runs,
            notes: r.below(3) as u32,
            notes_at_turn_start: r.below(3) as u32,
            isolated_this_turn: r.coin(),
            agent_tool: r.coin(),
            depth_allows: r.coin(),
            last_model_text: "é".repeat(r.below(3_000) as usize),
            streak_calls: vec!["read x".into(); r.below(3) as usize],
            pressure_noted_at: r.coin().then(|| r.below(3) as u32),
        };
        let ledger = LedgerStats {
            used: r.num(),
            window: r.num(),
            soft_cap_pct: r.next() as u8,
            reserve: r.num(),
            l4_tokens: r.num(),
            last_compaction_turn: r.coin().then(|| r.next() as u32),
            compactions: r.below(3) as u32,
        };
        let precedent = PrecedentView {
            unchanged: vec![PathBuf::from(r.pick(&PATHS))],
            outlines: vec![(PathBuf::from(r.pick(&PATHS)), "o".into())],
            blocked: vec![],
        };
        let mut enabled = [true; 4];
        for e in &mut enabled {
            *e = r.below(5) != 0;
        }
        let policy = StrategyPolicy {
            mode: match r.below(3) {
                0 => Mode::Auto,
                1 => Mode::Advise,
                _ => Mode::Off,
            },
            outline_over_tokens: r.num(),
            reread_stub: r.coin(),
            spill_over_tokens: r.num(),
            grep_cap: r.below(1_000) as usize,
            isolate_after_calls: r.below(10) as u32,
            isolate_after_tokens: r.num(),
            note_on_pressure_pct: r.next() as u8,
            enabled,
        };
        let s = Situation {
            call: &call,
            session: &session,
            ledger: &ledger,
            precedent: r.coin().then_some(&precedent),
            policy: &policy,
            workspace: &workspace,
            override_flag: override_flag || r.below(8) == 0,
        };
        let d = decide(&s);
        assert_eq!(d, decide(&s), "decide is deterministic");
        if !is_known_tool(&tool) || policy.mode == Mode::Off || has_override_keys(&call.input) {
            assert_eq!(d, Decision::Pass, "{tool}");
        }
        if d == Decision::Pass {
            // What runs is the call as given: stripped whenever the agent
            // ran take_override first.
            assert!(!stripped || !has_override_keys(&call.input));
        }
        if let Decision::Rewrite { call: new, .. } = &d {
            assert!(!has_override_keys(&new.input));
        }
        if let Some(why) = d.reason() {
            assert!(why.line.starts_with(why.strategy.as_str()));
            assert!(why.line.contains(" → ") && why.line.ends_with(')'));
            assert!(policy.enabled[why.strategy.index()]);
        }
        reached[rule_of(&d)] += 1;
        let before = decide_before_model_call(&ledger, &session, &policy);
        assert_eq!(before, decide_before_model_call(&ledger, &session, &policy));
        if !before.is_empty() {
            reached[6] += 1;
        }
    }
    for (rule, n) in reached.iter().enumerate() {
        assert!(*n > 0, "rule {rule} never reached: {reached:?}");
    }
}
