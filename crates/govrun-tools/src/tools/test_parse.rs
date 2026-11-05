//! The parsers behind `test`: the failures of a cargo, pytest, jest or
//! vitest, or go test run, read from its output. A runner none of them
//! knows is not parsed (the tool returns the tail instead).

use std::sync::LazyLock;

use regex::Regex;

/// Lines of one failure's message at most.
pub const MESSAGE_LINES: usize = 20;
/// Characters of one message line at most.
const LINE_CHARS: usize = 300;

/// One failed test.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Failure {
    pub name: String,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub message: String,
}

/// A run's counts and its failures, in the order the runner printed them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Parsed {
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub failures: Vec<Failure>,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("fixed pattern")
}

/// The counts and failures in `text`, or `None` when no known runner
/// printed it.
pub fn parse(text: &str) -> Option<Parsed> {
    cargo(text)
        .or_else(|| pytest(text))
        .or_else(|| vitest(text))
        .or_else(|| jest(text))
        .or_else(|| gotest(text))
}

/// At most [`MESSAGE_LINES`] lines, each clipped, without blank edges.
fn message(lines: &[&str]) -> String {
    let mut v: Vec<String> = lines
        .iter()
        .map(|l| l.trim_end().chars().take(LINE_CHARS).collect::<String>())
        .collect();
    while v.last().is_some_and(|l| l.trim().is_empty()) {
        v.pop();
    }
    let skip = v.iter().take_while(|l| l.trim().is_empty()).count();
    v.into_iter()
        .skip(skip)
        .take(MESSAGE_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The number written just before `word` in `s` (`3 passed` gives 3).
fn count_before(s: &str, word: &str) -> Option<u64> {
    let t: Vec<&str> = s.split_whitespace().collect();
    let i = t
        .iter()
        .position(|w| w.trim_matches(|c| c == ',' || c == ';') == word)?;
    t.get(i.checked_sub(1)?)?.trim_matches(',').parse().ok()
}

// ---- cargo test ----------------------------------------------------------

fn cargo(text: &str) -> Option<Parsed> {
    static PANIC: LazyLock<Regex> =
        LazyLock::new(|| re(r"panicked at (?:'(.*)', )?([^\s:']+):(\d+):\d+"));
    let mut p = Parsed::default();
    let (mut results, mut seen) = (false, false);
    let (mut ok, mut failed_lines, mut ignored) = (0u64, 0u64, 0u64);
    let mut names: Vec<String> = Vec::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix("test result: ") {
            results = true;
            seen = true;
            for seg in rest.split(';') {
                p.passed += count_before(seg, "passed").unwrap_or(0);
                p.failed += count_before(seg, "failed").unwrap_or(0);
                p.skipped += count_before(seg, "ignored").unwrap_or(0);
            }
        } else if let Some(t) = l.strip_prefix("test ") {
            let Some((name, verdict)) = t.rsplit_once(" ... ") else {
                continue;
            };
            seen = true;
            match verdict.split_whitespace().next() {
                Some("ok") => ok += 1,
                Some("ignored") => ignored += 1,
                Some("FAILED") => {
                    failed_lines += 1;
                    names.push(name.to_string());
                }
                _ => {}
            }
        }
    }
    if !seen {
        return None;
    }
    if !results {
        (p.passed, p.failed, p.skipped) = (ok, failed_lines, ignored);
    }
    // The `---- name stdout ----` blocks, up to `failures:`, the next block
    // or the result line.
    let mut blocks: Vec<(String, Vec<&str>)> = Vec::new();
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("---- ") {
            let name = h
                .strip_suffix(" stdout ----")
                .or_else(|| h.strip_suffix(" ----"))
                .unwrap_or(h);
            blocks.push((name.to_string(), Vec::new()));
        } else if l == "failures:" || l.starts_with("test result: ") {
            // Closes the open block: later lines belong to none.
            blocks.push((String::new(), Vec::new()));
        } else if let Some((_, lines)) = blocks.last_mut() {
            lines.push(l);
        }
    }
    for name in names {
        let mut f = Failure {
            name: name.clone(),
            ..Failure::default()
        };
        let block = blocks.iter().find(|(n, _)| *n == name).map(|(_, l)| l);
        if let Some(lines) = block {
            let lines: Vec<&str> = lines
                .iter()
                .copied()
                .filter(|l| {
                    !l.starts_with("note: run with `RUST_BACKTRACE")
                        && !l.starts_with("stack backtrace:")
                })
                .collect();
            match lines.iter().position(|l| PANIC.is_match(l)) {
                Some(i) => {
                    let c = PANIC.captures(lines[i]).expect("matched");
                    f.file = Some(c[2].to_string());
                    f.line = c[3].parse().ok();
                    let mut body: Vec<&str> = Vec::new();
                    // The old form puts the message on the panic line.
                    let old = c.get(1).map(|m| m.as_str().to_string());
                    if let Some(m) = &old {
                        body.push(m);
                    }
                    body.extend(&lines[i + 1..]);
                    f.message = message(&body);
                }
                None => f.message = message(&lines),
            }
        }
        p.failures.push(f);
    }
    Some(p)
}

// ---- pytest --------------------------------------------------------------

fn pytest(text: &str) -> Option<Parsed> {
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
        re(r"^=*\s*(.*\b(?:passed|failed|errors?|skipped|no tests ran)\b.*) in \d+(?:\.\d+)?s\b")
    });
    static SHORT: LazyLock<Regex> = LazyLock::new(|| re(r"^(FAILED|ERROR) (\S+?)(?: - (.*))?$"));
    static HEAD: LazyLock<Regex> = LazyLock::new(|| re(r"^_{2,} (.+?) _{2,}$"));
    static LOC: LazyLock<Regex> = LazyLock::new(|| re(r"^(\S+?\.py):(\d+): "));
    let lines: Vec<&str> = text.lines().collect();
    let summary = lines
        .iter()
        .rev()
        .find_map(|l| SUMMARY.captures(l).map(|c| c[1].to_string()))?;
    let mut p = Parsed::default();
    for part in summary.split(", ") {
        let n = part
            .split_whitespace()
            .next()
            .and_then(|w| w.parse::<u64>().ok())
            .unwrap_or(0);
        if part.contains("passed") {
            p.passed += n;
        } else if part.contains("failed") || part.contains("error") {
            p.failed += n;
        } else if part.contains("skipped") {
            p.skipped += n;
        }
    }
    // The detail blocks: `___ name ___`, to the next header or `====`.
    let mut blocks: Vec<(String, Vec<&str>)> = Vec::new();
    for l in &lines {
        if let Some(c) = HEAD.captures(l) {
            blocks.push((c[1].to_string(), Vec::new()));
        } else if l.starts_with("===") {
            blocks.push((String::new(), Vec::new()));
        } else if let Some((_, b)) = blocks.last_mut() {
            b.push(l);
        }
    }
    let detail = |id: &str| -> (Option<String>, Option<u64>, String) {
        let key = id
            .split_once("::")
            .map_or(id, |(_, r)| r)
            .replace("::", ".");
        let block = blocks
            .iter()
            .find(|(h, _)| !h.is_empty() && (*h == key || key.ends_with(h.as_str())));
        let Some((_, b)) = block else {
            return (None, None, String::new());
        };
        let loc = b.iter().rev().find_map(|l| LOC.captures(l));
        let e: Vec<&str> = b
            .iter()
            .filter_map(|l| l.strip_prefix("E ").or_else(|| l.strip_prefix("E\t")))
            .collect();
        (
            loc.as_ref().map(|c| c[1].to_string()),
            loc.as_ref().and_then(|c| c[2].parse().ok()),
            message(&e),
        )
    };
    for l in &lines {
        let Some(c) = SHORT.captures(l) else {
            continue;
        };
        let id = c[2].to_string();
        let (file, line, detail_msg) = detail(&id);
        let summary_msg = c.get(3).map_or("", |m| m.as_str()).to_string();
        p.failures.push(Failure {
            file: file.or_else(|| id.split_once("::").map(|(f, _)| f.to_string())),
            line,
            message: if detail_msg.is_empty() {
                summary_msg
            } else {
                detail_msg
            },
            name: id,
        });
    }
    if p.failures.is_empty() {
        // No short summary (`-rN`): the headers name the failures.
        for (h, b) in &blocks {
            if h.is_empty() || b.is_empty() {
                continue;
            }
            let (file, line, msg) = detail(h);
            p.failures.push(Failure {
                name: h.clone(),
                file,
                line,
                message: msg,
            });
        }
    }
    Some(p)
}

// ---- jest ----------------------------------------------------------------

/// The first stack frame outside `node_modules`: `at f (file:3:4)` or
/// `at file:3:4`.
fn frame(lines: &[&str]) -> (Option<String>, Option<u64>) {
    static AT: LazyLock<Regex> =
        LazyLock::new(|| re(r"^\s*(?:at |❯ )(?:.*?\()?([^\s()]+\.[A-Za-z]+):(\d+):\d+\)?\s*$"));
    for l in lines {
        if l.contains("node_modules") {
            continue;
        }
        if let Some(c) = AT.captures(l) {
            return (Some(c[1].to_string()), c[2].parse().ok());
        }
    }
    (None, None)
}

/// A block's text without its stack frames, dedented.
fn block_message(lines: &[&str]) -> String {
    let body: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with("at ") && !t.starts_with("❯ ")
        })
        .collect();
    let indent = body
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let dedented: Vec<&str> = body
        .iter()
        .map(|l| {
            if l.len() >= indent {
                &l[indent..]
            } else {
                l.trim_start()
            }
        })
        .collect();
    message(&dedented)
}

fn jest(text: &str) -> Option<Parsed> {
    let totals = text.lines().find(|l| l.starts_with("Tests:"))?;
    let mut p = Parsed {
        passed: count_before(totals, "passed").unwrap_or(0),
        failed: count_before(totals, "failed").unwrap_or(0),
        skipped: count_before(totals, "skipped").unwrap_or(0)
            + count_before(totals, "todo").unwrap_or(0),
        failures: Vec::new(),
    };
    let lines: Vec<&str> = text.lines().collect();
    let heads: Vec<usize> = (0..lines.len())
        .filter(|&i| {
            let t = lines[i].trim_start();
            lines[i].starts_with("  ● ") || (lines[i].starts_with('●') && t.len() > 3)
        })
        .collect();
    for (k, &i) in heads.iter().enumerate() {
        let name = lines[i]
            .trim_start()
            .trim_start_matches('●')
            .trim()
            .to_string();
        if name.starts_with("Console") || p.failures.iter().any(|f| f.name == name) {
            continue;
        }
        let end = heads.get(k + 1).copied().unwrap_or(lines.len());
        let mut body: Vec<&str> = Vec::new();
        for l in &lines[i + 1..end] {
            if l.starts_with("Test Suites:")
                || l.starts_with("Tests:")
                || l.starts_with("Summary of all failing")
                || l.starts_with("PASS ")
                || l.starts_with("FAIL ")
            {
                break;
            }
            body.push(l);
        }
        let (file, line) = frame(&body);
        p.failures.push(Failure {
            name,
            file,
            line,
            message: block_message(&body),
        });
    }
    Some(p)
}

fn vitest(text: &str) -> Option<Parsed> {
    static TOTALS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*Tests\s+.*\(\d+\)"));
    static FAIL: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*FAIL\s+(\S+)\s+>\s+(.+?)\s*$"));
    let totals = text.lines().find(|l| TOTALS.is_match(l))?;
    let count = |w: &str| -> u64 {
        totals
            .split('|')
            .find(|seg| seg.contains(w))
            .and_then(|seg| seg.split_whitespace().find_map(|t| t.parse().ok()))
            .unwrap_or(0)
    };
    let mut p = Parsed {
        passed: count("passed"),
        failed: count("failed"),
        skipped: count("skipped") + count("todo"),
        failures: Vec::new(),
    };
    let lines: Vec<&str> = text.lines().collect();
    let heads: Vec<usize> = (0..lines.len())
        .filter(|&i| FAIL.is_match(lines[i]))
        .collect();
    for (k, &i) in heads.iter().enumerate() {
        let c = FAIL.captures(lines[i]).expect("matched");
        let name = c[2].to_string();
        if p.failures.iter().any(|f| f.name == name) {
            continue;
        }
        let end = heads.get(k + 1).copied().unwrap_or(lines.len());
        let body: Vec<&str> = lines[i + 1..end]
            .iter()
            .copied()
            .take_while(|l| !l.starts_with('⎯') && !l.trim_start().starts_with("Test Files"))
            .collect();
        let (file, line) = frame(&body);
        p.failures.push(Failure {
            name,
            file: file.or_else(|| Some(c[1].to_string())),
            line,
            message: block_message(&body),
        });
    }
    Some(p)
}

// ---- go test -------------------------------------------------------------

fn gotest(text: &str) -> Option<Parsed> {
    static RESULT: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*)--- (PASS|FAIL|SKIP): (\S+)"));
    static OKPKG: LazyLock<Regex> = LazyLock::new(|| re(r"^ok\s+\S+\s+[\d.]+s"));
    static LOC: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+(\S+\.go):(\d+):\s?(.*)$"));
    let lines: Vec<&str> = text.lines().collect();
    let mut p = Parsed::default();
    let (mut ok_pkgs, mut results) = (0u64, false);
    let mut fails: Vec<(usize, String)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if let Some(c) = RESULT.captures(l) {
            results = true;
            let top = c[1].is_empty();
            match &c[2] {
                "PASS" if top => p.passed += 1,
                "SKIP" if top => p.skipped += 1,
                "FAIL" => fails.push((i, c[3].to_string())),
                _ => {}
            }
        } else if OKPKG.is_match(l) {
            ok_pkgs += 1;
        }
    }
    if !results && ok_pkgs == 0 {
        return None;
    }
    if p.passed == 0 {
        p.passed = ok_pkgs;
    }
    // A parent whose sub-test failed is not counted twice.
    let leaves: Vec<&(usize, String)> = fails
        .iter()
        .filter(|(_, n)| !fails.iter().any(|(_, m)| m.starts_with(&format!("{n}/"))))
        .collect();
    p.failed = leaves.len() as u64;
    for (i, name) in leaves {
        let mut body: Vec<String> = Vec::new();
        let (mut file, mut line) = (None, None);
        for l in &lines[i + 1..] {
            if !l.starts_with(' ') && !l.starts_with('\t') {
                break;
            }
            if l.trim_start().starts_with("--- ") {
                break;
            }
            match LOC.captures(l) {
                Some(c) => {
                    if file.is_none() {
                        file = Some(c[1].to_string());
                        line = c[2].parse().ok();
                    }
                    body.push(c[3].to_string());
                }
                None => body.push(l.trim_start().to_string()),
            }
        }
        let refs: Vec<&str> = body.iter().map(String::as_str).collect();
        p.failures.push(Failure {
            name: name.clone(),
            file,
            line,
            message: message(&refs),
        });
    }
    Some(p)
}
