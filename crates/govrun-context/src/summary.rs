//! Structured summaries: what compaction folds old turns into.

use serde::{Deserialize, Serialize};

use crate::ledger::{Entry, EntryKind};

/// A decision and the reason for it. Summaries keep the why, not only the what.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Decision {
    pub what: String,
    pub why: String,
}

/// The rolling summary of compacted turns.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StructuredSummary {
    pub goal: String,
    pub done: Vec<String>,
    pub in_progress: Vec<String>,
    pub decisions: Vec<Decision>,
    pub files_touched: Vec<String>,
    pub open_items: Vec<String>,
    pub verified_commands: Vec<String>,
    /// Full outputs folded out of the context, as paths the model can
    /// `read` (spill files). Not re-grounded: read on demand.
    #[serde(default)]
    pub artifacts: Vec<String>,
}

/// Entries a summary section keeps; the oldest go first.
pub const SECTION_KEEP: usize = 20;
/// Characters one summary entry keeps (longer ones end in `...`).
pub const ITEM_CHARS: usize = 300;
/// Characters a summarizer keeps of the goal. Far above any cut of an
/// entry: the goal is the user's instruction and is never cut short to a
/// line like the history sections.
pub const GOAL_MAX_CHARS: usize = 2_000;

/// `text` cut to `max` characters, with `...` when it was cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut t: String = text.chars().take(max).collect();
    t.push_str("...");
    t
}

/// The newest [`SECTION_KEEP`] entries, each at most [`ITEM_CHARS`].
fn cap_section(items: &mut Vec<String>) {
    for item in items.iter_mut() {
        if item.chars().count() > ITEM_CHARS {
            *item = clip(item, ITEM_CHARS);
        }
    }
    let extra = items.len().saturating_sub(SECTION_KEEP);
    items.drain(..extra);
}

/// True when `new` is `old` cut short (a summarizer's truncated copy of
/// the goal, with or without a trailing `...`), compared word by word.
fn truncated_copy(new: &str, old: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = new
        .trim_end()
        .trim_end_matches("...")
        .trim_end_matches('\u{2026}')
        .trim_end();
    let (n, o) = (norm(cut), norm(old));
    !n.is_empty() && n.len() < o.len() && o.starts_with(&n)
}

fn append_dedup<T: PartialEq + Clone>(into: &mut Vec<T>, from: &[T]) {
    for item in from {
        if !into.contains(item) {
            into.push(item.clone());
        }
    }
}

fn section(out: &mut String, heading: &str, items: impl Iterator<Item = String>) {
    out.push_str("## ");
    out.push_str(heading);
    out.push('\n');
    let mut any = false;
    for item in items {
        any = true;
        out.push_str("- ");
        out.push_str(&item);
        out.push('\n');
    }
    if !any {
        out.push_str("- (none)\n");
    }
}

impl StructuredSummary {
    /// Fold a newer summary into this one (this one is the base).
    ///
    /// `goal` and `in_progress` describe the present, so the newest value
    /// replaces the old one (an empty value in `other` means "not restated"
    /// and keeps the base). `done`, `decisions`, `files_touched`,
    /// `open_items` and `verified_commands` are history: they append, with
    /// exact-text dedupe, and keep the newest [`SECTION_KEEP`] entries of
    /// at most [`ITEM_CHARS`] each, so repeated compactions stay bounded.
    /// A goal that is the current goal cut short never replaces it.
    pub fn merge(&mut self, other: StructuredSummary) {
        if !other.goal.trim().is_empty() && !truncated_copy(&other.goal, &self.goal) {
            self.goal = other.goal;
        }
        if !other.in_progress.is_empty() {
            self.in_progress = other.in_progress;
        }
        append_dedup(&mut self.done, &other.done);
        append_dedup(&mut self.decisions, &other.decisions);
        append_dedup(&mut self.files_touched, &other.files_touched);
        append_dedup(&mut self.open_items, &other.open_items);
        append_dedup(&mut self.verified_commands, &other.verified_commands);
        append_dedup(&mut self.artifacts, &other.artifacts);
        cap_section(&mut self.done);
        cap_section(&mut self.in_progress);
        cap_section(&mut self.files_touched);
        cap_section(&mut self.open_items);
        cap_section(&mut self.verified_commands);
        for d in self.decisions.iter_mut() {
            if d.what.chars().count() > ITEM_CHARS {
                d.what = clip(&d.what, ITEM_CHARS);
            }
            if d.why.chars().count() > ITEM_CHARS {
                d.why = clip(&d.why, ITEM_CHARS);
            }
        }
        let extra = self.decisions.len().saturating_sub(SECTION_KEEP);
        self.decisions.drain(..extra);
    }

    /// Trims the summary until it renders to at most `budget` tokens by
    /// `count`, so on a small window a full summary never crowds out the
    /// turns it summarizes: entries are cut to a length scaled to the
    /// budget, a goal over half the budget is cut to half, then the oldest
    /// entries of the longest section go, and last the goal is halved.
    pub fn fit_tokens(&mut self, budget: u32, count: impl Fn(&str) -> u32) {
        if count(&self.render()) <= budget {
            return;
        }
        // About three characters a token, on the safe side.
        let chars = budget as usize * 3;
        let item = (chars / 8).clamp(40, ITEM_CHARS);
        for list in self.lists_mut() {
            for x in list.iter_mut() {
                if x.chars().count() > item {
                    *x = clip(x, item);
                }
            }
        }
        for d in self.decisions.iter_mut() {
            d.what = clip(&d.what, item);
            d.why = clip(&d.why, item);
        }
        if count(&self.goal) > budget / 2 {
            self.goal = clip(&self.goal, chars / 2);
        }
        while count(&self.render()) > budget {
            let decisions = self.decisions.len();
            let longest = self
                .lists_mut()
                .into_iter()
                .max_by_key(|l| l.len())
                .filter(|l| !l.is_empty() && l.len() >= decisions);
            if let Some(list) = longest {
                list.remove(0);
                continue;
            }
            if !self.decisions.is_empty() {
                self.decisions.remove(0);
                continue;
            }
            let n = self.goal.chars().count();
            if n <= 40 {
                return;
            }
            self.goal = clip(&self.goal, n / 2);
        }
    }

    /// The string-list sections.
    fn lists_mut(&mut self) -> [&mut Vec<String>; 6] {
        [
            &mut self.done,
            &mut self.in_progress,
            &mut self.files_touched,
            &mut self.open_items,
            &mut self.verified_commands,
            &mut self.artifacts,
        ]
    }

    /// Render with fixed headings, in a fixed order, every heading always
    /// present, so the model always finds the same shape.
    pub fn render(&self) -> String {
        let mut out = String::from("# Summary of earlier turns\n");
        out.push_str("## Goal\n");
        if self.goal.trim().is_empty() {
            out.push_str("(none)\n");
        } else {
            out.push_str(self.goal.trim());
            out.push('\n');
        }
        section(&mut out, "Done", self.done.iter().cloned());
        section(&mut out, "In progress", self.in_progress.iter().cloned());
        section(
            &mut out,
            "Decisions",
            self.decisions
                .iter()
                .map(|d| format!("{} (why: {})", d.what, d.why)),
        );
        section(
            &mut out,
            "Files touched",
            self.files_touched.iter().cloned(),
        );
        section(&mut out, "Open items", self.open_items.iter().cloned());
        section(
            &mut out,
            "Verified commands",
            self.verified_commands.iter().cloned(),
        );
        if !self.artifacts.is_empty() {
            section(&mut out, "Spilled outputs", self.artifacts.iter().cloned());
        }
        out
    }

    /// Files to re-read after compaction: every path named in `in_progress`
    /// plus `files_touched`, in order, without duplicates.
    pub fn reground_files(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let named = self.in_progress.iter().flat_map(|s| paths_in(s));
        for f in named.chain(self.files_touched.iter().cloned()) {
            if !out.contains(&f) {
                out.push(f);
            }
        }
        out
    }
}

/// Path-like words in free text: a word with a `/`, or a `name.ext` word.
fn paths_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | '"' | '\'' | ',' | ';' | ':' | '(' | ')' | '[' | ']'
                )
            })
            .trim_end_matches('.')
        })
        .filter(|w| looks_like_path(w))
        .map(str::to_string)
        .collect()
}

/// Abbreviations that look like `name.ext` but are prose.
const NOT_PATHS: [&str; 6] = ["e.g", "i.e", "etc", "vs", "a.m", "p.m"];

fn looks_like_path(w: &str) -> bool {
    if w.is_empty() || w.contains("://") {
        return false;
    }
    if NOT_PATHS.iter().any(|a| w.eq_ignore_ascii_case(a)) {
        return false;
    }
    // A Windows drive prefix (`C:`) is the only place a colon may appear.
    let bytes = w.as_bytes();
    let has_drive = bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let body = if has_drive { &w[2..] } else { w };
    let ok_chars = body
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-'));
    if !ok_chars {
        return false;
    }
    if body.contains('/') || body.contains('\\') {
        return body.chars().any(char::is_alphanumeric);
    }
    match body.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && (1..=6).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

/// Folds entries into a structured summary.
pub trait Summarizer {
    fn summarize(
        &self,
        entries: &[&Entry],
        previous: Option<&StructuredSummary>,
    ) -> StructuredSummary;

    /// What the session may still spend, read when a summary is asked
    /// for: a summarizer that makes a priced call checks it first. The
    /// agent sets it; one that calls no model ignores it.
    fn set_budget_left(&self, _left: BudgetLeftFn) {}
}

/// Spend left in micro-dollars, read when called; `None` with no limit.
pub type BudgetLeftFn = std::sync::Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// Deterministic summarizer for tests: one `done` line per folded entry (its
/// first 40 characters), and each entry `source` as a touched file.
#[derive(Debug, Default, Clone)]
pub struct FakeSummarizer {
    pub goal: String,
    pub in_progress: Vec<String>,
}

impl Summarizer for FakeSummarizer {
    fn summarize(
        &self,
        entries: &[&Entry],
        _previous: Option<&StructuredSummary>,
    ) -> StructuredSummary {
        let mut s = StructuredSummary {
            goal: self.goal.clone(),
            in_progress: self.in_progress.clone(),
            ..Default::default()
        };
        for e in entries {
            if matches!(e.kind, EntryKind::Summary) {
                continue;
            }
            let line: String = e
                .text
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            append_dedup(&mut s.done, &[line]);
            if let Some(src) = &e.source {
                append_dedup(&mut s.files_touched, std::slice::from_ref(src));
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_appends_and_dedupes() {
        let mut a = StructuredSummary {
            goal: "old".into(),
            done: vec!["x".into(), "y".into()],
            decisions: vec![Decision {
                what: "d".into(),
                why: "w".into(),
            }],
            ..Default::default()
        };
        let b = StructuredSummary {
            goal: String::new(),
            done: vec!["y".into(), "z".into()],
            decisions: vec![
                Decision {
                    what: "d".into(),
                    why: "w".into(),
                },
                Decision {
                    what: "d".into(),
                    why: "other".into(),
                },
            ],
            ..Default::default()
        };
        a.merge(b);
        assert_eq!(a.goal, "old");
        assert_eq!(a.done, vec!["x", "y", "z"]);
        assert_eq!(a.decisions.len(), 2);
        a.merge(StructuredSummary {
            goal: "new".into(),
            ..Default::default()
        });
        assert_eq!(a.goal, "new");
    }

    #[test]
    fn render_has_fixed_headings() {
        let r = StructuredSummary::default().render();
        let heads: Vec<&str> = r.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(
            heads,
            vec![
                "## Goal",
                "## Done",
                "## In progress",
                "## Decisions",
                "## Files touched",
                "## Open items",
                "## Verified commands"
            ]
        );
        let s = StructuredSummary {
            decisions: vec![Decision {
                what: "use serde".into(),
                why: "already a dep".into(),
            }],
            ..Default::default()
        };
        assert!(s.render().contains("- use serde (why: already a dep)"));
    }

    #[test]
    fn reground_handles_windows_paths_and_prose() {
        let s = StructuredSummary {
            in_progress: vec![
                "fix C:\\repo\\src\\main.rs and crates\\x\\lib.rs, e.g. the parser (i.e. lexer)"
                    .into(),
            ],
            ..Default::default()
        };
        assert_eq!(
            s.reground_files(),
            vec!["C:\\repo\\src\\main.rs", "crates\\x\\lib.rs"]
        );
    }

    #[test]
    fn merge_takes_newest_goal_and_in_progress() {
        let mut base = StructuredSummary {
            goal: "g1".into(),
            in_progress: vec!["a".into()],
            done: vec!["d1".into()],
            ..Default::default()
        };
        base.merge(StructuredSummary {
            goal: "g2".into(),
            in_progress: vec!["b".into()],
            done: vec!["d1".into(), "d2".into()],
            ..Default::default()
        });
        assert_eq!(base.goal, "g2");
        assert_eq!(base.in_progress, vec!["b"]);
        assert_eq!(base.done, vec!["d1", "d2"]);
        base.merge(StructuredSummary::default());
        assert_eq!(base.goal, "g2");
        assert_eq!(base.in_progress, vec!["b"]);
    }

    #[test]
    fn reground_finds_paths() {
        let s = StructuredSummary {
            in_progress: vec![
                "editing `src/ledger.rs` and Cargo.toml, see https://x.y/z".into(),
                "version 1.2 bump".into(),
            ],
            files_touched: vec!["src/lib.rs".into(), "src/ledger.rs".into()],
            ..Default::default()
        };
        assert_eq!(
            s.reground_files(),
            vec!["src/ledger.rs", "Cargo.toml", "src/lib.rs"]
        );
    }
}
