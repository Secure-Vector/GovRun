//! The one muted line a finished tool row carries under it (live tool
//! rows): test counts, the exit and the last output line, or a count for
//! a read, a search or a listing. Pure text work on what the model got.

/// Longest line kept.
const MAX_COLS: usize = 160;

/// The result line of a finished call: `tool` as the model named it,
/// `text` what the tool returned, `summary` the one-line outcome
/// (`bash ls → exit 1, …`). `None` for a silent success or a tool with
/// nothing to count. The caller redacts secrets.
pub fn result_line(tool: &str, text: &str, summary: &str) -> Option<String> {
    let line = match tool {
        "bash" => bash_line(text, summary),
        "read" => count(text, "line"),
        "grep" => count(text, "match"),
        "glob" => count(text, "file"),
        _ => None,
    }?;
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(clip(&line))
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_COLS {
        return s.to_string();
    }
    let mut out: String = s.chars().take(MAX_COLS - 1).collect();
    out.push('…');
    out
}

fn count(text: &str, noun: &str) -> Option<String> {
    let n = text.lines().filter(|l| !l.trim().is_empty()).count();
    if n == 0 {
        return None;
    }
    Some(format!("{n} {noun}{}", if n == 1 { "" } else { "s" }))
}

/// The exit code in a bash summary (`… → exit 0, …`); `None` for a
/// signal or a timeout.
fn exit_of(summary: &str) -> Option<i64> {
    let rest = &summary[summary.rfind("→ exit ")? + "→ exit ".len()..];
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '-')?;
    rest[..end].parse().ok()
}

fn bash_line(text: &str, summary: &str) -> Option<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    // The closing TOON object (exit, duration, bytes) is not output.
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines
        .last()
        .is_some_and(|l| l.contains("exit") && l.contains("duration") && l.contains("bytes"))
    {
        lines.pop();
    }
    if let Some(t) = test_counts(&lines) {
        return Some(t);
    }
    let last = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with("[…"));
    match (exit_of(summary), last) {
        (Some(0), Some(l)) => Some(l.to_string()),
        (Some(0), None) | (None, None) => None,
        (Some(c), Some(l)) => Some(format!("exit {c} · {l}")),
        (Some(c), None) => Some(format!("exit {c}")),
        (None, Some(l)) => Some(l.to_string()),
    }
}

/// `N passed`/`N failed` pairs on a line, in any of the runners' forms.
fn pairs(line: &str) -> (Option<u64>, Option<u64>) {
    let words: Vec<&str> = line
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let (mut passed, mut failed) = (None, None);
    for w in words.windows(2) {
        if let Ok(n) = w[0].parse::<u64>() {
            match w[1] {
                "passed" => passed = Some(passed.unwrap_or(0) + n),
                "failed" => failed = Some(failed.unwrap_or(0) + n),
                _ => {}
            }
        }
    }
    (passed, failed)
}

/// Test counts: cargo's `test result:` lines are summed across test
/// binaries; pytest, jest and vitest use their last summary line.
fn test_counts(lines: &[&str]) -> Option<String> {
    let (mut p, mut f, mut cargo) = (0u64, 0u64, false);
    for l in lines {
        let t = l.trim_start();
        if t.starts_with("test result:") {
            let (a, b) = pairs(&t.replace(';', " "));
            p += a.unwrap_or(0);
            f += b.unwrap_or(0);
            cargo = true;
        }
    }
    if cargo {
        return Some(format!("{p} passed · {f} failed"));
    }
    for l in lines.iter().rev() {
        let t = l.trim().trim_matches('=').trim();
        let runner = t.starts_with("Tests:")
            || t.starts_with("Tests ")
            || (t.contains(" in ") && (t.contains(" passed") || t.contains(" failed")))
            || t.ends_with(" passed")
            || t.ends_with(" failed");
        if !runner {
            continue;
        }
        let (a, b) = pairs(t);
        if a.is_some() || b.is_some() {
            return Some(format!(
                "{} passed · {} failed",
                a.unwrap_or(0),
                b.unwrap_or(0)
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_sums_binaries() {
        let t = "running 2 tests\ntest result: ok. 100 passed; 0 failed; 1 ignored; 0 measured\n\ntest result: ok. 112 passed; 0 failed; 0 ignored\n{exit:0,duration:\"6.1s\",bytes:300}";
        assert_eq!(
            result_line(
                "bash",
                t,
                "bash cargo test → exit 0, 300 bytes, 0 stderr lines"
            )
            .as_deref(),
            Some("212 passed · 0 failed")
        );
    }

    #[test]
    fn pytest_jest_vitest() {
        let s = "bash x → exit 1, 1 bytes, 0 stderr lines";
        assert_eq!(
            result_line(
                "bash",
                "...\n===== 2 failed, 210 passed, 3 skipped in 1.20s =====\n",
                s
            )
            .as_deref(),
            Some("210 passed · 2 failed")
        );
        assert_eq!(
            result_line(
                "bash",
                "Tests:       1 failed, 211 passed, 212 total\nTime: 2s",
                s
            )
            .as_deref(),
            Some("211 passed · 1 failed")
        );
        assert_eq!(
            result_line("bash", " Tests  212 passed (212)\n Duration 3s", s).as_deref(),
            Some("212 passed · 0 failed")
        );
    }

    #[test]
    fn exit_and_last_line() {
        let s1 = "bash make → exit 2, 10 bytes, 1 stderr lines";
        assert_eq!(
            result_line("bash", "building\nerror: no rule\n\n", s1).as_deref(),
            Some("exit 2 · error: no rule")
        );
        let s0 = "bash ls → exit 0, 10 bytes, 0 stderr lines";
        assert_eq!(result_line("bash", "a\nb\n", s0).as_deref(), Some("b"));
        assert_eq!(result_line("bash", "", s0), None);
    }

    #[test]
    fn counts_for_read_grep_glob() {
        assert_eq!(
            result_line("read", "a\nb\nc\n", "").as_deref(),
            Some("3 lines")
        );
        assert_eq!(result_line("grep", "x:1\n", "").as_deref(), Some("1 match"));
        assert_eq!(
            result_line("glob", "a\nb\n", "").as_deref(),
            Some("2 files")
        );
        assert_eq!(result_line("edit", "ok", ""), None);
    }
}
