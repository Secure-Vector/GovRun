//! govrun-learn: `/learn`, the self-learning pass that makes the next
//! session cheaper.
//!
//! It reads what GovRun already recorded for this repository (the session
//! logs under `.govrun/sessions/`, the memory journal and digest, the brief
//! and `policy.toml`) and turns it into findings, each with its evidence,
//! an estimated saving in tokens per session and one reviewable proposal.
//! The analysis is deterministic and offline: no model call. Nothing is
//! written until the user selects proposals by number, and then only files
//! under `.govrun/` change.
//!
//! - [`Inputs::load`] reads the history (read-only).
//! - [`Learner::analyse`] builds the [`Report`].
//! - [`Report::render_table`] and [`Report::render_markdown`] show it.
//! - [`Learner::apply`] writes the selected proposals and returns what it
//!   did, with the audit events for the caller to emit.
//! - [`cli::cli`] is the `govrun learn` entry point.
//! - [`Lessons::distil`] turns the same history (plus the repo's audit
//!   events) into the mistakes list the next session starts with, and
//!   [`lessons::cli`] is `govrun lessons`.
//! - [`record`] is the learning record: one row per finished
//!   task, `/rate`, and `govrun learn --record`.

mod analyse;
mod apply;
pub mod clean;
pub mod cli;
pub mod deep;
mod input;
pub mod lessons;
pub mod record;
mod report;

pub use analyse::Learner;
pub use apply::{
    Applied, AppliedItem, LEARNED_HEADING, SAVED_PATH, Saved, Skipped, guard_path, load_saved,
    save_report, write_atomic,
};
pub use deep::{DEEP_PATH, DEEP_SOURCE, Deep, DeepError, deep, deep_within, learn_deep};
pub use input::{
    BRIEF_PATH, DIGEST_PATH, FactRef, Inputs, JOURNAL_PATH, Line, ModelChoice, POLICY_PATH,
    SESSIONS_DIR, Session, is_learned_heading, parse_line, parse_since, tokens_of_bytes,
};
pub use lessons::{
    Evidence, LESSONS_DATA_LINE, LESSONS_SOURCE, Lesson, LessonKind, Lessons, LessonsBlock,
    MAX_BLOCK_TOKENS, MAX_LESSONS,
};
pub use report::{Finding, FindingKind, Proposal, Report, ToolSpend, Totals, fmt_tokens};
