//! Round trips: fixtures plus generated values from a fixed seed.

use govrun_toon::{Opts, decode, decode_inline, decode_with, encode, inline, stub, to_toon};
use serde_json::{Map, Value, json};

/// JSON equality with numbers compared by value (`1.0` equals `1`).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => match (x.as_u64(), y.as_u64()) {
                (Some(i), Some(j)) => i == j,
                _ => x.as_f64() == y.as_f64(),
            },
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

fn check(v: &Value, o: Opts) {
    let t = encode(v, o);
    let back = decode_with(&t, o.indent).unwrap_or_else(|e| panic!("{e}\n---\n{t}\n---\n{v}"));
    assert!(same(v, &back), "mismatch\n---\n{t}\n---\n{v}\n---\n{back}");
}

#[test]
fn fixtures_round_trip() {
    let cases = vec![
        json!(null),
        json!(true),
        json!(-0.0),
        json!(12.5),
        json!(1e300),
        json!(u64::MAX),
        json!(i64::MIN),
        json!(""),
        json!("true"),
        json!("007"),
        json!("- item"),
        json!("a: b"),
        json!("line\nbreak\t\"q\" \\ \u{1}"),
        json!({}),
        json!([]),
        json!([[]]),
        json!([{}]),
        json!({"": 1, "a b": {"c[1]": [1, "x,y", null]}}),
        json!({"items": [{"id": 1, "name": "a"}, {"id": 2, "name": "b,c"}]}),
        json!({"mixed": [1, {"a": 1}, [2, 3], "s", {}, [], [{"x": 1}, {"x": 2}]]}),
        json!({"nested": [{"deep": {"x": [1, 2]}, "k": 1}, {"t": [{"a": 1}]}]}),
        json!([{"a": [{"b": 1}, {"b": 2}], "c": "d"}]),
        json!({"o": {"p": {}}, "q": 1}),
        json!([["a", "b"], ["c"], [[]]]),
    ];
    for o in [
        Opts::default(),
        Opts {
            delimiter: '|',
            ..Opts::default()
        },
        Opts {
            delimiter: '\t',
            indent: 4,
            max_row: 20,
        },
    ] {
        for c in &cases {
            check(c, o);
        }
    }
}

#[test]
fn readable_forms() {
    assert_eq!(to_toon(&json!({"tags": ["a", "b", "c"]})), "tags[3]: a,b,c");
    assert_eq!(
        to_toon(&json!({"user": {"id": 7, "name": "Ada"}})),
        "user:\n  id: 7\n  name: Ada"
    );
    assert_eq!(
        to_toon(&json!({"xs": [1, {"a": 2, "b": 3}]})),
        "xs[2]:\n  - 1\n  - a: 2\n    b: 3"
    );
    assert_eq!(
        to_toon(&json!({"s": ["", "1", "x y"]})),
        "s[3]: \"\",\"1\",x y"
    );
    assert_eq!(
        encode(
            &json!({"t": ["a,b", "c"]}),
            Opts {
                delimiter: '|',
                ..Opts::default()
            }
        ),
        "t[2|]: a,b|c"
    );
}

#[test]
fn long_rows_fall_back_to_list_items() {
    let long = "x".repeat(250);
    let v = json!({"rows": [{"a": 1, "t": long}, {"a": 2, "t": "short"}]});
    let t = to_toon(&v);
    assert!(t.starts_with("rows[2]:\n  - a: 1\n    t: "), "{t}");
    check(&v, Opts::default());
    let many: Vec<String> = (0..80).map(|i| format!("file{i}.rs")).collect();
    let t = to_toon(&json!({ "paths": many }));
    assert!(t.lines().all(|l| l.len() <= 200), "{t}");
}

#[test]
fn bad_input_errors() {
    assert!(decode("a[2]: 1").is_err());
    assert!(decode("t[2]{a,b}:\n  1,2").is_err());
    assert!(decode("t[1]{a,b}:\n  1").is_err());
    assert!(decode("a: \"open").is_err());
    assert!(decode(" a: 1").is_err());
    assert!(decode("a: 1\nb").is_err());
}

#[test]
fn inline_and_stub() {
    let s = inline(&[
        ("file", json!("src/a, b.rs")),
        ("lines", json!("1-40")),
        ("total", json!(120)),
    ]);
    assert_eq!(s, "file: \"src/a, b.rs\", lines: 1-40, total: 120");
    let back = decode_inline(&s).unwrap();
    assert_eq!(back[0], ("file".to_string(), json!("src/a, b.rs")));
    assert_eq!(back[2], ("total".to_string(), json!(120)));
    let a = stub("read", "src/lib.rs", 1200, Some(".govrun/spill/k.txt"));
    assert_eq!(
        a,
        "stub: read, target: src/lib.rs, tokens: 1200, spilled: .govrun/spill/k.txt"
    );
    assert_eq!(
        a,
        stub("read", "src/lib.rs", 1200, Some(".govrun/spill/k.txt"))
    );
    assert_eq!(decode_inline(&a).unwrap().len(), 4);
}

#[test]
fn legend_is_short_and_stable() {
    assert!(govrun_toon::token_estimate(govrun_toon::LEGEND) < 120);
    assert!(!govrun_toon::LEGEND.contains('\n'));
}

// ---------------------------------------------------------------- generated

/// xorshift64*, fixed seed: the same values on every run and platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const ALPHABET: &[&str] = &[
    "a", "Z", "_", "0", "7", "-", ".", " ", ",", "|", "\t", ":", "\"", "\\", "[", "]", "{", "}",
    "\n", "\r", "#", "é", "中", "🦀", "true", "null", "1e5", "05", "\u{7}",
];

fn gen_string(r: &mut Rng) -> String {
    let n = r.below(6);
    (0..n)
        .map(|_| ALPHABET[r.below(ALPHABET.len() as u64) as usize])
        .collect()
}

fn gen_prim(r: &mut Rng) -> Value {
    match r.below(7) {
        0 => Value::Null,
        1 => Value::Bool(r.below(2) == 0),
        2 => json!(r.next() as i64),
        3 => json!(r.below(1000)),
        4 => json!((r.next() as i64 as f64) / 997.0),
        _ => Value::String(gen_string(r)),
    }
}

fn gen_value(r: &mut Rng, depth: u32) -> Value {
    if depth == 0 {
        return gen_prim(r);
    }
    match r.below(6) {
        0 | 1 => gen_prim(r),
        2 => {
            let n = r.below(5);
            let mut m = Map::new();
            for _ in 0..n {
                m.insert(gen_string(r), gen_value(r, depth - 1));
            }
            Value::Object(m)
        }
        3 => {
            // A table-shaped array.
            let keys: Vec<String> = (0..=r.below(3)).map(|_| gen_string(r)).collect();
            let rows = r.below(5);
            Value::Array(
                (0..rows)
                    .map(|_| Value::Object(keys.iter().map(|k| (k.clone(), gen_prim(r))).collect()))
                    .collect(),
            )
        }
        _ => Value::Array((0..r.below(5)).map(|_| gen_value(r, depth - 1)).collect()),
    }
}

#[test]
fn generated_values_round_trip() {
    let mut r = Rng(0x5eed_1234_abcd_0001);
    for i in 0..3000 {
        let v = gen_value(&mut r, 4);
        let o = match i % 3 {
            0 => Opts::default(),
            1 => Opts {
                delimiter: '|',
                max_row: 24,
                ..Opts::default()
            },
            _ => Opts {
                delimiter: '\t',
                indent: 3,
                ..Opts::default()
            },
        };
        check(&v, o);
    }
}

#[test]
fn huge_declared_lengths_are_errors_not_panics() {
    assert!(decode("items[18446744073709551615]:\n  - 1").is_err());
    assert!(decode("items[999999999]{a}:\n  1").is_err());
    assert!(decode("items[999999999]:\n  - 1").is_err());
}

#[test]
fn nesting_is_capped() {
    // 3,000 levels (4.5 MB of indentation) is far past the cap; 20,000
    // lines of 1-space indent would be 200 MB of input.
    let deep: String = (0..3_000)
        .map(|i| format!("{}a:\n", " ".repeat(i)))
        .collect();
    let e = decode_with(&deep, 1).unwrap_err();
    assert!(e.msg.contains("too deep"), "{e}");
    let mut v = json!(1);
    for _ in 0..200 {
        v = json!({ "a": v });
    }
    check(&v, Opts::default());
}
