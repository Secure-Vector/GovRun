//! The ledger: every item the model will see, by layer, with its token count,
//! age, pin and consumed flags.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::spill::{SpillHandle, SpillStore};
use crate::summary::{StructuredSummary, Summarizer};
use crate::tokens::{Recalibrate, TokenCounter};

#[path = "compact.rs"]
mod compact;
#[path = "fit.rs"]
mod fit;
#[path = "notes.rs"]
mod notes;
pub use compact::{
    CompactOpts, CompactPlan, CompactResult, CompactStep, CompactStepKind, OfflineSummarizer,
    SOFT_CAP_MAX, SOFT_CAP_MIN,
};
pub use fit::{
    ContextError, DIGEST_KEEP_LINES, ESTIMATE_ALPHA, FitAction, FitReport, KEEP_LAST_TURNS,
    RESERVE_OUTPUT_MAX, SPILL_ENTRY_OVER, STUB_HEAD_LINES, output_budget, reserve_for,
    reserve_output,
};
pub use notes::{
    FOLDED_KEY, KEY_RULE, NOTE_CHARS, NOTE_KEY_CHARS, NOTES_MAX, Note, NoteBook, valid_key,
};

/// Where spilled outputs live, relative to the workspace (as `DirSpill`
/// is set up by the harness).
pub const SPILL_DIR: &str = ".govrun/spill";

/// The smallest token budget a summary is trimmed to, whatever the window.
pub const SUMMARY_MIN_TOKENS: u32 = 128;

/// Spill handles a summary keeps; the oldest are dropped first.
pub const ARTIFACTS_KEPT: usize = 32;

/// The five layers, assembled in this order (L0 to L4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Layer {
    /// L0: identity, rules, tool schemas, brief. Byte-stable; the cache prefix.
    StablePrefix,
    /// L1: memory digest and repository map.
    MemoryDigest,
    /// L2: structured summary of compacted turns.
    RollingSummary,
    /// L3: the last turns verbatim.
    RecentWindow,
    /// L4: tool results not yet demoted.
    LiveToolResults,
}

impl Layer {
    pub const ALL: [Layer; 5] = [
        Layer::StablePrefix,
        Layer::MemoryDigest,
        Layer::RollingSummary,
        Layer::RecentWindow,
        Layer::LiveToolResults,
    ];

    pub fn short(self) -> &'static str {
        match self {
            Layer::StablePrefix => "L0",
            Layer::MemoryDigest => "L1",
            Layer::RollingSummary => "L2",
            Layer::RecentWindow => "L3",
            Layer::LiveToolResults => "L4",
        }
    }
}

/// What an entry is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryKind {
    System,
    Brief,
    ToolSchema,
    RepoMap,
    MemoryDigest,
    Summary,
    UserTurn,
    AssistantTurn,
    ToolCall {
        tool: String,
        call_id: String,
    },
    ToolResult {
        tool: String,
        call_id: String,
    },
    Sensor {
        tool: String,
    },
    /// A guide pinned into L0 (brief, tool guidance, or a sensor rule that
    /// fired twice).
    Guide {
        rule: String,
    },
    /// A sensor report in L4; demoted to its summary line once old.
    SensorResult {
        sensor: String,
    },
    Stub {
        call_id: String,
        handle: SpillHandle,
        bytes: u64,
    },
    /// The model's working notes, one pinned block in L2 after the summary.
    Notes,
}

/// Stable id of an entry within a ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct EntryId(pub u64);

/// One ledger entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub id: EntryId,
    pub layer: Layer,
    pub kind: EntryKind,
    pub text: String,
    pub tokens: u32,
    /// Turn the entry was added in.
    pub turn: u32,
    pub pinned: bool,
    /// Set once the model has acted on it (tool results).
    pub consumed: bool,
    /// Where the text came from (file and range, command, memory fact id).
    pub source: Option<String>,
    /// Images sent after this entry's text (a user's attachment, an image
    /// the `read` tool returned). Their estimated tokens are in `tokens`.
    /// Dropped when the entry is demoted or compacted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<EntryImage>,
}

/// One image an entry carries: the name the placeholder uses, its MIME
/// type, the bytes as sent (never serialised) and its estimated tokens.
/// `dropped`: it gave way to the per-request cap ([`Ledger::cap_images`])
/// or, with `room`, to a newer image under the most held
/// ([`Ledger::make_room`]); its bytes are gone and it renders as a
/// one-line placeholder.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EntryImage {
    pub name: String,
    pub mime: String,
    #[serde(skip)]
    pub data: std::sync::Arc<Vec<u8>>,
    pub tokens: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub room: bool,
}

impl Entry {
    /// The estimated tokens of the entry's images.
    pub fn image_tokens(&self) -> u32 {
        self.images
            .iter()
            .fold(0u32, |n, i| n.saturating_add(i.tokens))
    }
}

/// Budget knobs for one model window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Budget {
    pub window: u32,
    pub soft_cap_pct: u8,
    pub recent_turns: u8,
    pub tool_result_cap: u32,
    pub demote_after_turns: u8,
    /// Context use (percent of the window) from which consumed results
    /// are demoted to stubs. Below it they stay in context. Sits under
    /// `soft_cap_pct` so demotion comes before compaction; 0 demotes
    /// whenever results are due.
    pub demote_at_pct: u8,
    /// A due result at least this many tokens is demoted at any context
    /// use.
    pub demote_large_tokens: u32,
}

impl Budget {
    pub fn new(window: u32) -> Self {
        Self {
            window,
            ..Self::default()
        }
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            window: 200_000,
            soft_cap_pct: 60,
            recent_turns: 4,
            tool_result_cap: 2_000,
            demote_after_turns: 2,
            demote_at_pct: DEMOTE_AT_PCT,
            demote_large_tokens: DEMOTE_LARGE_TOKENS,
        }
    }
}

/// Default [`Budget::demote_at_pct`].
pub const DEMOTE_AT_PCT: u8 = 40;
/// Seen results are demoted together once they hold this many tokens (one
/// cache rebuild per batch); also the floor for
/// [`Budget::demote_large_tokens`].
pub const DEMOTE_BATCH_TOKENS: u32 = 1_000;
/// Default [`Budget::demote_large_tokens`].
pub const DEMOTE_LARGE_TOKENS: u32 = 8_000;

/// The request in assembly order.
#[derive(Debug)]
pub struct Assembled<'a> {
    /// L0 only: the cacheable prefix.
    pub prefix: Vec<&'a Entry>,
    /// L1 to L4, in layer order.
    pub body: Vec<&'a Entry>,
    /// SHA-256 of the prefix; identical across calls while L0 is unchanged.
    pub prefix_hash: [u8; 32],
    /// The session folder spills are read from ([`Ledger::spill_path`]).
    pub spill_folder: Option<&'a str>,
}

impl Assembled<'_> {
    /// The path the model reads the spill of `key` at.
    pub fn spill_path(&self, key: &str) -> String {
        crate::spill::spill_path(self.spill_folder, key)
    }
}

impl Assembled<'_> {
    pub fn ids(&self) -> Vec<EntryId> {
        self.prefix.iter().chain(&self.body).map(|e| e.id).collect()
    }
}

/// Result of a demotion pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoteReport {
    pub demoted: usize,
    pub freed: u32,
}

/// Result of a compaction.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CompactionReport {
    pub before: u32,
    pub after: u32,
    pub folded: usize,
    /// Files to re-read so the next edit is not made from a summary.
    pub reground: Vec<String>,
}

/// One line of the context manifest.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManifestEntry {
    pub id: EntryId,
    pub layer: Layer,
    pub kind: EntryKind,
    pub tokens: u32,
    pub source: Option<String>,
}

/// What left the machine for one model call.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Manifest {
    pub entries: Vec<ManifestEntry>,
    pub total: u32,
    pub window: u32,
    pub pct: u32,
    pub turn: u32,
}

/// Compaction time as shown in the context line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stamp {
    Never,
    /// Compacted; stamped with the clock reading of the next context line.
    Pending,
    At(String),
}

/// The context ledger.
pub struct Ledger {
    budget: Budget,
    counter: Recalibrate<std::sync::Arc<dyn TokenCounter>>,
    entries: Vec<Entry>,
    next_id: u64,
    turn: u32,
    summary: Option<StructuredSummary>,
    /// Spill handle per call id, for results spilled at entry.
    spills: HashMap<String, SpillHandle>,
    last_compaction: Mutex<Stamp>,
    /// Tokens the request carries beyond the entries (tool schemas and
    /// rendering), as last measured by the caller.
    overhead: u32,
    /// Turns dropped by the hard guard, over the ledger's life.
    dropped: u32,
    /// Removes secrets from text the ledger writes to a spill file itself
    /// (the harness sets it; tool results arrive already redacted).
    redactor: Option<Redactor>,
    /// Notes in the notes block.
    notes: usize,
    /// The session folder spills go to, named in stubs and artifacts.
    spill_folder: Option<String>,
}

/// A secret redactor: text in, text with secrets masked out.
pub type Redactor = std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The redactor every new ledger starts with. The secret patterns live in
/// govrun-tools, which depends on this crate, so the harness installs
/// them once at startup ([`set_default_redactor`]).
static DEFAULT_REDACTOR: std::sync::OnceLock<Redactor> = std::sync::OnceLock::new();

/// Install the redactor every ledger created afterwards starts with. The
/// first install wins; returns false when one was already installed.
pub fn set_default_redactor(redactor: Redactor) -> bool {
    DEFAULT_REDACTOR.set(redactor).is_ok()
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger")
            .field("budget", &self.budget)
            .field("turn", &self.turn)
            .field("entries", &self.entries.len())
            .field("used", &self.used_tokens())
            .finish()
    }
}

/// Byte offset after the first `n` chars.
fn byte_at_char(s: &str, n: usize) -> usize {
    s.char_indices().nth(n).map(|(i, _)| i).unwrap_or(s.len())
}

fn one_line(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max_chars {
        let mut t: String = flat.chars().take(max_chars).collect();
        t.push_str("...");
        t
    } else {
        flat
    }
}

impl Ledger {
    pub fn new(budget: Budget, counter: impl TokenCounter + 'static) -> Self {
        Self {
            budget,
            counter: Recalibrate::new(std::sync::Arc::new(counter), 1.0),
            entries: Vec::new(),
            next_id: 1,
            turn: 0,
            summary: None,
            spills: HashMap::new(),
            last_compaction: Mutex::new(Stamp::Never),
            overhead: 0,
            dropped: 0,
            redactor: DEFAULT_REDACTOR.get().cloned(),
            notes: 0,
            spill_folder: None,
        }
    }

    /// Names the session folder spills go to ([`SpillStore`]'s
    /// `folder`), so stubs point at the file that exists.
    pub fn set_spill_folder(&mut self, folder: Option<String>) {
        self.spill_folder = folder;
    }

    /// The path the model reads the spill of `key` at.
    pub fn spill_path(&self, key: &str) -> String {
        crate::spill::spill_path(self.spill_folder.as_deref(), key)
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: EntryId) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn summary(&self) -> Option<&StructuredSummary> {
        self.summary.as_ref()
    }

    /// Model switch: percentages and the soft cap follow the new window, and
    /// a smaller window can make `needs_compaction` true before the next call.
    pub fn set_window(&mut self, window: u32) {
        self.budget.window = window;
    }

    fn count(&self, text: &str) -> u32 {
        self.counter.count(text)
    }

    pub fn push(
        &mut self,
        layer: Layer,
        kind: EntryKind,
        text: impl Into<String>,
        source: Option<String>,
    ) -> EntryId {
        let text = text.into();
        let id = EntryId(self.next_id);
        self.next_id += 1;
        let tokens = self.count(&text);
        self.entries.push(Entry {
            id,
            layer,
            kind,
            text,
            tokens,
            turn: self.turn,
            pinned: false,
            consumed: false,
            source,
            images: Vec::new(),
        });
        id
    }

    /// Keeps only the newest images a request may carry: at most
    /// `max_bytes` of image bytes and `max_blocks` images, counted from the
    /// newest entry back. Older ones are dropped for good (their bytes
    /// freed, their tokens taken off the entry) and render as a one-line
    /// placeholder. Returns how many were dropped now.
    pub fn cap_images(&mut self, max_bytes: usize, max_blocks: usize) -> u32 {
        let (mut bytes, mut blocks, mut dropped) = (0usize, 0usize, 0u32);
        for e in self.entries.iter_mut().rev() {
            for img in e.images.iter_mut().rev() {
                if img.dropped {
                    continue;
                }
                let n = img.data.len();
                if blocks < max_blocks && bytes.saturating_add(n) <= max_bytes {
                    blocks += 1;
                    bytes += n;
                    continue;
                }
                img.dropped = true;
                img.data = std::sync::Arc::new(Vec::new());
                e.tokens = e.tokens.saturating_sub(img.tokens);
                img.tokens = 0;
                dropped += 1;
            }
        }
        dropped
    }

    /// Makes room for `incoming` new images under `max_held` images held
    /// in the conversation: the oldest held ones are dropped for good
    /// (bytes freed, tokens taken off) and render as `[image dropped to
    /// make room: <name>]`. Returns the names dropped, oldest first.
    pub fn make_room(&mut self, max_held: usize, incoming: usize) -> Vec<String> {
        let held = self
            .entries
            .iter()
            .flat_map(|e| &e.images)
            .filter(|i| !i.dropped)
            .count();
        let mut over = (held + incoming).saturating_sub(max_held);
        let mut names = Vec::new();
        for e in self.entries.iter_mut() {
            for img in e.images.iter_mut() {
                if over == 0 {
                    return names;
                }
                if img.dropped {
                    continue;
                }
                img.dropped = true;
                img.room = true;
                img.data = std::sync::Arc::new(Vec::new());
                e.tokens = e.tokens.saturating_sub(img.tokens);
                img.tokens = 0;
                names.push(img.name.clone());
                over -= 1;
            }
        }
        names
    }

    /// Adds images to entry `id`, counting their estimated tokens into it.
    pub fn attach_images(&mut self, id: EntryId, images: Vec<EntryImage>) -> bool {
        match self.entries.iter_mut().find(|e| e.id == id) {
            Some(e) => {
                for i in images {
                    e.tokens = e.tokens.saturating_add(i.tokens);
                    e.images.push(i);
                }
                true
            }
            None => false,
        }
    }

    /// Replace an entry's text (for example a brief edit), recounting tokens.
    pub fn replace_text(&mut self, id: EntryId, text: impl Into<String>) -> bool {
        let text = text.into();
        let tokens = self.count(&text);
        match self.entries.iter_mut().find(|e| e.id == id) {
            Some(e) => {
                e.text = text;
                e.tokens = tokens.saturating_add(e.image_tokens());
                true
            }
            None => false,
        }
    }

    /// Pinned entries stay verbatim: never compacted, never demoted.
    pub fn pin(&mut self, id: EntryId) -> bool {
        match self.entries.iter_mut().find(|e| e.id == id) {
            Some(e) => {
                e.pinned = true;
                true
            }
            None => false,
        }
    }

    /// Mark the tool result for `call_id` as acted on.
    pub fn mark_consumed(&mut self, call_id: &str) -> bool {
        let mut hit = false;
        for e in &mut self.entries {
            if let EntryKind::ToolResult { call_id: c, .. } = &e.kind
                && c == call_id
            {
                e.consumed = true;
                hit = true;
            }
        }
        hit
    }

    pub fn begin_turn(&mut self) -> u32 {
        self.turn += 1;
        self.turn
    }

    pub fn current_turn(&self) -> u32 {
        self.turn
    }

    /// The oldest turn [`Ledger::rewind_to`] can go back to: every turn
    /// from it to the current one still has its user message verbatim (a
    /// fold or the hard guard took the ones before). `current_turn() + 1`
    /// when the current turn's message is gone too.
    pub fn rewind_reach(&self) -> u32 {
        let has = |t: u32| {
            self.entries.iter().any(|e| {
                e.turn == t && e.layer == Layer::RecentWindow && e.kind == EntryKind::UserTurn
            })
        };
        let mut reach = self.turn + 1;
        while reach > 1 && has(reach - 1) {
            reach -= 1;
        }
        reach
    }

    /// `/rewind`: the conversation goes back to before turn `turn`. Every
    /// entry of the recent window and the live tool results added in that
    /// turn or later is dropped, and the next [`Ledger::begin_turn`] gives
    /// `turn` again. The prefix, the digest, the notes and the summary
    /// stay. Refused with the oldest reachable turn when a fold or the
    /// hard guard already took `turn`'s message ([`Ledger::rewind_reach`]).
    /// Returns how many entries were dropped.
    pub fn rewind_to(&mut self, turn: u32) -> Result<usize, u32> {
        let turn = turn.max(1);
        if turn > self.turn {
            return Ok(0);
        }
        let reach = self.rewind_reach();
        if turn < reach {
            return Err(reach);
        }
        let before = self.entries.len();
        self.entries.retain(|e| {
            e.turn < turn
                || !matches!(e.layer, Layer::RecentWindow | Layer::LiveToolResults)
                || e.kind == EntryKind::Notes
        });
        self.turn = turn - 1;
        Ok(before - self.entries.len())
    }

    /// Add a tool result to L4. Past `tool_result_cap` tokens the whole output
    /// is spilled and the entry keeps the head (60 percent of the cap) and the
    /// tail (20 percent) around a marker naming the handle and the omitted
    /// byte range.
    pub fn push_tool_result(
        &mut self,
        tool: &str,
        call_id: &str,
        content: &str,
        spill: &dyn SpillStore,
    ) -> EntryId {
        let kind = EntryKind::ToolResult {
            tool: tool.to_string(),
            call_id: call_id.to_string(),
        };
        let tokens = self.count(content);
        let cap = self.budget.tool_result_cap;
        if tokens <= cap {
            return self.push(Layer::LiveToolResults, kind, content, None);
        }
        let handle = spill.put(call_id, content);
        let chars = content.chars().count();
        let per_token = chars as f64 / f64::from(tokens.max(1));
        let head_chars = (f64::from(cap) * 0.6 * per_token).floor() as usize;
        let tail_chars = (f64::from(cap) * 0.2 * per_token).floor() as usize;
        let head_end = byte_at_char(content, head_chars);
        let tail_start = byte_at_char(content, chars.saturating_sub(tail_chars)).max(head_end);
        let marker = format!(
            "\n[omitted bytes {head_end}..{tail_start} of {} · spill {} · read the rest with the spill handle]\n",
            handle.bytes, handle.key
        );
        let text = format!("{}{marker}{}", &content[..head_end], &content[tail_start..]);
        self.spills.insert(call_id.to_string(), handle.clone());
        self.push(
            Layer::LiveToolResults,
            kind,
            text,
            Some(format!("spill {}", handle.key)),
        )
    }

    /// Short summary of the arguments of the call that produced `call_id`.
    fn call_args(&self, call_id: &str) -> String {
        self.entries
            .iter()
            .find(|e| matches!(&e.kind, EntryKind::ToolCall { call_id: c, .. } if c == call_id))
            .map(|e| one_line(&e.text, 60))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string())
    }

    /// Replace every L4 tool result that is consumed, or older than
    /// `demote_after_turns`, with a one-line stub. Pinned entries are kept.
    pub fn demote(&mut self, spill: &dyn SpillStore) -> DemoteReport {
        self.demote_from(spill, 0)
    }

    /// [`Ledger::demote`] by the budget's rules: once context use reaches
    /// `demote_at_pct` and the due results hold at least `batch_tokens`
    /// together, all of them; below that, only a due result of
    /// `demote_large_tokens` or more. Results stay in context otherwise.
    pub fn demote_due(&mut self, spill: &dyn SpillStore, batch_tokens: u32) -> DemoteReport {
        if self.pct() >= u32::from(self.budget.demote_at_pct) {
            if self.demotable_tokens() >= batch_tokens {
                return self.demote(spill);
            }
            return DemoteReport::default();
        }
        self.demote_from(spill, self.budget.demote_large_tokens.max(1))
    }

    /// A result's full size in tokens: what is live, or for a result
    /// trimmed on the way in, its whole output (the spill at about four
    /// bytes a token), whichever is more.
    fn full_tokens(&self, e: &Entry, call_id: &str) -> u32 {
        let spilled = self.spills.get(call_id).map_or(0, |h| {
            u32::try_from(h.bytes.div_ceil(4)).unwrap_or(u32::MAX)
        });
        e.tokens.max(spilled)
    }

    /// Demotes the due tool results of at least `min_tokens` each, by
    /// their full size ([`Ledger::full_tokens`]).
    fn demote_from(&mut self, spill: &dyn SpillStore, min_tokens: u32) -> DemoteReport {
        let mut report = DemoteReport::default();
        let limit = u32::from(self.budget.demote_after_turns);
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            let (tool, call_id) = match &e.kind {
                EntryKind::ToolResult { tool, call_id } => (tool.clone(), call_id.clone()),
                _ => continue,
            };
            let age = self.turn.saturating_sub(e.turn);
            if e.layer != Layer::LiveToolResults
                || e.pinned
                || !(e.consumed || age > limit)
                || self.full_tokens(e, &call_id) < min_tokens
            {
                continue;
            }
            report.freed += self.demote_at(i, tool, call_id, spill);
            report.demoted += 1;
        }
        report
    }

    /// Turns the tool result at index `i` into a one-line stub; returns the
    /// tokens freed.
    fn demote_at(
        &mut self,
        i: usize,
        tool: String,
        call_id: String,
        spill: &dyn SpillStore,
    ) -> u32 {
        let e = &self.entries[i];
        let handle = match self.spills.get(&call_id) {
            Some(h) => h.clone(),
            None => {
                let h = spill.put(&call_id, &e.text);
                self.spills.insert(call_id.clone(), h.clone());
                h
            }
        };
        let line = format!(
            "{tool} · {} · {} bytes · spill {}",
            self.call_args(&call_id),
            handle.bytes,
            handle.key
        );
        let tokens = self.count(&line);
        let e = &mut self.entries[i];
        let freed = e.tokens.saturating_sub(tokens);
        e.kind = EntryKind::Stub {
            call_id,
            bytes: handle.bytes,
            handle,
        };
        e.text = line;
        e.tokens = tokens;
        e.images.clear();
        freed
    }

    /// Tokens held by tool results [`Ledger::demote`] would turn into
    /// stubs now (seen, or older than `demote_after_turns`).
    pub fn demotable_tokens(&self) -> u32 {
        let limit = u32::from(self.budget.demote_after_turns);
        self.entries
            .iter()
            .filter(|e| {
                e.layer == Layer::LiveToolResults
                    && !e.pinned
                    && matches!(e.kind, EntryKind::ToolResult { .. })
                    && (e.consumed || self.turn.saturating_sub(e.turn) > limit)
            })
            .map(|e| e.tokens)
            .sum()
    }

    /// L4 sensor reports keep only their summary line once a newer report
    /// of the same sensor exists (the next tool-loop round) or once older
    /// than `demote_after_turns`. Pinned entries are kept.
    pub fn demote_sensor_results(&mut self) -> DemoteReport {
        let mut report = DemoteReport::default();
        let limit = u32::from(self.budget.demote_after_turns);
        let mut latest: HashMap<String, EntryId> = HashMap::new();
        for e in &self.entries {
            if let EntryKind::SensorResult { sensor } = &e.kind {
                latest.insert(sensor.clone(), e.id);
            }
        }
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            let age = self.turn.saturating_sub(e.turn);
            let superseded = match &e.kind {
                EntryKind::SensorResult { sensor } => latest.get(sensor) != Some(&e.id),
                _ => continue,
            };
            if e.layer != Layer::LiveToolResults
                || e.pinned
                || !(superseded || age > limit)
                || !e.text.contains('\n')
            {
                continue;
            }
            let line = e.text.lines().next().unwrap_or("").to_string();
            let tokens = self.count(&line);
            let e = &mut self.entries[i];
            report.freed += e.tokens.saturating_sub(tokens);
            report.demoted += 1;
            e.text = line;
            e.tokens = tokens;
        }
        report
    }

    pub fn used_tokens(&self) -> u32 {
        self.entries.iter().map(|e| e.tokens).sum()
    }

    /// The estimate of the whole request: the entries plus the overhead the
    /// caller measured (tool schemas, rendering). The status line, the
    /// drawer and the `ContextUsage` row all read this one number.
    pub fn request_tokens(&self) -> u32 {
        self.used_tokens().saturating_add(self.overhead)
    }

    /// Record what the request carries beyond the entries.
    pub fn set_overhead(&mut self, tokens: u32) {
        self.overhead = tokens;
    }

    pub fn overhead(&self) -> u32 {
        self.overhead
    }

    /// Counts `text` with the ledger's (calibrated) counter.
    pub fn count_text(&self, text: &str) -> u32 {
        self.count(text)
    }

    /// Set the redactor applied to text the ledger spills on its own.
    pub fn set_redactor(&mut self, redactor: Redactor) {
        self.redactor = Some(redactor);
    }

    /// `text` with secrets masked out, when a redactor is set.
    pub(crate) fn redacted(&self, text: &str) -> String {
        match &self.redactor {
            Some(r) => r(text),
            None => text.to_string(),
        }
    }

    /// Turns the hard guard dropped, over the ledger's life.
    pub fn drops(&self) -> u32 {
        self.dropped
    }

    pub fn soft_cap(&self) -> u32 {
        (u64::from(self.budget.window) * u64::from(self.budget.soft_cap_pct) / 100) as u32
    }

    pub fn needs_compaction(&self) -> bool {
        self.request_tokens() > self.soft_cap()
    }

    /// Id of the latest user message.
    pub fn current_user_message(&self) -> Option<EntryId> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.kind == EntryKind::UserTurn)
            .map(|e| e.id)
    }

    /// Fold old L3 entries into the structured summary. The previous summary
    /// is the base and the summarizer's output is merged into it; old summary
    /// entries are replaced by the one new entry, never handed to the
    /// summarizer as text. Never folded: the current user message, the recent
    /// window and pinned entries. A tool call and its results (or stubs) fold
    /// together, and only when all of them are old and unpinned, so a live
    /// result always keeps the call that explains it; the spill handle of
    /// each folded result is kept in the summary's `artifacts` so the full
    /// output stays readable.
    pub fn compact(&mut self, summarizer: &dyn Summarizer) -> CompactionReport {
        let cutoff = (self.turn + 1).saturating_sub(u32::from(self.budget.recent_turns));
        self.compact_before(summarizer, cutoff, None)
    }

    /// [`Ledger::compact`] with entries of turns before `cutoff` counted as
    /// old, and `keep` never folded.
    fn compact_before(
        &mut self,
        summarizer: &dyn Summarizer,
        cutoff: u32,
        keep: Option<EntryId>,
    ) -> CompactionReport {
        let before = self.used_tokens();
        // Computed once for the whole pass.
        let current_user = self.current_user_message();
        let old = |e: &Entry| !e.pinned && e.turn < cutoff;
        // Calls that must stay: one of their L4 entries is recent or pinned.
        let mut held: HashSet<&str> = HashSet::new();
        for e in &self.entries {
            if e.layer != Layer::LiveToolResults || old(e) {
                continue;
            }
            if let EntryKind::ToolResult { call_id, .. } | EntryKind::Stub { call_id, .. } = &e.kind
            {
                held.insert(call_id.as_str());
            }
        }
        let mut folded_calls: HashSet<&str> = HashSet::new();
        let mut turns: HashSet<EntryId> = HashSet::new();
        for e in &self.entries {
            if e.layer != Layer::RecentWindow
                || !old(e)
                || Some(e.id) == current_user
                || Some(e.id) == keep
            {
                continue;
            }
            if let EntryKind::ToolCall { call_id, .. } = &e.kind {
                if held.contains(call_id.as_str()) {
                    continue;
                }
                folded_calls.insert(call_id.as_str());
            }
            turns.insert(e.id);
        }
        // Results fold with their call; a result whose call is already gone
        // folds on its own once old.
        let known_calls: HashSet<&str> = self
            .entries
            .iter()
            .filter_map(|e| match &e.kind {
                EntryKind::ToolCall { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect();
        let mut artifacts: Vec<String> = Vec::new();
        for e in &self.entries {
            if e.layer != Layer::LiveToolResults || !old(e) {
                continue;
            }
            let (call_id, handle) = match &e.kind {
                EntryKind::Stub {
                    call_id, handle, ..
                } => (call_id.as_str(), Some(handle)),
                EntryKind::ToolResult { call_id, .. } => {
                    (call_id.as_str(), self.spills.get(call_id.as_str()))
                }
                _ => continue,
            };
            if folded_calls.contains(call_id) || !known_calls.contains(call_id) {
                turns.insert(e.id);
                if let Some(h) = handle {
                    artifacts.push(format!("{} ({} bytes)", self.spill_path(&h.key), h.bytes));
                }
            }
        }
        // Nothing old to fold: re-rendering the summary alone would only churn it.
        if turns.is_empty() {
            return CompactionReport {
                before,
                after: before,
                folded: 0,
                reground: Vec::new(),
            };
        }
        let mut fresh = {
            let refs: Vec<&Entry> = self
                .entries
                .iter()
                .filter(|e| turns.contains(&e.id))
                .collect();
            summarizer.summarize(&refs, self.summary.as_ref())
        };
        fresh.artifacts.extend(artifacts);
        let mut merged = self.summary.take().unwrap_or_default();
        merged.merge(fresh);
        // The newest handles only, so the summary stays bounded.
        let extra = merged.artifacts.len().saturating_sub(ARTIFACTS_KEPT);
        merged.artifacts.drain(..extra);
        // At most a quarter of the soft cap, so on a small window a full
        // summary leaves room for the turns and compaction keeps making
        // progress.
        let budget = (self.soft_cap() / 4).max(SUMMARY_MIN_TOKENS);
        merged.fit_tokens(budget, |t| self.count_text(t));
        let old_summaries = self
            .entries
            .iter()
            .filter(|e| {
                e.layer == Layer::RollingSummary && !e.pinned && e.kind == EntryKind::Summary
            })
            .count();
        self.entries.retain(|e| {
            !(turns.contains(&e.id)
                || (e.layer == Layer::RollingSummary && !e.pinned && e.kind == EntryKind::Summary))
        });
        let reground = merged.reground_files();
        let text = merged.render();
        self.push(Layer::RollingSummary, EntryKind::Summary, text, None);
        self.summary = Some(merged);
        if let Ok(mut s) = self.last_compaction.lock() {
            *s = Stamp::Pending;
        }
        CompactionReport {
            before,
            after: self.used_tokens(),
            folded: turns.len() + old_summaries,
            reground,
        }
    }

    /// Tell the ledger what the provider counted for the last request (input
    /// plus cache reads plus cache writes). Future counts are scaled by the
    /// observed ratio (clamped 0.5..=2.0) and every entry is recounted.
    pub fn recalibrate(&mut self, reported_input: u32) {
        let estimated = self.used_tokens();
        self.counter.update(reported_input, estimated);
        for i in 0..self.entries.len() {
            let t = self.counter.count(&self.entries[i].text);
            self.entries[i].tokens = t.saturating_add(self.entries[i].image_tokens());
        }
    }

    pub fn calibration_factor(&self) -> f64 {
        self.counter.factor()
    }

    /// Compare the estimate of the request that was sent with what the
    /// provider reported for it, and move the estimate ratio toward the
    /// observed one (EMA, alpha [`ESTIMATE_ALPHA`], clamped 0.5..=2.0).
    /// Every entry is recounted. Returns the new ratio.
    pub fn calibrate(&mut self, estimated_request: u32, reported_input: u32) -> f64 {
        if estimated_request == 0 || reported_input == 0 {
            return self.counter.factor();
        }
        self.counter
            .ema(reported_input, estimated_request, ESTIMATE_ALPHA);
        self.recount();
        self.counter.factor()
    }

    /// Start from a saved estimate ratio (a resumed session).
    pub fn set_calibration(&mut self, ratio: f64) {
        self.counter.set_factor(ratio);
        self.recount();
    }

    fn recount(&mut self) {
        for i in 0..self.entries.len() {
            let t = self.counter.count(&self.entries[i].text);
            self.entries[i].tokens = t.saturating_add(self.entries[i].image_tokens());
        }
    }

    /// The request in fixed layer order; the prefix is L0 only.
    pub fn assemble(&self) -> Assembled<'_> {
        let prefix: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| e.layer == Layer::StablePrefix)
            .collect();
        let mut body = Vec::new();
        for layer in &Layer::ALL[1..] {
            body.extend(self.entries.iter().filter(|e| e.layer == *layer));
        }
        let mut h = Sha256::new();
        for e in &prefix {
            let tag = serde_json::to_string(&e.kind).unwrap_or_default();
            h.update((tag.len() as u64).to_le_bytes());
            h.update(tag.as_bytes());
            h.update((e.text.len() as u64).to_le_bytes());
            h.update(e.text.as_bytes());
        }
        Assembled {
            prefix,
            body,
            prefix_hash: h.finalize().into(),
            spill_folder: self.spill_folder.as_deref(),
        }
    }

    fn pct(&self) -> u32 {
        if self.budget.window == 0 {
            return 0;
        }
        (u64::from(self.request_tokens()) * 100 / u64::from(self.budget.window)) as u32
    }

    /// What this call sends, in assembly order.
    pub fn manifest(&self) -> Manifest {
        let a = self.assemble();
        let entries: Vec<ManifestEntry> = a
            .prefix
            .iter()
            .chain(&a.body)
            .map(|e| ManifestEntry {
                id: e.id,
                layer: e.layer,
                kind: e.kind.clone(),
                tokens: e.tokens,
                source: e.source.clone(),
            })
            .collect();
        Manifest {
            total: entries.iter().map(|e| e.tokens).sum(),
            entries,
            window: self.budget.window,
            pct: self.pct(),
            turn: self.turn,
        }
    }

    /// Number of distinct tool outputs held in spill.
    pub fn spilled(&self) -> usize {
        self.spills.len()
    }

    /// `CONTEXT ▓▓▓▓▓░░░░░ 41% · 82k of 200k · compacts at 60% · last compaction 21:40 · 3 spilled`
    ///
    /// `now` is the caller's clock (hh:mm); a compaction since the previous
    /// line is stamped with it, which keeps the ledger free of a clock.
    pub fn context_line(&self, now: &str) -> String {
        self.render_line(now, '▓', '░', self.request_tokens())
    }

    /// Same line with `#` and `-` cells, for NO_COLOR and plain consumers.
    pub fn context_line_plain(&self, now: &str) -> String {
        self.render_line(now, '#', '-', self.request_tokens())
    }

    /// [`Ledger::context_line`] reading `used` tokens instead of the
    /// ledger's estimate (the provider's count of the last call).
    pub fn context_line_used(&self, now: &str, used: u32) -> String {
        self.render_line(now, '▓', '░', used)
    }

    fn render_line(&self, now: &str, full: char, empty: char, used: u32) -> String {
        let pct = if self.budget.window == 0 {
            0
        } else {
            (u64::from(used) * 100 / u64::from(self.budget.window)) as u32
        };
        let filled = pct.div_ceil(10).min(10) as usize;
        let bar: String = std::iter::repeat_n(full, filled)
            .chain(std::iter::repeat_n(empty, 10 - filled))
            .collect();
        let last = match self.last_compaction.lock() {
            Ok(mut s) => {
                if *s == Stamp::Pending {
                    *s = Stamp::At(now.to_string());
                }
                match &*s {
                    Stamp::At(t) => t.clone(),
                    _ => "never".to_string(),
                }
            }
            Err(_) => "never".to_string(),
        };
        format!(
            "Context {bar} {pct}% · {} of {} · compacts at {}% · last compaction {last} · {} spilled",
            govrun_core::tokens_k(u64::from(used)),
            govrun_core::tokens_k(u64::from(self.budget.window)),
            self.budget.soft_cap_pct,
            self.spilled()
        )
    }
}
