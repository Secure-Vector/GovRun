//! What a child did, in lines the parent can check before it trusts the
//! child's own summary: the files it changed, the commands it ran with
//! their exit and test counts, the calls the gate denied, and what it
//! says it left out.

use std::path::{Path, PathBuf};

use govrun_agent::facts::CallRecord;

/// The line a child's task ends with, asking for the `not done:` line.
pub const NOT_DONE_ASK: &str = "When you finish, end with one line \"not done: …\" naming what you left out, or \"not done: nothing\".";

/// Paths shown on the `changed:` line before `+N more`.
const PATHS_SHOWN: usize = 8;
/// Commands shown as `ran:` lines.
const RAN_SHOWN: usize = 5;

/// Tests that passed and failed in one command's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub passed: u32,
    pub failed: u32,
}

/// One command a child ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub command: String,
    pub exit: Option<i32>,
    pub counts: Option<Counts>,
}

/// The structured part of a child's result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Handback {
    /// Files written, edited or patched, workspace-relative, deduped.
    pub changed: Vec<PathBuf>,
    pub ran: Vec<Ran>,
    /// Calls the gate or the user denied.
    pub blocked: usize,
    /// What the first denied call named.
    pub first_blocked: Option<String>,
    /// The child's own `not done:` line, without the prefix.
    pub not_done: Option<String>,
}

impl Handback {
    /// Takes in one finished call of the child.
    pub fn record(&mut self, workspace: &Path, r: &CallRecord, text: &str, verdict: &str) {
        if verdict == "blocked" {
            self.blocked += 1;
            if self.first_blocked.is_none() {
                self.first_blocked = Some(named(workspace, r));
            }
            return;
        }
        if r.ok && matches!(r.tool.as_str(), "edit" | "write" | "patch") {
            let files = if r.files_touched.is_empty() {
                &r.paths
            } else {
                &r.files_touched
            };
            for p in files {
                let rel = relative(workspace, p);
                if !self.changed.contains(&rel) {
                    self.changed.push(rel);
                }
            }
        }
        if matches!(r.tool.as_str(), "bash" | "job" | "test") {
            let command = match r.input.get("command").and_then(|c| c.as_str()) {
                Some(c) => one_line(c),
                None if r.tool == "job" => return,
                None => r.tool.clone(),
            };
            self.ran.push(Ran {
                command,
                exit: r.exit,
                counts: counts(text),
            });
        }
    }

    /// Takes the `not done:` line from the child's final text.
    pub fn finish(&mut self, final_text: &str) {
        self.not_done = not_done(final_text);
    }

    /// The hand-back lines, one per fact.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.changed.is_empty() && self.ran.is_empty() {
            out.push("changed: none · ran: none".to_string());
        } else {
            if !self.changed.is_empty() {
                let shown: Vec<String> = self
                    .changed
                    .iter()
                    .take(PATHS_SHOWN)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .collect();
                let mut line = format!("changed: {}", shown.join(", "));
                if self.changed.len() > PATHS_SHOWN {
                    line.push_str(&format!(", +{} more", self.changed.len() - PATHS_SHOWN));
                }
                out.push(line);
            }
            // The last commands: the latest test run is the one that counts.
            let skipped = self.ran.len().saturating_sub(RAN_SHOWN);
            if skipped > 0 {
                out.push(format!("ran: +{skipped} earlier"));
            }
            for r in self.ran.iter().skip(skipped) {
                let mut line = format!("ran: {}", r.command);
                if let Some(e) = r.exit {
                    line.push_str(&format!(" · exit {e}"));
                }
                match r.counts {
                    Some(c) if c.failed > 0 => {
                        line.push_str(&format!(" · {} passed, {} failed", c.passed, c.failed))
                    }
                    Some(c) => line.push_str(&format!(" · {} passed", c.passed)),
                    None => {}
                }
                out.push(line);
            }
        }
        if self.blocked > 0 {
            let calls = if self.blocked == 1 { "call" } else { "calls" };
            let mut line = format!("blocked: {} {calls} denied", self.blocked);
            if let Some(first) = &self.first_blocked {
                line.push_str(&format!(" · {first}"));
            }
            out.push(line);
        }
        out.push(format!(
            "not done: {}",
            self.not_done.as_deref().unwrap_or("not stated")
        ));
        out
    }
}

/// `task` with the `not done:` ask as its last line, unless it already
/// asks for one.
pub fn with_not_done_ask(task: &str) -> String {
    if task.to_lowercase().contains("not done:") {
        task.to_string()
    } else {
        format!("{}\n\n{NOT_DONE_ASK}", task.trim_end())
    }
}

/// The first line of `text` that starts with `not done:` (any case),
/// without the prefix: one line, control characters dropped, secrets
/// redacted, at most 120 characters.
pub fn not_done(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let head = l.get(..9)?;
        head.eq_ignore_ascii_case("not done:")
            .then(|| one_line(&l[9..]))
            .filter(|s| !s.is_empty())
    })
}

/// Test counts in a command's output: cargo, pytest, jest or vitest, and
/// the test tool's own `passed`/`failed` fields. `None` when none match.
pub fn counts(text: &str) -> Option<Counts> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim())
        && let (Some(p), Some(f)) = (
            v.get("passed").and_then(|x| x.as_u64()),
            v.get("failed").and_then(|x| x.as_u64()),
        )
    {
        return Some(Counts {
            passed: p as u32,
            failed: f as u32,
        });
    }
    let mut total: Option<Counts> = None;
    for line in text.lines() {
        let line = line.trim();
        // cargo: `test result: ok. 3 passed; 0 failed; 0 ignored; ...`
        // jest: `Tests: 1 failed, 4 passed, 5 total`
        // pytest: `===== 40 passed, 2 failed in 1.2s =====` or `40 passed in 0.1s`
        // vitest: `Tests  4 passed (4)`
        let framed = line.len() > 1
            && line.starts_with('=')
            && line.ends_with('=')
            && line.contains(" passed");
        let bare = line.chars().next().is_some_and(|c| c.is_ascii_digit())
            && line
                .find(" passed")
                .is_some_and(|i| line[i..].contains(" in "));
        let pytest = framed || bare;
        let part = line
            .strip_prefix("test result:")
            .or_else(|| line.strip_prefix("Tests:"))
            .or_else(|| pytest.then_some(line))
            .or_else(|| line.strip_prefix("Tests "));
        let found = part.map(|rest| Counts {
            passed: number_before(rest, "passed").unwrap_or(0),
            failed: number_before(rest, "failed").unwrap_or(0),
        });
        if let Some(c) = found
            && (c.passed > 0 || c.failed > 0)
        {
            let t = total.get_or_insert_with(Counts::default);
            t.passed += c.passed;
            t.failed += c.failed;
        }
    }
    total
}

/// The number right before `word` in `s` (`3 passed` gives 3).
fn number_before(s: &str, word: &str) -> Option<u32> {
    let words: Vec<&str> = s
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|w| !w.is_empty())
        .collect();
    words
        .windows(2)
        .find(|w| w[1].trim_end_matches(['.', ')']) == word)
        .and_then(|w| w[0].parse().ok())
}

/// What a denied call named: its command, else its first path, else the
/// tool, secrets redacted.
fn named(workspace: &Path, r: &CallRecord) -> String {
    let raw = match r.input.get("command").and_then(|c| c.as_str()) {
        Some(c) => one_line(c),
        None => match r.paths.first() {
            Some(p) => format!(
                "{} {}",
                r.tool,
                relative(workspace, p).to_string_lossy().replace('\\', "/")
            ),
            None => r.tool.clone(),
        },
    };
    govrun_core::secrets::redact(&raw).0
}

/// The first line of `s`, control characters dropped, secrets redacted,
/// at most 120 characters.
fn one_line(s: &str) -> String {
    let line: String = s
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let (clean, _) = govrun_core::secrets::redact(line.trim());
    let clean = clean.trim().to_string();
    if clean.chars().count() > 120 {
        let head: String = clean.chars().take(120).collect();
        format!("{head}…")
    } else {
        clean
    }
}

fn relative(workspace: &Path, p: &Path) -> PathBuf {
    let canon = workspace.canonicalize().ok();
    p.strip_prefix(workspace)
        .ok()
        .or_else(|| canon.as_ref().and_then(|c| p.strip_prefix(c).ok()))
        .unwrap_or(p)
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_from_cargo() {
        let t = "running 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored\n";
        assert_eq!(
            counts(t),
            Some(Counts {
                passed: 3,
                failed: 0
            })
        );
        let two = "test result: ok. 3 passed; 0 failed\ntest result: FAILED. 1 passed; 2 failed";
        assert_eq!(
            counts(two),
            Some(Counts {
                passed: 4,
                failed: 2
            })
        );
    }

    #[test]
    fn counts_from_pytest() {
        let t = "....\n========= 40 passed, 2 failed in 1.20s =========";
        assert_eq!(
            counts(t),
            Some(Counts {
                passed: 40,
                failed: 2
            })
        );
        assert_eq!(
            counts("12 passed in 0.10s"),
            Some(Counts {
                passed: 12,
                failed: 0
            })
        );
    }

    #[test]
    fn counts_from_jest_and_vitest() {
        let jest = "Tests:       1 failed, 4 passed, 5 total";
        assert_eq!(
            counts(jest),
            Some(Counts {
                passed: 4,
                failed: 1
            })
        );
        let vitest = " Tests  6 passed (6)";
        assert_eq!(
            counts(vitest),
            Some(Counts {
                passed: 6,
                failed: 0
            })
        );
    }

    #[test]
    fn counts_from_the_test_tool() {
        let doc = r#"{"command":"cargo test","passed":5,"failed":1,"skipped":0}"#;
        assert_eq!(
            counts(doc),
            Some(Counts {
                passed: 5,
                failed: 1
            })
        );
    }

    #[test]
    fn no_counts_in_plain_output() {
        assert_eq!(counts("ok  \tgithub.com/x/y\t0.01s"), None);
        assert_eq!(counts("hello\nworld"), None);
        assert_eq!(counts(""), None);
        // Digit-led but not a pytest summary.
        assert_eq!(counts("3 passed the check"), None);
    }

    #[test]
    fn not_done_is_one_capped_line() {
        let long = format!("not done: a\u{1b}[2Jb {}", "x".repeat(400));
        let got = not_done(&long).unwrap();
        assert!(got.starts_with("a[2Jb "), "{got}");
        assert!(got.chars().count() <= 121);
        assert!(!got.chars().any(char::is_control));
    }

    #[test]
    fn not_done_is_the_first_matching_line() {
        assert_eq!(
            not_done("Done.\nNot Done: the docs page\nnot done: other"),
            Some("the docs page".into())
        );
        assert_eq!(not_done("all finished"), None);
    }

    #[test]
    fn the_ask_is_added_once() {
        let once = with_not_done_ask("fix it");
        assert!(once.ends_with(NOT_DONE_ASK));
        assert_eq!(with_not_done_ask(&once), once);
    }
}
