//! The context strategist: picks select, write, compress or isolate for each
//! tool call and before each model call, from what the harness already knows.
//!
//! Pure decisions only: no I/O, no async, no agent types. The agent fills the
//! view structs in [`types`], calls [`decide`] or [`decide_before_model_call`],
//! and applies the result.
//!
//! Rule order in [`decide`] (first match wins): 1 outline first, 2 no re-read,
//! 3 bash compress, 5 isolate a burst, 4 grep/glob compress. Isolate sits
//! ahead of the search rule because that rule always matches a grep or glob,
//! which would otherwise stop a burst of searches from ever moving to a child.
//!
//! The agent strips `whole` / `raw` / `keep` with [`take_override`] before
//! building the [`Situation`]; any of them passes the call untouched.

pub mod decide;
pub mod paths;
pub mod pressure;
pub mod types;

pub use decide::{
    KNOWN_TOOLS, OUTLINE_TOOL, OVERRIDE_KEYS, READ_ONLY_TOOLS, SENSOR_TOOL, decide,
    estimate_tokens, finish_search_line, has_override_keys, is_known_tool, is_read_only,
    search_line, take_override,
};
pub use paths::{normalise, same_path};
pub use pressure::{decide_before_model_call, used_pct};
pub use types::{
    BashRecord, Decision, Encoding, LedgerStats, LineRange, Mode, PrecedentView, ReadRecord,
    Reason, Residence, SessionStats, Shape, Situation, Strategy, StrategyPolicy, SummaryKind,
    ToolCallView,
};
