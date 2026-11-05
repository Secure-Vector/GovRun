//! `test` runs the project's test command as the bash command
//! it is and returns the counts and only the failures.
#![cfg(unix)]

mod common;

use common::{call, setup, write};
use govrun_tools::tools::test_parse::parse;
use serde_json::{Value, json};

async fn run(tb: &govrun_tools::Toolbox, input: Value) -> String {
    let c = call("test", tb.prepared_input("test", &input));
    tb.run(&c).await.unwrap().text
}

#[tokio::test]
async fn test_runs_the_briefs_command_or_the_detected_one() {
    let (dir, tb) = setup();
    // No project and no command: the tool says so.
    let out = run(&tb, json!({})).await;
    assert!(out.contains("unavailable"), "{out}");
    assert!(out.contains("no test command known · name one"), "{out}");
    // The detected command per project file.
    for (file, want) in [
        ("Cargo.toml", "cargo test"),
        ("go.mod", "go test ./..."),
        ("pyproject.toml", "pytest -q"),
        ("package.json", "npm test"),
    ] {
        let (d, tb) = setup();
        write(d.path(), file, "x");
        assert_eq!(tb.prepared_input("test", &json!({}))["command"], want);
    }
    // The brief's command wins; a filter is added the runner's way.
    write(dir.path(), "Cargo.toml", "x");
    tb.set_test_command(Some("echo whole-run".into()));
    assert_eq!(
        tb.prepared_input("test", &json!({}))["command"],
        "echo whole-run"
    );
    let out = run(&tb, json!({})).await;
    assert!(out.contains("exit_code: 0"), "{out}");
    tb.set_test_command(None);
    for (cmd, want) in [
        ("cargo test", "cargo test 'x'"),
        ("pytest -q", "pytest -q -k 'x'"),
        ("npm test", "npm test -- -t 'x'"),
        ("go test ./...", "go test ./... -run 'x'"),
    ] {
        let got = tb.prepared_input("test", &json!({ "command": cmd, "filter": "x" }));
        assert_eq!(got["command"], want);
    }
    // A filter on a runner the tool does not know is refused, not dropped.
    let out = run(&tb, json!({ "command": "make check", "filter": "x" })).await;
    assert!(out.contains("unavailable"), "{out}");
    // The command the model names runs instead.
    let out = run(&tb, json!({ "command": "echo hi; exit 2" })).await;
    assert!(out.contains("exit_code: 2"), "{out}");
}

const CARGO: &str = "\
running 3 tests
test tests::a ... ok
test tests::b ... FAILED
test tests::c ... ignored

failures:

---- tests::b stdout ----

thread 'tests::b' panicked at src/lib.rs:12:5:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    tests::b

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

const PYTEST: &str = "\
F.s                                                                      [100%]
=================================== FAILURES ===================================
__________________________________ test_add ____________________________________

    def test_add():
>       assert add(1, 2) == 4
E       assert 3 == 4
E        +  where 3 = add(1, 2)

tests/test_math.py:5: AssertionError
=========================== short test summary info ============================
FAILED tests/test_math.py::test_add - assert 3 == 4
1 failed, 1 passed, 1 skipped in 0.03s
";

const JEST: &str = "\
FAIL src/sum.test.js
  ● sum › adds numbers

    expect(received).toBe(expected) // Object.is equality

    Expected: 4
    Received: 3

      3 | test('adds numbers', () => {
    > 4 |   expect(sum(1, 2)).toBe(4);
        |                     ^
      5 | });

      at Object.<anonymous> (src/sum.test.js:4:22)

Tests:       1 failed, 2 passed, 3 total
";

const VITEST: &str = "\
 FAIL  src/sum.test.ts > sum > adds numbers
AssertionError: expected 3 to be 4 // Object.is equality
 ❯ src/sum.test.ts:6:21

 Test Files  1 failed (1)
      Tests  1 failed | 2 passed (3)
";

const GO: &str = "\
--- FAIL: TestAdd (0.00s)
    add_test.go:9: got 3, want 4
--- PASS: TestSub (0.00s)
FAIL
FAIL	example.com/m	0.002s
";

#[test]
fn cargo_pytest_jest_and_go_failures_are_parsed_with_file_and_line() {
    let c = parse(CARGO).unwrap();
    assert_eq!((c.passed, c.failed, c.skipped), (1, 1, 1));
    let f = &c.failures[0];
    assert_eq!(f.name, "tests::b");
    assert_eq!(f.file.as_deref(), Some("src/lib.rs"));
    assert_eq!(f.line, Some(12));
    assert!(f.message.contains("left == right") && !f.message.contains("RUST_BACKTRACE"));

    let p = parse(PYTEST).unwrap();
    assert_eq!((p.passed, p.failed, p.skipped), (1, 1, 1));
    let f = &p.failures[0];
    assert_eq!(f.name, "tests/test_math.py::test_add");
    assert_eq!(f.file.as_deref(), Some("tests/test_math.py"));
    assert_eq!(f.line, Some(5));
    assert!(f.message.contains("assert 3 == 4"));

    let j = parse(JEST).unwrap();
    assert_eq!((j.passed, j.failed), (2, 1));
    let f = &j.failures[0];
    assert_eq!(f.name, "sum › adds numbers");
    assert_eq!(f.file.as_deref(), Some("src/sum.test.js"));
    assert_eq!(f.line, Some(4));
    assert!(f.message.contains("Expected: 4"));

    let v = parse(VITEST).unwrap();
    assert_eq!((v.passed, v.failed), (2, 1));
    let f = &v.failures[0];
    assert_eq!(f.name, "sum > adds numbers");
    assert_eq!(f.file.as_deref(), Some("src/sum.test.ts"));
    assert_eq!(f.line, Some(6));

    let g = parse(GO).unwrap();
    assert_eq!((g.passed, g.failed), (1, 1));
    let f = &g.failures[0];
    assert_eq!(f.name, "TestAdd");
    assert_eq!(f.file.as_deref(), Some("add_test.go"));
    assert_eq!(f.line, Some(9));
    assert_eq!(f.message, "got 3, want 4");
}

#[tokio::test]
async fn failures_are_capped_and_messages_cut() {
    let (dir, tb) = setup();
    let mut log = String::from("running 30 tests\n");
    for i in 0..30 {
        log.push_str(&format!("test t::n{i} ... FAILED\n"));
    }
    log.push_str("\nfailures:\n\n");
    for i in 0..30 {
        log.push_str(&format!("---- t::n{i} stdout ----\n"));
        log.push_str("thread 'x' panicked at src/a.rs:1:1:\n");
        for k in 0..40 {
            log.push_str(&format!("line {k}\n"));
        }
        log.push('\n');
    }
    log.push_str("failures:\n    t::n0\n\ntest result: FAILED. 0 passed; 30 failed; 0 ignored; 0 measured; 0 filtered out\n");
    write(dir.path(), "out.txt", &log);
    let out = run(&tb, json!({ "command": "cat out.txt; exit 101" })).await;
    assert!(
        out.contains("capped: true"),
        "{}",
        &out[..200.min(out.len())]
    );
    assert!(out.contains("failed: 30"));
    assert!(out.contains("line 19") && !out.contains("line 20"));
    assert!(out.matches("name: t::n").count() <= 25 || out.contains("t::n24"));
    assert!(!out.contains("t::n25"));
}

#[tokio::test]
async fn an_unknown_runner_returns_the_tail_and_parsed_false() {
    let (_dir, tb) = setup();
    let out = run(
        &tb,
        json!({ "command": "i=1; while [ $i -le 60 ]; do echo row$i; i=$((i+1)); done; exit 4" }),
    )
    .await;
    assert!(out.contains("parsed: false"), "{out}");
    assert!(out.contains("exit_code: 4"), "{out}");
    assert!(out.contains("row60") && out.contains("row21") && !out.contains("row20\n"));
    assert!(
        out.contains(".govrun/spill/") || out.contains("spill"),
        "{out}"
    );
}
