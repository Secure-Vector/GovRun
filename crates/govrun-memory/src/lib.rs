//! govrun-memory: the shared memory journal every agent working a
//! repository reads and writes, and the digest generated from it.
//!
//! The main agent, its subagents and a native harness pane on the same
//! repository all append to one append-only journal
//! (`.govrun/memory/journal.jsonl`) so what one learns the others know. The
//! digest (`.govrun/memory/digest.md`) is a short, deterministic rollup of
//! the journal's live facts, generated on demand and meant to be read, not
//! edited.
//!
//! [`JournalStore`] is the durable [`MemoryStore`] implementation; it wraps
//! the trait and fact types defined in `govrun-agent` rather than
//! redefining them, since that crate already carries them.

mod store;

pub use govrun_agent::{Fact, FactKind, MemoryStore};
pub use store::{AppendReport, JournalStore, Journaled, SourceInfo};
