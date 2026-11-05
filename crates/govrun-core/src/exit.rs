//! The two lines every path prints when an agent ends: the view, the
//! harness alone, `--plain` and the setup card all call these, so the
//! closing line and the audit line read the same everywhere.

use std::path::Path;

use crate::money::usd_text;

/// How many characters of the task id the closing line shows.
pub const SHORT_ID_CHARS: usize = 8;

/// `agent <name> (<8-char id>) · <status> · <counts> · <spend>`. The
/// spend is [`usd_text`] and is left out (with its separator) when
/// `None`; an empty name reads `-`; the id is cut to its first
/// [`SHORT_ID_CHARS`] characters.
pub fn exit_line(
    name: &str,
    id: &str,
    status: &str,
    counts: &str,
    spend_micro_usd: Option<u64>,
) -> String {
    exit_line_costed(name, id, status, counts, spend_micro_usd, false)
}

/// [`exit_line`], with ` · cost unknown` after the spend when a call of the
/// run came back without a usage report (its zero cost means unknown).
pub fn exit_line_costed(
    name: &str,
    id: &str,
    status: &str,
    counts: &str,
    spend_micro_usd: Option<u64>,
    cost_unknown: bool,
) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "-" } else { name };
    let short: String = id.chars().take(SHORT_ID_CHARS).collect();
    let mut line = format!("agent {name} ({short}) · {status} · {counts}");
    if let Some(spend) = spend_micro_usd {
        line.push_str(" · ");
        line.push_str(&usd_text(spend));
        if cost_unknown {
            line.push_str(" · cost unknown");
        }
    }
    line
}

/// Signs the closing lines once: the first [`exit_line`] among `lines`
/// (it starts `agent `) gains `<brand> · ` in front, so a session ends
/// with `GovRun · agent repo (937c7955) · completed · …`; every other
/// line, the audit lines included, is left as it is. The brand comes from
/// the caller (the brand strings live in `govrun-tui`).
pub fn sign_off(brand: &str, lines: &mut [String]) {
    // Idempotent: lines already signed are left as they are.
    let signed = format!("{brand} · agent ");
    if lines.iter().any(|l| l.starts_with(&signed)) {
        return;
    }
    if let Some(first) = lines.iter_mut().find(|l| l.starts_with("agent ")) {
        *first = format!("{brand} · {first}");
    }
}

/// `  audit <path>` (two spaces), the line under [`exit_line`].
pub fn audit_line(path: impl AsRef<Path>) -> String {
    format!("  audit {}", path.as_ref().display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_unknown_follows_the_spend() {
        assert_eq!(
            exit_line_costed(
                "repo",
                "937c7955aa",
                "completed",
                "1 recorded",
                Some(0),
                true
            ),
            "agent repo (937c7955) · completed · 1 recorded · $0.00 · cost unknown"
        );
        assert_eq!(
            exit_line_costed(
                "repo",
                "937c7955aa",
                "completed",
                "1 recorded",
                Some(0),
                false
            ),
            exit_line("repo", "937c7955aa", "completed", "1 recorded", Some(0))
        );
    }

    #[test]
    fn the_sign_off_brands_the_first_agent_line_once() {
        let mut lines = vec![
            exit_line("repo", "937c7955-1c2d", "completed", "1 recorded", Some(0)),
            audit_line("/a/1.jsonl"),
            exit_line("docs", "11112222-3333", "completed", "0 recorded", None),
            audit_line("/a/2.jsonl"),
        ];
        sign_off("GovRun", &mut lines);
        assert_eq!(
            lines[0],
            "GovRun · agent repo (937c7955) · completed · 1 recorded · $0.00"
        );
        assert_eq!(lines[1], "  audit /a/1.jsonl", "the audit line unchanged");
        assert!(lines[2].starts_with("agent docs"), "once: {}", lines[2]);
        let before = lines.clone();
        sign_off("GovRun", &mut lines);
        assert_eq!(lines, before, "signing twice changes nothing");
        let mut none = vec!["setup · nothing started".to_string()];
        sign_off("GovRun", &mut none);
        assert_eq!(none, ["setup · nothing started"]);
    }

    #[test]
    fn the_exit_line_reads_the_same_on_every_path() {
        assert_eq!(
            exit_line(
                "repo",
                "937c7955-1c2d-4e3f-8a9b-0c1d2e3f4a5b",
                "stopped by you",
                "3 checked · 2 blocked",
                Some(1_160)
            ),
            "agent repo (937c7955) · stopped by you · 3 checked · 2 blocked · $0.0012"
        );
        assert_eq!(
            exit_line(
                "fix the login bug",
                "abcdef0123",
                "completed",
                "1 recorded",
                Some(0)
            ),
            "agent fix the login bug (abcdef01) · completed · 1 recorded · $0.00"
        );
        // No spend: the separator goes with it.
        assert_eq!(
            exit_line("repo", "937c7955", "interrupted", "0 recorded", None),
            "agent repo (937c7955) · interrupted · 0 recorded"
        );
        // An empty name reads `-`; a short id is kept whole.
        assert_eq!(
            exit_line("  ", "ab", "failed", "0 recorded", None),
            "agent - (ab) · failed · 0 recorded"
        );
    }

    #[test]
    fn the_audit_line_is_indented_two_spaces() {
        assert_eq!(
            audit_line("/home/me/.govrun/audit/937c7955.jsonl"),
            "  audit /home/me/.govrun/audit/937c7955.jsonl"
        );
        assert_eq!(
            audit_line(Path::new("/w/.govrun/audit/x.jsonl")),
            "  audit /w/.govrun/audit/x.jsonl"
        );
        assert!(audit_line(std::path::PathBuf::from("a")).starts_with("  audit "));
    }
}
