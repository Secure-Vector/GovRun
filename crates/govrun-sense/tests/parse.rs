use std::path::PathBuf;

use govrun_sense::parse::{self, parse};
use govrun_sense::{Finding, Sensor, SensorReport, correction};

fn one(fs: &[Finding]) -> &Finding {
    assert_eq!(fs.len(), 1, "{fs:#?}");
    &fs[0]
}

fn path(f: &Finding) -> String {
    f.file.as_ref().unwrap().to_string_lossy().into_owned()
}

#[test]
fn rustc_json_error() {
    let out = r#"{"reason":"compiler-artifact","package_id":"x"}
{"reason":"compiler-message","message":{"level":"error","message":"cannot find value `y` in this scope","code":{"code":"E0425"},"spans":[{"file_name":"src/lib.rs","line_start":7,"is_primary":true}],"children":[{"level":"help","message":"a local variable with a similar name exists: `x`","spans":[]}]}}
{"reason":"compiler-message","message":{"level":"error","message":"aborting due to 1 previous error","code":null,"spans":[],"children":[]}}"#;
    let fs = parse(Sensor::Typecheck, "cargo check --message-format json", out);
    let f = one(&fs);
    assert_eq!(f.rule, "E0425");
    assert_eq!(path(f), "src/lib.rs");
    assert_eq!(f.line, Some(7));
    assert!(f.hint.as_deref().unwrap().contains("similar name"));
}

#[test]
fn clippy_json_warning() {
    let out = r#"{"reason":"compiler-message","message":{"level":"warning","message":"redundant clone","code":{"code":"clippy::redundant_clone"},"spans":[{"file_name":"src/a.rs","line_start":3,"is_primary":true}],"children":[{"level":"note","message":"for further information visit https://x","spans":[]},{"level":"help","message":"remove this","spans":[]}]}}"#;
    let fs = parse(Sensor::Lint, "cargo clippy --message-format json", out);
    let f = one(&fs);
    assert_eq!(f.rule, "clippy::redundant_clone");
    assert_eq!(f.hint.as_deref(), Some("remove this"));
}

#[test]
fn cargo_test_failure_with_panic_line() {
    let out = "running 2 tests
test tests::ok ... ok
test tests::adds ... FAILED

failures:

---- tests::adds stdout ----

thread 'tests::adds' panicked at src/lib.rs:12:9:
assertion `left == right` failed
  left: 3
 right: 4

test result: FAILED. 1 passed; 1 failed";
    let fs = parse(Sensor::Test, "cargo test -p alpha", out);
    let f = one(&fs);
    assert_eq!(f.rule, "test:tests::adds");
    assert_eq!(path(f), "src/lib.rs");
    assert_eq!(f.line, Some(12));
    assert_eq!(f.message, "assertion `left == right` failed");
}

#[test]
fn cargo_test_compile_error_is_human_rustc() {
    let out = "error[E0308]: mismatched types\n  --> src/lib.rs:4:5\n   |\n";
    let fs = parse(Sensor::Test, "cargo test", out);
    let f = one(&fs);
    assert_eq!(f.rule, "E0308");
    assert_eq!(f.line, Some(4));
}

#[test]
fn rustfmt_check() {
    let out = "Diff in /w/src/lib.rs at line 3:\n-fn a(){}\n+fn a() {}\n";
    let fs = parse(Sensor::Fmt, "cargo fmt --all -- --check", out);
    let f = one(&fs);
    assert_eq!(f.rule, "rustfmt");
    assert_eq!(f.line, Some(3));
}

#[test]
fn ruff_mypy_pytest() {
    let fs = parse(
        Sensor::Lint,
        "ruff check --output-format concise",
        "app/a.py:1:8: F401 [*] `os` imported but unused\nFound 1 error.\n",
    );
    let f = one(&fs);
    assert_eq!(f.rule, "F401");
    assert_eq!(path(f), "app/a.py");
    assert!(f.hint.is_some());

    let fs = parse(
        Sensor::Typecheck,
        "mypy .",
        "app/a.py:3: error: Incompatible return value type (got \"int\", expected \"str\")  [return-value]\nFound 1 error in 1 file\n",
    );
    let f = one(&fs);
    assert_eq!(f.rule, "return-value");
    assert_eq!(f.line, Some(3));

    let fs = parse(
        Sensor::Test,
        "pytest -q",
        "..F\n=== short test summary info ===\nFAILED tests/test_a.py::test_x - AssertionError: assert 1 == 2\n1 failed, 2 passed\n",
    );
    let f = one(&fs);
    assert_eq!(f.rule, "test:test_x");
    assert_eq!(path(f), "tests/test_a.py");
    assert_eq!(f.message, "AssertionError: assert 1 == 2");
}

#[test]
fn eslint_compact_and_json_and_tsc() {
    let fs = parse(
        Sensor::Lint,
        "eslint -f compact .",
        "/w/src/a.js: line 2, col 7, Error - 'x' is assigned a value but never used. (no-unused-vars)\n\n1 problem\n",
    );
    let f = one(&fs);
    assert_eq!(f.rule, "no-unused-vars");
    assert_eq!(f.line, Some(2));

    let json = r#"[{"filePath":"/w/src/b.ts","messages":[{"ruleId":"eqeqeq","line":4,"message":"Expected '===' and instead saw '=='."}]}]"#;
    let fs = parse(Sensor::Lint, "eslint -f json .", json);
    assert_eq!(one(&fs).rule, "eqeqeq");

    let fs = parse(
        Sensor::Typecheck,
        "tsc --noEmit",
        "src/a.ts(3,5): error TS2322: Type 'number' is not assignable to type 'string'.\n",
    );
    let f = one(&fs);
    assert_eq!(f.rule, "TS2322");
    assert_eq!(f.line, Some(3));
}

#[test]
fn go_vet_and_go_test() {
    let fs = parse(
        Sensor::Lint,
        "go vet ./...",
        "# x\nvet: ./a.go:3:2: fmt.Printf format %d has arg s of wrong type string\n",
    );
    let f = one(&fs);
    assert_eq!(f.rule, "go");
    assert_eq!(path(f), "./a.go");

    let out = "--- FAIL: TestAdd (0.00s)\n    a_test.go:12: got 3, want 4\nFAIL\n";
    let fs = parse(Sensor::Test, "go test ./...", out);
    let f = one(&fs);
    assert_eq!(f.rule, "test:TestAdd");
    assert_eq!(f.line, Some(12));
    assert_eq!(f.message, "got 3, want 4");
}

#[test]
fn unknown_commands_try_every_parser() {
    let fs = parse(Sensor::Lint, "sh lint.sh", "src/a.py:1:1: F401 unused\n");
    assert_eq!(one(&fs).rule, "F401");
    assert!(parse(Sensor::Lint, "make lint", "boom\n").is_empty());
    let u = parse::unparsed(Sensor::Lint, "\n\n  make: *** [lint] Error 2\nmore");
    assert_eq!(u.rule, "unparsed");
    assert_eq!(u.message, "make: *** [lint] Error 2");
}

#[test]
fn messages_are_one_short_line() {
    let long = format!("a.py:1:1: E501 {}\n", "x ".repeat(200));
    let fs = parse(Sensor::Lint, "ruff check", &long);
    let m = &one(&fs).message;
    assert!(m.chars().count() <= 160);
    assert!(!m.contains('\n'));
}

fn finding(rule: &str, file: &str, line: u32) -> Finding {
    Finding {
        sensor: Sensor::Lint,
        rule: rule.into(),
        file: Some(PathBuf::from(file)),
        line: Some(line),
        message: "msg".into(),
        hint: Some("do this".into()),
    }
}

fn report(sensor: Sensor, findings: Vec<Finding>, more: u32) -> SensorReport {
    SensorReport {
        sensor,
        command: "x".into(),
        exit: Some(1),
        duration: std::time::Duration::ZERO,
        findings,
        more,
        timed_out: false,
    }
}

#[test]
fn correction_format_and_cap() {
    assert_eq!(correction(&[report(Sensor::Lint, vec![], 0)]), None);
    let c = correction(&[
        report(Sensor::Lint, vec![finding("clippy::x", "src/a.rs", 3)], 0),
        report(Sensor::Test, vec![finding("test:t", "src/b.rs", 9)], 0),
    ])
    .unwrap();
    assert!(
        c.contains("\nlint:\n- clippy::x · src/a.rs:3 · msg · hint: do this"),
        "{c}"
    );
    assert!(
        c.contains("\ntest:\n- test:t · src/b.rs:9 · msg · hint: do this"),
        "{c}"
    );
    assert!(c.lines().next().unwrap().contains("2 findings"));

    let many: Vec<Finding> = (0..20).map(|i| finding("r", "src/a.rs", i)).collect();
    let c = correction(&[report(Sensor::Lint, many, 30)]).unwrap();
    assert!(c.chars().count() <= 1200, "{}", c.chars().count());
    assert!(c.contains("more)"), "{c}");
}
