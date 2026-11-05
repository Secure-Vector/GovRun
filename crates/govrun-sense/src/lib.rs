//! govrun-sense: guides before the model acts, sensors after it edits.
//!
//! * [`Brief`]: `.govrun/brief.md` (goal, rules, commands, never-touch
//!   globs, structure rules, options), or detected commands without one.
//! * [`Sensors`]: fmt, lint, typecheck, the narrowest tests and the
//!   structure rules after an edit, as capped [`Finding`]s and one
//!   self-correction message; never raw compiler text.
//! * [`IssueLedger`]: a rule that fires twice is pinned as a guide, a third
//!   time pauses the turn.
//! * [`Guides`]: the L0 and L1 guide blocks.
//! * [`RepoMap`]: files and top-level symbols, cached, sliced to a budget.
//! * [`coverage`], [`templates`], [`drift`]: `govrun doctor`'s harness
//!   lines, `govrun init`'s brief templates, and `/gc`.
//! * [`checks`]: the guard every brief write goes through, and
//!   [`brief_problems`] for `govrun doctor`.

pub mod brief;
pub mod checks;
pub mod coverage;
pub mod drift;
pub mod guides;
pub mod instructions;
pub mod issues;
pub mod parse;
pub mod repomap;
pub mod sensors;
pub mod templates;

pub use brief::{BRIEF_PATH, Brief, BriefError, Commands, Options, StructureRule};
pub use checks::brief_problems;
pub use guides::{GuideBlock, GuideLog, Guides};
pub use issues::{Escalation, Issue, IssueLedger, IssueRecord, Proposal, RuleState};
pub use repomap::{MAP_PATH, RepoMap};
pub use sensors::{
    Finding, Sensed, Sensor, SensorReport, SensorWatch, Sensors, Unwatched, correction,
};
