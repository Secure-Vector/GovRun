//! Compaction as a plan: what would be done, how much each step saves, and
//! the same plan applied. `/compact` shows the plan and applies it, a dry
//! run only shows it, and the automatic paths (soft cap, hard guard) apply
//! a plan too, so every compaction reads the same way.
//!
//! Steps, in order, each only as far as a target needs (all the way when
//! there is no target):
//!
//! 1. demote tool results the model has seen to one-line stubs;
//! 2. spill entries over [`SPILL_ENTRY_OVER`] tokens, leaving a stub with
//!    the spill path and the first lines;
//! 3. fold old turns into the structured summary, never the first user
//!    message, the recent turns, pinned entries or L0/L1.

use std::collections::{HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::ops::{Range, RangeInclusive};

use super::fit::{KEEP_LAST_TURNS, SPILL_ENTRY_OVER, STUB_HEAD_LINES, k, ranges};
use super::{Entry, EntryId, EntryKind, Layer, Ledger, SPILL_DIR, Stamp};
use crate::spill::{SpillHandle, SpillStore, spill_key};
use crate::summary::{StructuredSummary, Summarizer};
use crate::tokens::TokenCounter;

/// Bounds of the soft cap a session can set (`/compact auto <pct>`).
pub const SOFT_CAP_MIN: u8 = 10;
pub const SOFT_CAP_MAX: u8 = 95;
/// Under this share of the window a manual compaction has nothing to do.
const NOTHING_UNDER_PCT: u64 = 10;
/// Characters of a spilled entry kept in its stub, at most.
const STUB_HEAD_CHARS: usize = 2_000;
/// Characters of folded text handed to a focused summary, at most.
const FOLD_TEXT_MAX: usize = 60_000;

/// What to plan for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactOpts {
    /// Fold into a summary focused on this topic (a model call).
    pub focus: Option<String>,
    /// Stop once the request is at most this share of the window.
    pub target_pct: Option<u8>,
    /// Stop once the request is at most this many tokens; wins over
    /// `target_pct` (the hard guard passes `window - reserve`).
    pub target_tokens: Option<u32>,
    /// Fold only the oldest half of the turns (the hard guard).
    pub oldest_half: bool,
    /// An automatic run: no "nothing to compact under 10%" rule, and the
    /// note carries `auto ·`.
    pub auto: bool,
    /// Fold the first user message too when it is old (the soft cap's
    /// rule since before plans); by default it is kept verbatim.
    pub fold_first_message: bool,
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactStepKind {
    /// Seen tool results older than `older_than_turn` become stubs.
    Demote { count: usize, older_than_turn: u32 },
    /// Entries over the spill threshold go to `.govrun/spill`.
    Spill { count: usize, names: Vec<String> },
    /// Turns fold into the summary. `input_tokens` is what a focused
    /// summary would read; the caller prices it into
    /// `estimated_cost_micro_usd` (0 for the structured fold).
    Fold {
        turns: RangeInclusive<u32>,
        focused: Option<String>,
        estimated_cost_micro_usd: u64,
        input_tokens: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactStep {
    pub kind: CompactStepKind,
    /// Tokens this step saves, by our estimate.
    pub saving: u32,
}

impl CompactStep {
    /// `demote 6 tool results older than turn 5 to stubs`
    pub fn label(&self) -> String {
        match &self.kind {
            CompactStepKind::Demote {
                count,
                older_than_turn,
            } => format!(
                "demote {count} tool {} older than turn {older_than_turn} to stubs",
                if *count == 1 { "result" } else { "results" }
            ),
            CompactStepKind::Spill { count, names } => format!(
                "spill {count} {} over {}k to {SPILL_DIR} ({})",
                if *count == 1 { "result" } else { "results" },
                SPILL_ENTRY_OVER / 1_000,
                names.join(", ")
            ),
            CompactStepKind::Fold {
                turns,
                focused: None,
                ..
            } => format!(
                "fold {} into one summary (structured, offline)",
                turn_words(turns)
            ),
            CompactStepKind::Fold {
                turns,
                focused: Some(topic),
                estimated_cost_micro_usd,
                ..
            } => format!(
                "fold {} into a summary focused on \"{topic}\" (model call, ≈ ${:.2})",
                turn_words(turns),
                *estimated_cost_micro_usd as f64 / 1_000_000.0
            ),
        }
    }
}

fn turn_words(turns: &RangeInclusive<u32>) -> String {
    if turns.start() == turns.end() {
        format!("turn {}", turns.start())
    } else {
        format!("turns {}–{}", turns.start(), turns.end())
    }
}

/// A compaction worked out but not done. Deterministic; applying it
/// after the ledger changed is refused ([`ContextError::StalePlan`]).
///
/// [`ContextError::StalePlan`]: super::ContextError::StalePlan
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactPlan {
    /// Request estimate now and after every step.
    pub before: u32,
    pub after: u32,
    pub window: u32,
    pub steps: Vec<CompactStep>,
    /// What is never touched, for the card's `keeps` line.
    pub keeps: Vec<String>,
    fingerprint: u64,
    demote: Vec<EntryId>,
    spill: Vec<EntryId>,
    /// (cutoff turn, entry kept)
    fold: Option<(u32, Option<EntryId>)>,
    fold_ids: Vec<EntryId>,
    focus: Option<String>,
    auto: bool,
}

impl CompactPlan {
    /// Nothing can be saved.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn saving(&self) -> u32 {
        self.before.saturating_sub(self.after)
    }

    /// `nothing to compact · 12k of 200k`
    pub fn nothing_line(&self) -> String {
        format!(
            "nothing to compact · {} of {}",
            k(self.before),
            k(self.window)
        )
    }

    /// Mutable access to the steps, so a caller can price a focused fold.
    pub fn steps_mut(&mut self) -> &mut [CompactStep] {
        &mut self.steps
    }
}

/// What applying a plan did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompactResult {
    pub before: u32,
    pub after: u32,
    pub stubs: usize,
    pub spilled: usize,
    pub folded: Option<RangeInclusive<u32>>,
    pub focused: Option<String>,
    /// The fold's cutoff turn (entries of earlier turns were old), when
    /// the plan folded; the session log keeps it so a resume folds the
    /// same entries ([`Ledger::compact_with`]).
    pub cutoff: Option<u32>,
    /// The fold kept the first user message verbatim.
    pub kept_first: bool,
}

impl CompactResult {
    /// `auto · context: compacted · 84k → 31k · 6 stubs · 2 spilled ·
    /// turns 1–6 folded` (without `auto ·` for a manual run).
    pub fn note(&self, auto: bool) -> String {
        let mut parts = vec![format!(
            "{}context: compacted · {} → {}",
            if auto { "auto · " } else { "" },
            k(self.before),
            k(self.after)
        )];
        if self.stubs > 0 {
            parts.push(format!(
                "{} {}",
                self.stubs,
                if self.stubs == 1 { "stub" } else { "stubs" }
            ));
        }
        if self.spilled > 0 {
            parts.push(format!("{} spilled", self.spilled));
        }
        if let Some(t) = &self.folded {
            let list: Vec<u32> = t.clone().collect();
            parts.push(format!(
                "{} {} folded",
                if list.len() == 1 { "turn" } else { "turns" },
                ranges(&list)
            ));
        }
        if let Some(topic) = &self.focused {
            parts.push(format!("focused on \"{topic}\""));
        }
        parts.join(" · ")
    }

    /// `applied · 84k → 31k`, the start of the card's last line.
    pub fn receipt(&self) -> String {
        format!("applied · {} → {}", k(self.before), k(self.after))
    }
}

/// A structured summary made without a model: the first folded user
/// message is the goal (kept from the previous summary when there is
/// none), every folded message or call one `done` line, every entry
/// source a touched file. Deterministic, so a plan can predict it.
#[derive(Debug, Default, Clone, Copy)]
pub struct OfflineSummarizer;

fn flat(text: &str, max: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let joined = words.join(" ");
    if joined.chars().count() > max {
        let mut t: String = joined.chars().take(max).collect();
        t.push_str("...");
        t
    } else {
        joined
    }
}

impl Summarizer for OfflineSummarizer {
    fn summarize(
        &self,
        entries: &[&Entry],
        previous: Option<&StructuredSummary>,
    ) -> StructuredSummary {
        let mut s = StructuredSummary::default();
        for e in entries {
            let line = flat(&e.text, 100);
            match &e.kind {
                // The goal is the instruction itself, not a one-line cut.
                EntryKind::UserTurn if s.goal.is_empty() => {
                    s.goal = flat(&e.text, crate::summary::GOAL_MAX_CHARS)
                }
                EntryKind::UserTurn => s.done.push(format!("asked: {line}")),
                EntryKind::AssistantTurn if !line.is_empty() => {
                    s.done.push(format!("answered: {line}"))
                }
                EntryKind::ToolCall { tool, .. } => s.done.push(format!("{tool}: {line}")),
                _ => {}
            }
            if let Some(src) = &e.source
                && !s.files_touched.contains(src)
            {
                s.files_touched.push(src.clone());
            }
        }
        if s.goal.is_empty()
            && let Some(p) = previous
        {
            s.goal = p.goal.clone();
        }
        s
    }
}

/// A summary written elsewhere (a focused model summary).
struct Written(String);

impl Summarizer for Written {
    fn summarize(&self, _: &[&Entry], _: Option<&StructuredSummary>) -> StructuredSummary {
        StructuredSummary {
            done: vec![self.0.clone()],
            ..StructuredSummary::default()
        }
    }
}

/// Answers with the handle every store gives, keeping nothing: a plan
/// needs the handles, not the writes.
struct KeysOnly;

impl SpillStore for KeysOnly {
    fn put(&self, _call_id: &str, content: &str) -> SpillHandle {
        SpillHandle {
            key: spill_key(content),
            bytes: content.len() as u64,
        }
    }
    fn get(&self, _h: &SpillHandle, _r: Option<Range<usize>>) -> Option<String> {
        None
    }
}

/// First `STUB_HEAD_LINES` lines, bounded in characters.
fn head(text: &str) -> String {
    let joined = text
        .lines()
        .take(STUB_HEAD_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if joined.chars().count() > STUB_HEAD_CHARS {
        let mut t: String = joined.chars().take(STUB_HEAD_CHARS).collect();
        t.push_str("...");
        t
    } else {
        joined
    }
}

impl Ledger {
    /// A copy to try a plan on; nothing it does reaches this ledger.
    fn scratch(&self) -> Ledger {
        Ledger {
            budget: self.budget,
            counter: self.counter.clone(),
            entries: self.entries.clone(),
            next_id: self.next_id,
            turn: self.turn,
            summary: self.summary.clone(),
            spills: self.spills.clone(),
            last_compaction: std::sync::Mutex::new(Stamp::Never),
            overhead: self.overhead,
            dropped: self.dropped,
            redactor: self.redactor.clone(),
            notes: self.notes,
            spill_folder: self.spill_folder.clone(),
        }
    }

    /// Changes whenever anything a plan depends on changes.
    fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.turn.hash(&mut h);
        self.next_id.hash(&mut h);
        for e in &self.entries {
            (e.id, e.layer, e.tokens, e.turn, e.pinned, e.consumed).hash(&mut h);
        }
        self.summary.is_some().hash(&mut h);
        h.finish()
    }

    /// The session's soft cap (percent of the window where automatic
    /// compaction starts), bounded to 10..=95. Returns the previous value,
    /// or `None` (and changes nothing) when `pct` is out of bounds.
    pub fn set_soft_cap(&mut self, pct: u8) -> Option<u8> {
        if !(SOFT_CAP_MIN..=SOFT_CAP_MAX).contains(&pct) {
            return None;
        }
        let was = self.budget.soft_cap_pct;
        self.budget.soft_cap_pct = pct;
        Some(was)
    }

    fn index_of(&self, id: EntryId) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    /// Seen tool results, oldest first.
    fn demotable(&self) -> Vec<EntryId> {
        self.entries
            .iter()
            .filter(|e| {
                e.layer == Layer::LiveToolResults
                    && !e.pinned
                    && e.consumed
                    && matches!(e.kind, EntryKind::ToolResult { .. })
            })
            .map(|e| e.id)
            .collect()
    }

    fn demote_id(&mut self, id: EntryId, spill: &dyn SpillStore) -> bool {
        let Some(i) = self.index_of(id) else {
            return false;
        };
        let (tool, call_id) = match &self.entries[i].kind {
            EntryKind::ToolResult { tool, call_id } => (tool.clone(), call_id.clone()),
            _ => return false,
        };
        self.demote_at(i, tool, call_id, spill);
        true
    }

    fn spillable(e: &Entry) -> bool {
        e.tokens > SPILL_ENTRY_OVER
            && !e.pinned
            && !matches!(
                e.layer,
                Layer::StablePrefix | Layer::MemoryDigest | Layer::RollingSummary
            )
            && !matches!(e.kind, EntryKind::Stub { .. })
    }

    /// How a spilled entry is named on the card: the command, or the tool
    /// and its path, or what the entry is.
    fn spill_name(&self, e: &Entry) -> String {
        match &e.kind {
            EntryKind::ToolResult { tool, call_id } => {
                let input = self
                    .entries
                    .iter()
                    .find(|c| {
                        matches!(&c.kind, EntryKind::ToolCall { call_id: x, .. } if x == call_id)
                    })
                    .and_then(|c| serde_json::from_str::<serde_json::Value>(&c.text).ok());
                let field = |k: &str| {
                    input
                        .as_ref()
                        .and_then(|v| v.get(k))
                        .and_then(|v| v.as_str())
                        .map(|s| flat(s, 40))
                };
                match (field("command"), field("path")) {
                    (Some(c), _) => c,
                    (None, Some(p)) => format!("{tool} {p}"),
                    (None, None) => tool.clone(),
                }
            }
            EntryKind::UserTurn => "a message".to_string(),
            EntryKind::AssistantTurn => "a reply".to_string(),
            EntryKind::ToolCall { tool, .. } => format!("{tool} input"),
            _ => "an entry".to_string(),
        }
    }

    /// What a result's stub names: the call's command or path, else `-`.
    fn stub_target(&self, call_id: &str) -> String {
        self.entries
            .iter()
            .find(|c| matches!(&c.kind, EntryKind::ToolCall { call_id: x, .. } if x == call_id))
            .and_then(|c| serde_json::from_str::<serde_json::Value>(&c.text).ok())
            .and_then(|v| {
                ["command", "path", "pattern"]
                    .iter()
                    .find_map(|k| v.get(*k).and_then(|x| x.as_str()).map(|s| flat(s, 80)))
            })
            .unwrap_or_else(|| "-".to_string())
    }

    /// Spill the entry to the store and leave a stub with its path and
    /// first lines. A tool result becomes a `Stub`; a call keeps valid
    /// JSON input; anything else keeps its kind.
    fn spill_id(&mut self, id: EntryId, spill: &dyn SpillStore) -> bool {
        let Some(i) = self.index_of(id) else {
            return false;
        };
        let e = &self.entries[i];
        if !Self::spillable(e) {
            return false;
        }
        let key = match &e.kind {
            EntryKind::ToolResult { call_id, .. } => call_id.clone(),
            _ => format!("entry-{}", e.id.0),
        };
        // Messages and call inputs never went through the tool redactor.
        let clean = self.redacted(&e.text);
        let handle = spill.put(&key, &clean);
        let path = self.spill_path(&handle.key);
        let top = head(&clean);
        let (kind, text) = match &e.kind {
            EntryKind::ToolResult { tool, call_id } => (
                EntryKind::Stub {
                    call_id: call_id.clone(),
                    handle: handle.clone(),
                    bytes: handle.bytes,
                },
                // The byte-stable TOON stub, then the first lines.
                format!(
                    "{}\n{top}\n",
                    govrun_toon::stub(tool, &self.stub_target(call_id), e.tokens, Some(&path))
                ),
            ),
            EntryKind::ToolCall { .. } => (
                e.kind.clone(),
                serde_json::json!({ "spilled": path, "bytes": handle.bytes, "head": top })
                    .to_string(),
            ),
            other => (
                other.clone(),
                format!(
                    "[{} bytes spilled to {path} · read it for the rest; first {STUB_HEAD_LINES} lines:]\n{top}",
                    handle.bytes
                ),
            ),
        };
        let tokens = self.counter.count(&text);
        self.spills.insert(key, handle);
        let e = &mut self.entries[i];
        e.kind = kind;
        e.text = text;
        e.tokens = tokens;
        e.images.clear();
        true
    }

    /// Turns before the returned one may fold.
    fn fold_cutoff(&self, oldest_half: bool) -> u32 {
        if !oldest_half {
            return (self.turn + 1).saturating_sub(u32::from(self.budget.recent_turns));
        }
        let turns = self.conversation_turns();
        if turns.is_empty() {
            return 0;
        }
        let half = turns.len().div_ceil(2);
        (turns[half - 1] + 1).min((self.turn + 1).saturating_sub(KEEP_LAST_TURNS))
    }

    /// Ids and turns of the L3/L4 entries.
    fn conversation_ids(&self) -> Vec<(EntryId, u32, u32)> {
        self.entries
            .iter()
            .filter(|e| matches!(e.layer, Layer::RecentWindow | Layer::LiveToolResults))
            .map(|e| (e.id, e.turn, e.tokens))
            .collect()
    }

    /// True when the first user message may stay verbatim through an
    /// automatic compaction: it takes at most a quarter of the window. A
    /// larger one would crowd out the rest, so it folds into the goal.
    pub fn first_message_pinnable(&self) -> bool {
        self.first_user_message()
            .and_then(|id| self.get(id))
            .is_none_or(|e| u64::from(e.tokens) * 4 <= u64::from(self.budget.window))
    }

    /// The cutoff [`Ledger::compact`] folds before: turns older than the
    /// recent window.
    pub fn recent_cutoff(&self) -> u32 {
        self.fold_cutoff(false)
    }

    /// [`Ledger::compact`] folding turns before `cutoff` (the recent-turns
    /// cutoff when `None`); with `keep_first` the first user message stays
    /// verbatim, as a `/compact` plan keeps it.
    pub fn compact_with(
        &mut self,
        summarizer: &dyn Summarizer,
        cutoff: Option<u32>,
        keep_first: bool,
    ) -> super::CompactionReport {
        let cutoff = cutoff.unwrap_or_else(|| self.fold_cutoff(false));
        let keep = if keep_first {
            self.first_user_message()
        } else {
            None
        };
        self.compact_before(summarizer, cutoff, keep)
    }

    /// Replays a logged fold (a resume): the same entries fold as
    /// [`Ledger::compact_with`] would, and the summary becomes `summary`
    /// exactly, as the log recorded it after the live fold.
    pub fn restore_compaction(
        &mut self,
        summary: StructuredSummary,
        cutoff: Option<u32>,
        keep_first: bool,
    ) -> super::CompactionReport {
        struct Logged(StructuredSummary);
        impl Summarizer for Logged {
            fn summarize(&self, _: &[&Entry], _: Option<&StructuredSummary>) -> StructuredSummary {
                self.0.clone()
            }
        }
        let previous = self.summary.take();
        let r = self.compact_with(&Logged(summary), cutoff, keep_first);
        if r.folded == 0 {
            self.summary = previous;
        }
        r
    }

    /// Fold turns before `cutoff`; returns the folded ids and their turns.
    fn fold(
        &mut self,
        summarizer: &dyn Summarizer,
        cutoff: u32,
        keep: Option<EntryId>,
    ) -> Vec<(EntryId, u32, u32)> {
        let before = self.conversation_ids();
        let r = self.compact_before(summarizer, cutoff, keep);
        if r.folded == 0 {
            return Vec::new();
        }
        let after: HashSet<EntryId> = self.conversation_ids().iter().map(|x| x.0).collect();
        before
            .into_iter()
            .filter(|(id, _, _)| !after.contains(id))
            .collect()
    }

    /// Work out a compaction without doing it. `after` is exact for the
    /// structured offline fold ([`Ledger::apply_plan`] with no summary).
    pub fn plan_compaction(&self, opts: &CompactOpts) -> CompactPlan {
        let window = self.budget.window;
        let before = self.request_tokens();
        let keep = if opts.fold_first_message {
            None
        } else {
            self.first_user_message()
        };
        let recent = if opts.oldest_half {
            KEEP_LAST_TURNS
        } else {
            u32::from(self.budget.recent_turns)
        };
        let mut plan = CompactPlan {
            before,
            after: before,
            window,
            steps: Vec::new(),
            keeps: [
                (!opts.fold_first_message).then(|| "your first message".to_string()),
                Some(format!(
                    "the last {recent} {}",
                    if recent == 1 { "turn" } else { "turns" }
                )),
                Some("guides".to_string()),
                Some("memory".to_string()),
                Some("brief".to_string()),
                (self.notes > 0).then(|| format!("notes {}", self.notes)),
            ]
            .into_iter()
            .flatten()
            .collect(),
            fingerprint: self.fingerprint(),
            demote: Vec::new(),
            spill: Vec::new(),
            fold: None,
            fold_ids: Vec::new(),
            focus: opts.focus.clone(),
            auto: opts.auto,
        };
        let target = opts.target_tokens.or(opts
            .target_pct
            .map(|p| (u64::from(window) * u64::from(p) / 100) as u32));
        if !opts.auto
            && target.is_none()
            && u64::from(before) * 100 < u64::from(window) * NOTHING_UNDER_PCT
        {
            return plan;
        }
        let reached = |l: &Ledger| target.is_some_and(|t| l.request_tokens() <= t);
        if reached(self) {
            return plan;
        }
        let mut s = self.scratch();

        // 1 demote
        let at = s.request_tokens();
        let mut newest = 0;
        for id in s.demotable() {
            if reached(&s) {
                break;
            }
            let turn = s.index_of(id).map(|i| s.entries[i].turn).unwrap_or(0);
            if s.demote_id(id, &KeysOnly) {
                plan.demote.push(id);
                newest = newest.max(turn);
            }
        }
        if !plan.demote.is_empty() {
            plan.steps.push(CompactStep {
                kind: CompactStepKind::Demote {
                    count: plan.demote.len(),
                    older_than_turn: newest + 1,
                },
                saving: at.saturating_sub(s.request_tokens()),
            });
        }

        // 2 spill
        let at = s.request_tokens();
        let mut names = Vec::new();
        let ids: Vec<EntryId> = s
            .entries
            .iter()
            .filter(|e| Self::spillable(e))
            .map(|e| e.id)
            .collect();
        for id in ids {
            if reached(&s) {
                break;
            }
            let name = s.index_of(id).map(|i| s.spill_name(&s.entries[i]));
            if s.spill_id(id, &KeysOnly) {
                plan.spill.push(id);
                names.extend(name);
            }
        }
        if !plan.spill.is_empty() {
            plan.steps.push(CompactStep {
                kind: CompactStepKind::Spill {
                    count: plan.spill.len(),
                    names,
                },
                saving: at.saturating_sub(s.request_tokens()),
            });
        }

        // 3 fold
        if !reached(&s) {
            let cutoff = s.fold_cutoff(opts.oldest_half);
            if cutoff > 0 {
                let at = s.request_tokens();
                let folded = s.fold(&OfflineSummarizer, cutoff, keep);
                if !folded.is_empty() {
                    let lo = folded.iter().map(|x| x.1).min().unwrap_or(0);
                    let hi = folded.iter().map(|x| x.1).max().unwrap_or(0);
                    plan.fold = Some((cutoff, keep));
                    plan.fold_ids = folded.iter().map(|x| x.0).collect();
                    plan.steps.push(CompactStep {
                        kind: CompactStepKind::Fold {
                            turns: lo..=hi,
                            focused: opts.focus.clone(),
                            estimated_cost_micro_usd: 0,
                            input_tokens: folded.iter().map(|x| x.2).sum(),
                        },
                        saving: at.saturating_sub(s.request_tokens()),
                    });
                }
            }
        }
        plan.after = s.request_tokens();
        plan
    }

    /// The text a focused summary reads: every entry the plan folds, as
    /// `role: text` lines, bounded.
    pub fn fold_text(&self, plan: &CompactPlan) -> String {
        let ids: HashSet<EntryId> = plan.fold_ids.iter().copied().collect();
        let mut out = String::new();
        for e in self.entries.iter().filter(|e| ids.contains(&e.id)) {
            let who = match &e.kind {
                EntryKind::UserTurn => "user".to_string(),
                EntryKind::AssistantTurn => "assistant".to_string(),
                EntryKind::ToolCall { tool, .. } => format!("call {tool}"),
                EntryKind::ToolResult { tool, .. } => format!("result {tool}"),
                EntryKind::Stub { .. } => "result (spilled)".to_string(),
                _ => "note".to_string(),
            };
            out.push_str(&format!("{who}: {}\n", e.text));
            if out.len() > FOLD_TEXT_MAX {
                let cut = super::byte_at_char(&out, FOLD_TEXT_MAX);
                out.truncate(cut);
                break;
            }
        }
        out
    }

    /// Apply `plan` with the structured offline fold, or with `summary`
    /// (a focused summary written by a model) as the fold's text.
    pub fn apply_plan(
        &mut self,
        plan: &CompactPlan,
        summary: Option<String>,
        spill: &dyn SpillStore,
    ) -> Result<CompactResult, super::ContextError> {
        match summary {
            Some(text) => {
                let mut r = self.apply_plan_with(plan, &Written(text), spill)?;
                r.focused = plan.focus.clone();
                Ok(r)
            }
            None => self.apply_plan_with(plan, &OfflineSummarizer, spill),
        }
    }

    /// Apply `plan` folding with `summarizer` (the session's structured
    /// summarizer on the automatic paths).
    pub fn apply_plan_with(
        &mut self,
        plan: &CompactPlan,
        summarizer: &dyn Summarizer,
        spill: &dyn SpillStore,
    ) -> Result<CompactResult, super::ContextError> {
        if plan.fingerprint != self.fingerprint() {
            return Err(super::ContextError::StalePlan);
        }
        let before = self.request_tokens();
        let stubs = plan
            .demote
            .iter()
            .filter(|id| self.demote_id(**id, spill))
            .count();
        let spilled = plan
            .spill
            .iter()
            .filter(|id| self.spill_id(**id, spill))
            .count();
        let mut folded = None;
        let mut fold_cut = None;
        let mut kept_first = false;
        if let Some((cutoff, keep)) = plan.fold {
            fold_cut = Some(cutoff);
            kept_first = keep.is_some();
            let gone = self.fold(summarizer, cutoff, keep);
            if !gone.is_empty() {
                let lo = gone.iter().map(|x| x.1).min().unwrap_or(0);
                let hi = gone.iter().map(|x| x.1).max().unwrap_or(0);
                folded = Some(lo..=hi);
            }
        }
        Ok(CompactResult {
            before,
            after: self.request_tokens(),
            stubs,
            spilled,
            folded,
            focused: None,
            cutoff: fold_cut,
            kept_first,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_auto_note_reads_exactly() {
        let r = CompactResult {
            before: 84_000,
            after: 31_000,
            stubs: 6,
            spilled: 2,
            folded: Some(1..=6),
            focused: None,
            ..CompactResult::default()
        };
        assert_eq!(
            r.note(true),
            "auto · context: compacted · 84k → 31k · 6 stubs · 2 spilled · turns 1–6 folded"
        );
        let f = CompactResult {
            focused: Some("auth".into()),
            stubs: 1,
            spilled: 0,
            folded: Some(3..=3),
            ..r.clone()
        };
        assert_eq!(
            f.note(false),
            "context: compacted · 84k → 31k · 1 stub · turn 3 folded · focused on \"auth\""
        );
        assert_eq!(r.receipt(), "applied · 84k → 31k");
    }

    #[test]
    fn step_labels_read_as_the_card() {
        let d = CompactStep {
            kind: CompactStepKind::Demote {
                count: 6,
                older_than_turn: 5,
            },
            saving: 22_000,
        };
        assert_eq!(
            d.label(),
            "demote 6 tool results older than turn 5 to stubs"
        );
        let s = CompactStep {
            kind: CompactStepKind::Spill {
                count: 2,
                names: vec!["cargo test".into(), "read src/big.rs".into()],
            },
            saving: 9_000,
        };
        assert_eq!(
            s.label(),
            "spill 2 results over 4k to .govrun/spill (cargo test, read src/big.rs)"
        );
        let f = CompactStep {
            kind: CompactStepKind::Fold {
                turns: 1..=6,
                focused: None,
                estimated_cost_micro_usd: 0,
                input_tokens: 0,
            },
            saving: 22_000,
        };
        assert_eq!(
            f.label(),
            "fold turns 1–6 into one summary (structured, offline)"
        );
        let g = CompactStep {
            kind: CompactStepKind::Fold {
                turns: 1..=6,
                focused: Some("auth".into()),
                estimated_cost_micro_usd: 20_000,
                input_tokens: 9_000,
            },
            saving: 22_000,
        };
        assert_eq!(
            g.label(),
            "fold turns 1–6 into a summary focused on \"auth\" (model call, ≈ $0.02)"
        );
    }
}
