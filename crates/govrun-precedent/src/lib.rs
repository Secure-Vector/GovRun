//! govrun-precedent: reuse the governed history of similar past tasks.
//!
//! At task end [`Precedent::index_session`] condenses one session log and
//! its audit events into an [`Entry`] (files read with content hashes and
//! outlines, edits, commands and outcomes, blocked verdicts, sensor rules
//! that fired, the step sequence, tokens), and [`Index::append`] adds it
//! to `.govrun/precedents.jsonl`. At task start [`Precedent::recall`]
//! scores the index against the new task and returns one capped L1 block
//! naming what the similar tasks read, ran, were refused and corrected,
//! with the recorded outline only for files whose content hash still
//! matches. Governance still runs on every call; only its history is
//! reused. Nothing here calls a model, and every text taken from a log is
//! redacted and checked before it is stored or shown.

pub mod cli;
mod entry;
mod index;
mod recall;
mod text;

pub use entry::{CommandRef, Entry, FileRef, Outcome};
pub use index::{INDEX_MAX_ENTRIES, INDEX_PATH, Index, LOCK_PATH, LOCK_WAIT};
pub use recall::{DATA_LINE, Recall, RecallOpts, score};
pub use text::{
    LARGE, MAX_FILE_BYTES, clean_outline, file_hash, short_cmd, short_target, short_url, terms,
};

/// Indexing and recall.
#[derive(Debug, Default, Clone, Copy)]
pub struct Precedent;
