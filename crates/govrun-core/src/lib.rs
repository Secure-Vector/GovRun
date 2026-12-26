//! Core types shared across govrun: errors, engines, events, and config.

pub mod budget;
pub mod calls;
pub mod children;
pub mod config;
pub mod engine;
pub mod error;
pub mod event;
pub mod exit;
pub mod ext;
pub mod fdlimit;
pub mod fsutil;
pub mod inner_shell;
pub mod limits;
pub mod money;
pub mod netaddr;
pub mod paths;
pub mod remote;
pub mod savings;
pub mod secrets;
pub mod session_keys;
pub mod spawnlock;
pub mod subspend;
pub mod switches;
pub mod tokens;
pub mod visible;
pub mod weburl;

pub use calls::{Call, HELD_REVIEW, NOT_RUN, calls};
pub use config::{AppConfig, BedrockSettings, Config, ModelOverride};
pub use engine::{
    DecisionNote, EngineId, NATIVE_DEFAULT_MODEL, Visibility, decision_short, hundredths,
};
pub use error::{Error, Result};
pub use event::{
    ASK_PURPOSE_PREFIX, AuditAnswer, ChangedFile, DestSource, Event, EventKind, FinishReason,
    INTERRUPTED_REASON, NAME_MAX_CHARS, NAME_WORDS, RECORDED_RULE, Severity, UNATTENDED_REASON,
    USER_RULE, USER_VERDICT, VerdictKind, VerdictOutcome, context_detail, context_pct,
    context_usage_line, default_agent_name, given_agent_name, is_recorded_verdict, is_user_verdict,
    recorded_name,
};
pub use exit::{SHORT_ID_CHARS, audit_line, exit_line, exit_line_costed, sign_off};
pub use tokens::{tokens_k, tokens_text};
