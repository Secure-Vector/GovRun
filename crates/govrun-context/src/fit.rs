//! The hard guard: before every model call the request is fitted under
//! `window - reserve_output` by our estimate.
//!
//! Measures, in order, each applied only as far as needed:
//!
//! Steps 1 to 3 are one compaction plan (see `compact.rs`).
//!
//! 1. demote tool results the model has already seen (older than the
//!    current tool loop) to one-line stubs, oldest first;
//! 2. spill any single entry over [`SPILL_ENTRY_OVER`] tokens and leave a
//!    stub naming the spill path with the first [`STUB_HEAD_LINES`] lines;
//! 3. one structured compaction of the oldest half of the conversation
//!    turns (the existing compactor), never the last [`KEEP_LAST_TURNS`] turns
//!    or the first user message;
//! 4. drop whole old turns, oldest first, keeping the first user message,
//!    the last [`KEEP_LAST_TURNS`] turns, pinned entries and all of L0/L1;
//! 5. when L0 and L1 alone exceed the budget: empty the repository map,
//!    then cut the memory digest to its first [`DIGEST_KEEP_LINES`] lines,
//!    then give up with [`ContextError::WindowTooSmall`].

use std::collections::BTreeSet;

use super::compact::{CompactOpts, CompactResult};
use super::{Entry, EntryId, EntryKind, Layer, Ledger};
use crate::spill::SpillStore;
use crate::summary::Summarizer;

/// An entry above this many tokens is spilled by the guard.
pub const SPILL_ENTRY_OVER: u32 = 4_000;
/// Lines of a spilled entry kept in its stub.
pub const STUB_HEAD_LINES: usize = 20;
/// The most recent turns the guard never folds or drops.
pub const KEEP_LAST_TURNS: u32 = 4;
/// Lines of the memory digest kept when L0/L1 alone do not fit.
pub const DIGEST_KEEP_LINES: usize = 40;
/// Output tokens reserved for the reply, at most.
pub const RESERVE_OUTPUT_MAX: u32 = 16_000;
/// Weight of each new observation in the estimate ratio.
pub const ESTIMATE_ALPHA: f64 = 0.3;

/// Tokens kept free for the reply: the model's maximum output, capped at
/// [`RESERVE_OUTPUT_MAX`]; the cap when the maximum is unknown (0).
pub fn reserve_output(model_max_output: u32) -> u32 {
    if model_max_output == 0 {
        RESERVE_OUTPUT_MAX
    } else {
        model_max_output.min(RESERVE_OUTPUT_MAX)
    }
}

/// [`reserve_output`], and never more than a quarter of a small window
/// (an 8k model would otherwise have no room left for the request).
pub fn reserve_for(window: u32, model_max_output: u32) -> u32 {
    reserve_output(model_max_output).min(window / 4)
}

/// `max_tokens` for a request of `request` tokens: never more than fits
/// in the window, never more than the model's maximum output (0 means
/// unknown, so only the window bounds it).
pub fn output_budget(window: u32, request: u32, model_max_output: u32) -> u32 {
    let room = window.saturating_sub(request);
    if model_max_output == 0 {
        room
    } else {
        room.min(model_max_output)
    }
}

/// The request cannot be made to fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextError {
    /// L0 and L1 (brief, guides, tool schemas) plus the reply reserve
    /// need `needed` tokens, more than the window.
    WindowTooSmall { needed: u32, window: u32 },
    /// Everything that may be shed was shed and the current turns still
    /// need `needed` tokens.
    TurnTooLarge { needed: u32, window: u32 },
    /// A compaction plan was applied after the ledger changed; plan again.
    StalePlan,
}

impl std::fmt::Display for ContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContextError::WindowTooSmall { needed, window } => write!(
                f,
                "this model's window ({}) is too small for the brief and guides ({}) · pick a larger model with /model",
                k(*window),
                k(*needed)
            ),
            ContextError::TurnTooLarge { needed, window } => write!(
                f,
                "this turn ({}) no longer fits this model's window ({}) · pick a larger model with /model",
                k(*needed),
                k(*window)
            ),
            ContextError::StalePlan => write!(
                f,
                "the context changed since the plan was made · plan again"
            ),
        }
    }
}

impl std::error::Error for ContextError {}

/// One measure the guard took. Every one becomes a transcript note and a
/// `ContextUsage` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FitAction {
    /// Steps (a) to (c), applied as one compaction plan.
    Compacted(CompactResult),
    Dropped {
        turns: Vec<u32>,
        before: u32,
        after: u32,
    },
    TrimmedRepoMap {
        before: u32,
        after: u32,
    },
    TrimmedDigest {
        before: u32,
        after: u32,
    },
}

/// `82k`, or the plain number under a thousand.
pub(super) fn k(tokens: u32) -> String {
    govrun_core::tokens_text(u64::from(tokens))
}

/// `3–7, 9`: runs of consecutive turn numbers.
pub(super) fn ranges(turns: &[u32]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < turns.len() {
        let start = turns[i];
        let mut end = start;
        while i + 1 < turns.len() && turns[i + 1] == end + 1 {
            i += 1;
            end = turns[i];
        }
        out.push(if start == end {
            start.to_string()
        } else {
            format!("{start}–{end}")
        });
        i += 1;
    }
    out.join(", ")
}

impl FitAction {
    /// The transcript note, `context: compacted 4 calls · 38k → 21k`.
    pub fn note(&self) -> String {
        let (what, before, after) = match self {
            FitAction::Compacted(r) => return r.note(true),
            FitAction::Dropped {
                turns,
                before,
                after,
            } => (
                format!(
                    "dropped {} {} (oldest)",
                    if turns.len() == 1 { "turn" } else { "turns" },
                    ranges(turns)
                ),
                before,
                after,
            ),
            FitAction::TrimmedRepoMap { before, after } => {
                ("trimmed the repository map".to_string(), before, after)
            }
            FitAction::TrimmedDigest { before, after } => (
                format!("cut the memory digest to {DIGEST_KEEP_LINES} lines"),
                before,
                after,
            ),
        };
        format!("context: {what} · {} → {}", k(*before), k(*after))
    }
}

/// What one fit did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FitReport {
    /// Request estimate before and after.
    pub before: u32,
    pub after: u32,
    /// `window - reserve_output`.
    pub limit: u32,
    pub actions: Vec<FitAction>,
    /// Set when the request could not be made to fit.
    pub error: Option<ContextError>,
}

impl FitReport {
    pub fn fits(&self) -> bool {
        self.error.is_none()
    }
}

/// One measure of the guard, in order.
type Step = fn(&mut Ledger, u32) -> Vec<FitAction>;

impl Ledger {
    /// The hard guard. Makes the request estimate (entries plus overhead)
    /// at most `window - reserve_output`; see the module docs for the
    /// order of measures. The actions taken are in the report even when it
    /// fails.
    pub fn fit_with(
        &mut self,
        window: u32,
        reserve_output: u32,
        summarizer: &dyn Summarizer,
        spill: &dyn SpillStore,
    ) -> FitReport {
        let limit = window.saturating_sub(reserve_output);
        let before = self.request_tokens();
        let mut report = FitReport {
            before,
            after: before,
            limit,
            actions: Vec::new(),
            error: None,
        };
        // (a) to (c): one compaction plan, only as far as needed.
        let plan = self.plan_compaction(&CompactOpts {
            target_tokens: Some(limit),
            oldest_half: true,
            auto: true,
            ..CompactOpts::default()
        });
        if !plan.is_empty()
            && let Ok(r) = self.apply_plan_with(&plan, summarizer, spill)
        {
            report.actions.push(FitAction::Compacted(r));
        }
        let steps: [Step; 2] = [
            |l, lim| l.fit_drop(lim).into_iter().collect(),
            |l, lim| l.fit_floor(lim),
        ];
        for step in steps {
            if self.request_tokens() <= limit {
                break;
            }
            report.actions.extend(step(self, limit));
        }
        report.after = self.request_tokens();
        if report.after > limit {
            let floor = self.floor_tokens();
            report.error = Some(if floor > limit {
                ContextError::WindowTooSmall {
                    needed: floor.saturating_add(reserve_output),
                    window,
                }
            } else {
                ContextError::TurnTooLarge {
                    needed: report.after.saturating_add(reserve_output),
                    window,
                }
            });
        }
        report
    }

    /// [`Ledger::fit_with`] as a `Result`.
    pub fn fit(
        &mut self,
        window: u32,
        reserve_output: u32,
        summarizer: &dyn Summarizer,
        spill: &dyn SpillStore,
    ) -> Result<FitReport, ContextError> {
        let r = self.fit_with(window, reserve_output, summarizer, spill);
        match r.error.clone() {
            Some(e) => Err(e),
            None => Ok(r),
        }
    }

    /// L0 and L1 plus the overhead: what no measure short of trimming L1
    /// can shed.
    fn floor_tokens(&self) -> u32 {
        self.entries
            .iter()
            .filter(|e| matches!(e.layer, Layer::StablePrefix | Layer::MemoryDigest))
            .map(|e| e.tokens)
            .sum::<u32>()
            .saturating_add(self.overhead)
    }

    /// The first user message of the session.
    pub(super) fn first_user_message(&self) -> Option<EntryId> {
        self.entries
            .iter()
            .find(|e| e.kind == EntryKind::UserTurn)
            .map(|e| e.id)
    }

    /// Turns before this one are old enough to fold or drop.
    fn keep_cutoff(&self) -> u32 {
        (self.turn + 1).saturating_sub(KEEP_LAST_TURNS)
    }

    /// Distinct turns of unpinned L3/L4 entries, ascending.
    pub(super) fn conversation_turns(&self) -> Vec<u32> {
        self.entries
            .iter()
            .filter(|e| {
                !e.pinned && matches!(e.layer, Layer::RecentWindow | Layer::LiveToolResults)
            })
            .map(|e| e.turn)
            .collect::<BTreeSet<u32>>()
            .into_iter()
            .collect()
    }

    /// (d) Drop old turns entirely, oldest first.
    fn fit_drop(&mut self, limit: u32) -> Option<FitAction> {
        let before = self.request_tokens();
        let keep = self.first_user_message();
        let cutoff = self.keep_cutoff();
        let mut dropped: Vec<u32> = Vec::new();
        for turn in self.conversation_turns() {
            if self.request_tokens() <= limit || turn >= cutoff {
                break;
            }
            let droppable = |e: &Entry| {
                e.turn == turn
                    && !e.pinned
                    && Some(e.id) != keep
                    && matches!(e.layer, Layer::RecentWindow | Layer::LiveToolResults)
            };
            if !self.entries.iter().any(droppable) {
                continue;
            }
            self.entries.retain(|e| !droppable(e));
            dropped.push(turn);
        }
        if dropped.is_empty() {
            return None;
        }
        self.dropped = self
            .dropped
            .saturating_add(u32::try_from(dropped.len()).unwrap_or(u32::MAX));
        Some(FitAction::Dropped {
            turns: dropped,
            before,
            after: self.request_tokens(),
        })
    }

    /// (e) Only when L0/L1 alone exceed the budget: empty the repository
    /// map, then cut the memory digest.
    fn fit_floor(&mut self, limit: u32) -> Vec<FitAction> {
        let mut out = Vec::new();
        if self.floor_tokens() <= limit {
            return out;
        }
        let before = self.request_tokens();
        let mut hit = false;
        for e in &mut self.entries {
            if e.kind == EntryKind::RepoMap && e.tokens > 0 {
                e.text.clear();
                e.tokens = 0;
                hit = true;
            }
        }
        if hit {
            out.push(FitAction::TrimmedRepoMap {
                before,
                after: self.request_tokens(),
            });
        }
        if self.floor_tokens() <= limit {
            return out;
        }
        let before = self.request_tokens();
        let mut hit = false;
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            if e.kind != EntryKind::MemoryDigest || e.text.lines().count() <= DIGEST_KEEP_LINES {
                continue;
            }
            let text: String = e
                .text
                .lines()
                .take(DIGEST_KEEP_LINES)
                .collect::<Vec<_>>()
                .join("\n");
            let tokens = self.count(&text);
            let e = &mut self.entries[i];
            e.text = text;
            e.tokens = tokens;
            hit = true;
        }
        if hit {
            out.push(FitAction::TrimmedDigest {
                before,
                after: self.request_tokens(),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_collapse_runs() {
        assert_eq!(ranges(&[3, 4, 5, 6, 7]), "3–7");
        assert_eq!(ranges(&[2]), "2");
        assert_eq!(ranges(&[1, 2, 5, 7, 8]), "1–2, 5, 7–8");
    }

    #[test]
    fn notes_read_as_the_transcript_rows() {
        let d = FitAction::Dropped {
            turns: vec![3, 4, 5, 6, 7],
            before: 61_000,
            after: 44_000,
        };
        assert_eq!(d.note(), "context: dropped turns 3–7 (oldest) · 61k → 44k");
        let c = FitAction::Compacted(CompactResult {
            before: 38_000,
            after: 21_000,
            stubs: 4,
            spilled: 0,
            folded: Some(1..=5),
            focused: None,
            ..CompactResult::default()
        });
        assert_eq!(
            c.note(),
            "auto · context: compacted · 38k → 21k · 4 stubs · turns 1–5 folded"
        );
        let e = ContextError::WindowTooSmall {
            needed: 12_000,
            window: 8_000,
        };
        assert_eq!(
            e.to_string(),
            "this model's window (8k) is too small for the brief and guides (12k) · pick a larger model with /model"
        );
    }

    #[test]
    fn output_budget_never_exceeds_the_window() {
        assert_eq!(output_budget(20_000, 15_000, 128_000), 5_000);
        assert_eq!(output_budget(20_000, 15_000, 4_000), 4_000);
        assert_eq!(output_budget(20_000, 25_000, 4_000), 0);
        assert_eq!(output_budget(20_000, 15_000, 0), 5_000);
        assert_eq!(reserve_output(128_000), 16_000);
        assert_eq!(reserve_output(8_192), 8_192);
        assert_eq!(reserve_output(0), 16_000);
        assert_eq!(reserve_for(200_000, 128_000), 16_000);
        assert_eq!(reserve_for(32_000, 128_000), 8_000);
    }
}
