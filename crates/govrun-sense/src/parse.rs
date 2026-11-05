//! Turns tool output into structured findings. One parser per output
//! shape; the command picks the parser, and unknown output falls back to
//! trying every parser, then to one `unparsed` finding.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::sensors::{Finding, Sensor};

/// Longest finding message, in characters.
pub const MESSAGE_CHARS: usize = 160;

/// `text` with every detected secret replaced by `[redacted:<kind>]`.
pub fn redacted(text: &str) -> String {
    govrun_tools::secrets::redact(text).0
}

/// One line, at most `MESSAGE_CHARS` characters.
pub fn clip(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= MESSAGE_CHARS {
        return one;
    }
    let mut out: String = one.chars().take(MESSAGE_CHARS - 1).collect();
    out.push('…');
    out
}

fn finding(
    sensor: Sensor,
    rule: &str,
    file: Option<&str>,
    line: Option<u32>,
    message: &str,
    hint: Option<String>,
) -> Finding {
    Finding {
        sensor,
        rule: rule.to_string(),
        file: file.filter(|f| !f.is_empty()).map(PathBuf::from),
        line,
        message: clip(&redacted(message)),
        hint: hint.map(|h| clip(&redacted(&h))).filter(|h| !h.is_empty()),
    }
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("sensor output pattern")
}

/// Which parser a command's output goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Cargo,
    Rustfmt,
    Ruff,
    Mypy,
    Pytest,
    Eslint,
    Tsc,
    Go,
    Any,
}

fn shape_of(command: &str) -> Shape {
    let c = command.to_ascii_lowercase();
    let has = |w: &str| {
        c.split_whitespace()
            .any(|t| t == w || t.ends_with(&format!("/{w}")))
    };
    if c.contains("cargo fmt") || has("rustfmt") {
        Shape::Rustfmt
    } else if has("cargo") {
        Shape::Cargo
    } else if has("ruff") {
        Shape::Ruff
    } else if has("mypy") {
        Shape::Mypy
    } else if has("pytest") {
        Shape::Pytest
    } else if has("eslint") {
        Shape::Eslint
    } else if has("tsc") {
        Shape::Tsc
    } else if has("go") || has("gofmt") {
        Shape::Go
    } else {
        Shape::Any
    }
}

/// Findings in `output` of `command` run as `sensor`.
pub fn parse(sensor: Sensor, command: &str, output: &str) -> Vec<Finding> {
    let found = match shape_of(command) {
        Shape::Cargo => {
            let mut f = rustc_json(sensor, output);
            if f.is_empty() {
                f = rustc_human(sensor, output);
            }
            f.extend(cargo_test(sensor, output));
            f
        }
        Shape::Rustfmt => rustfmt(sensor, output),
        Shape::Ruff => ruff(sensor, output),
        Shape::Mypy => mypy(sensor, output),
        Shape::Pytest => pytest(sensor, output),
        Shape::Eslint => eslint(sensor, output),
        Shape::Tsc => tsc(sensor, output),
        Shape::Go => go(sensor, output),
        Shape::Any => Vec::new(),
    };
    if !found.is_empty() {
        return found;
    }
    any(sensor, output)
}

/// Every parser in turn; the first that finds something wins.
fn any(sensor: Sensor, output: &str) -> Vec<Finding> {
    let parsers: [fn(Sensor, &str) -> Vec<Finding>; 11] = [
        rustc_json,
        cargo_test,
        rustc_human,
        rustfmt,
        ruff,
        mypy,
        pytest,
        eslint,
        tsc,
        go_test,
        go,
    ];
    for p in parsers {
        let f = p(sensor, output);
        if !f.is_empty() {
            return f;
        }
    }
    Vec::new()
}

/// The one finding for output no parser understood.
pub fn unparsed(sensor: Sensor, output: &str) -> Finding {
    let first = output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("the command failed with no output");
    finding(sensor, "unparsed", None, None, first, None)
}

// ---- rustc / clippy (JSON) ---------------------------------------------

/// `cargo clippy|check|build --message-format json` lines.
pub fn rustc_json(sensor: Sensor, output: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for line in output.lines() {
        let l = line.trim();
        if !l.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        if v.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(m) = v.get("message") else { continue };
        let level = m.get("level").and_then(Value::as_str).unwrap_or("");
        if level != "error" && level != "warning" {
            continue;
        }
        let spans = m.get("spans").and_then(Value::as_array);
        let primary = spans.and_then(|s| {
            s.iter()
                .find(|x| x.get("is_primary").and_then(Value::as_bool) == Some(true))
                .or_else(|| s.first())
        });
        let Some(span) = primary else { continue };
        let rule = m
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .unwrap_or(level);
        let file = span.get("file_name").and_then(Value::as_str);
        let line_no = span
            .get("line_start")
            .and_then(Value::as_u64)
            .map(|n| n as u32);
        let message = m.get("message").and_then(Value::as_str).unwrap_or("");
        let hint = m
            .get("children")
            .and_then(Value::as_array)
            .and_then(|c| {
                c.iter().find(|x| {
                    matches!(
                        x.get("level").and_then(Value::as_str),
                        Some("help") | Some("note")
                    ) && x
                        .get("message")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.starts_with("for further information"))
                })
            })
            .and_then(|x| x.get("message").and_then(Value::as_str))
            .map(str::to_string);
        out.push(finding(sensor, rule, file, line_no, message, hint));
    }
    out
}

static RUSTC_HEAD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(error|warning)(?:\[([A-Za-z0-9_:]+)\])?: (.+)$"));
static RUSTC_AT: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*--> (.+?):(\d+):\d+"));

/// Human rustc output (`error[E0425]: …` then ` --> file:line:col`).
pub fn rustc_human(sensor: Sensor, output: &str) -> Vec<Finding> {
    let lines: Vec<&str> = output.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(c) = RUSTC_HEAD.captures(l) else {
            continue;
        };
        let at = lines
            .iter()
            .skip(i + 1)
            .take(3)
            .find_map(|n| RUSTC_AT.captures(n));
        let Some(at) = at else { continue };
        let rule = c.get(2).map_or(&c[1], |m| m.as_str());
        let line = at[2].parse().ok();
        out.push(finding(sensor, rule, Some(&at[1]), line, &c[3], None));
    }
    out
}

// ---- cargo test ------------------------------------------------------------

static TEST_FAILED: LazyLock<Regex> = LazyLock::new(|| re(r"^test (\S+) \.\.\. FAILED$"));
static PANIC: LazyLock<Regex> =
    LazyLock::new(|| re(r"^thread '([^']+)' panicked at (.+?):(\d+):\d+:?\s*(.*)$"));

/// `test x ... FAILED` lines, with the panic line of the same test. One
/// pass: failed names in order, and each test's first panic.
pub fn cargo_test(sensor: Sensor, output: &str) -> Vec<Finding> {
    let lines: Vec<&str> = output.lines().collect();
    let mut failed: Vec<&str> = Vec::new();
    let mut panics: HashMap<&str, (String, Option<u32>, String)> = HashMap::new();
    for (i, l) in lines.iter().enumerate() {
        if let Some(c) = TEST_FAILED.captures(l.trim_end()) {
            let name = c.get(1).map_or("", |m| m.as_str());
            if !failed.contains(&name) {
                failed.push(name);
            }
            continue;
        }
        let Some(c) = PANIC.captures(l) else { continue };
        let name = c.get(1).map_or("", |m| m.as_str());
        if panics.contains_key(name) {
            continue;
        }
        let inline = c[4].trim();
        let message = if inline.is_empty() {
            lines
                .get(i + 1)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        } else {
            inline.to_string()
        };
        panics.insert(name, (c[2].to_string(), c[3].parse().ok(), message));
    }
    failed
        .into_iter()
        .map(|name| {
            let (file, line, message) = match panics.get(name) {
                Some((f, l, m)) => (Some(f.as_str()), *l, m.as_str()),
                None => (None, None, "failed"),
            };
            finding(sensor, &format!("test:{name}"), file, line, message, None)
        })
        .collect()
}

// ---- rustfmt -----------------------------------------------------------------

static RUSTFMT: LazyLock<Regex> = LazyLock::new(|| re(r"^Diff in (.+?) at line (\d+):?$"));

/// `cargo fmt --check`: `Diff in <file> at line N:`.
pub fn rustfmt(sensor: Sensor, output: &str) -> Vec<Finding> {
    output
        .lines()
        .filter_map(|l| RUSTFMT.captures(l.trim()))
        .map(|c| {
            finding(
                sensor,
                "rustfmt",
                Some(&c[1]),
                c[2].parse().ok(),
                "not formatted",
                Some("run the fmt command from the brief".to_string()),
            )
        })
        .collect()
}

// ---- python ------------------------------------------------------------------

static RUFF: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(.+?):(\d+):\d+: ([A-Z]{1,4}\d{1,4}) (\[\*\] )?(.+)$"));

/// ruff concise: `file:line:col: CODE message`.
pub fn ruff(sensor: Sensor, output: &str) -> Vec<Finding> {
    output
        .lines()
        .filter_map(|l| RUFF.captures(l.trim()))
        .map(|c| {
            let hint = c
                .get(4)
                .map(|_| "fixable with `ruff check --fix`".to_string());
            finding(sensor, &c[3], Some(&c[1]), c[2].parse().ok(), &c[5], hint)
        })
        .collect()
}

static MYPY: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(.+?):(\d+)(?::\d+)?: error: (.+?)(?:\s+\[([a-z0-9-]+)\])?$"));

/// mypy: `file:line: error: message  [code]`.
pub fn mypy(sensor: Sensor, output: &str) -> Vec<Finding> {
    output
        .lines()
        .filter_map(|l| MYPY.captures(l.trim()))
        .map(|c| {
            let rule = c.get(4).map_or("mypy", |m| m.as_str());
            finding(sensor, rule, Some(&c[1]), c[2].parse().ok(), &c[3], None)
        })
        .collect()
}

static PYTEST: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(FAILED|ERROR) ([^:\s]+)(?:::(\S+))?(?: - (.+))?$"));

/// pytest short summary: `FAILED tests/test_a.py::test_x - message`.
pub fn pytest(sensor: Sensor, output: &str) -> Vec<Finding> {
    output
        .lines()
        .filter_map(|l| PYTEST.captures(l.trim()))
        .map(|c| {
            let name = c.get(3).map_or(&c[2], |m| m.as_str());
            let message = c
                .get(4)
                .map_or(c[1].to_ascii_lowercase(), |m| m.as_str().to_string());
            finding(
                sensor,
                &format!("test:{name}"),
                Some(&c[2]),
                None,
                &message,
                None,
            )
        })
        .collect()
}

// ---- javascript --------------------------------------------------------------

static ESLINT_COMPACT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(.+?): line (\d+), col \d+, (Error|Warning) - (.+?)(?: \(([@\w/-]+)\))?$")
});

/// eslint compact lines, or eslint JSON output.
pub fn eslint(sensor: Sensor, output: &str) -> Vec<Finding> {
    let t = output.trim_start();
    if t.starts_with('[')
        && let Ok(Value::Array(files)) = serde_json::from_str::<Value>(t.trim_end())
    {
        let mut out = Vec::new();
        for f in &files {
            let path = f.get("filePath").and_then(Value::as_str);
            for m in f
                .get("messages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let rule = m.get("ruleId").and_then(Value::as_str).unwrap_or("eslint");
                let line = m.get("line").and_then(Value::as_u64).map(|n| n as u32);
                let msg = m.get("message").and_then(Value::as_str).unwrap_or("");
                out.push(finding(sensor, rule, path, line, msg, None));
            }
        }
        return out;
    }
    output
        .lines()
        .filter_map(|l| ESLINT_COMPACT.captures(l.trim()))
        .map(|c| {
            let rule = c.get(5).map_or("eslint", |m| m.as_str());
            finding(sensor, rule, Some(&c[1]), c[2].parse().ok(), &c[4], None)
        })
        .collect()
}

static TSC: LazyLock<Regex> = LazyLock::new(|| re(r"^(.+?)\((\d+),\d+\): error (TS\d+): (.+)$"));

/// tsc: `file(line,col): error TSxxxx: message`.
pub fn tsc(sensor: Sensor, output: &str) -> Vec<Finding> {
    output
        .lines()
        .filter_map(|l| TSC.captures(l.trim()))
        .map(|c| finding(sensor, &c[3], Some(&c[1]), c[2].parse().ok(), &c[4], None))
        .collect()
}

// ---- go ------------------------------------------------------------------------

static GO_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^(\S+\.go):(\d+)(?::\d+)?: (.+)$"));
static GO_FAIL: LazyLock<Regex> = LazyLock::new(|| re(r"^--- FAIL: (\S+)"));

/// `go test`: `--- FAIL: TestX` with the `file:line: message` under it.
pub fn go_test(sensor: Sensor, output: &str) -> Vec<Finding> {
    let lines: Vec<&str> = output.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(c) = GO_FAIL.captures(l.trim()) else {
            continue;
        };
        let at = lines
            .iter()
            .skip(i + 1)
            .take(5)
            .find_map(|n| GO_LINE.captures(n.trim()));
        let (file, line, msg) = match &at {
            Some(a) => (Some(a[1].to_string()), a[2].parse().ok(), a[3].to_string()),
            None => (None, None, "failed".to_string()),
        };
        out.push(finding(
            sensor,
            &format!("test:{}", &c[1]),
            file.as_deref(),
            line,
            &msg,
            None,
        ));
    }
    out
}

/// go vet and go build: `file:line:col: message`; go test failures too.
pub fn go(sensor: Sensor, output: &str) -> Vec<Finding> {
    let tests = go_test(sensor, output);
    if !tests.is_empty() {
        return tests;
    }
    output
        .lines()
        .filter_map(|l| GO_LINE.captures(l.trim().trim_start_matches("vet: ")))
        .map(|c| finding(sensor, "go", Some(&c[1]), c[2].parse().ok(), &c[3], None))
        .collect()
}
