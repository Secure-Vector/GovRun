//! govrun-context: the context ledger.
//!
//! Everything the model will see is an entry in one of five layers. The
//! request is assembled in a fixed order (stable prefix first, so the
//! provider's prompt cache hits), tool results are demoted to one-line stubs
//! with spill handles, compaction is structured and never touches the recent
//! window or pinned entries, and every call can produce a context manifest and
//! a context line. Provider-independent.

pub mod ledger;
pub mod spill;
pub mod summary;
pub mod tokens;

pub use ledger::{
    Assembled, Budget, CompactOpts, CompactPlan, CompactResult, CompactStep, CompactStepKind,
    CompactionReport, ContextError, DEMOTE_AT_PCT, DEMOTE_BATCH_TOKENS, DEMOTE_LARGE_TOKENS,
    DemoteReport, Entry, EntryId, EntryImage, EntryKind, FitAction, FitReport, KEY_RULE, Layer,
    Ledger, Manifest, ManifestEntry, NOTE_CHARS, NOTE_KEY_CHARS, NOTES_MAX, Note, NoteBook,
    OfflineSummarizer, Redactor, SOFT_CAP_MAX, SOFT_CAP_MIN, SPILL_DIR, output_budget, reserve_for,
    reserve_output, set_default_redactor, valid_key,
};
pub use spill::{DirSpill, MemSpill, SpillHandle, SpillStore, find_spill, spill_path};
pub use summary::{
    BudgetLeftFn, Decision, FakeSummarizer, GOAL_MAX_CHARS, ITEM_CHARS, SECTION_KEEP,
    StructuredSummary, Summarizer,
};
pub use tokens::{Heuristic, Recalibrate, TokenCounter};
