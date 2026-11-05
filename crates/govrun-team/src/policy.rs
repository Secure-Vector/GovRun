//! The `[team]` section of `.govrun/policy.toml`: how far a tree of agents
//! may grow and what a child gets by default.

use std::path::Path;

use serde::Deserialize;

use crate::TeamError;

/// Limits on subagents. A missing `[team]` section keeps the defaults.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TeamPolicy {
    /// Off: the agent tools are not installed and every spawn is refused.
    pub enabled: bool,
    /// The deepest level a child may sit at (the top agent is level 0, so
    /// 3 is three layers of agents calling agents).
    pub max_depth: u8,
    /// Children running at once, across the whole tree.
    pub max_concurrent: usize,
    /// A child may spend at most this share (percent) of what its parent
    /// has left.
    pub child_budget_pct: u8,
    /// Whether a child may run as a separate process. Off by default: on
    /// once the headless child honours the limits it is given.
    pub allow_session: bool,
    /// The tools a child gets when the call names none (read-only).
    pub default_tools: Vec<String>,
    /// Nodes one plan may have.
    pub max_nodes: usize,
    /// Characters one message keeps.
    pub mail_max_chars: usize,
    /// Keys the board holds.
    pub board_max_entries: usize,
    /// Handoffs in a row (a successor handing off again counts on).
    pub max_handoffs: u32,
    /// Steering turns a finished child may be given by mail.
    pub max_restarts: u32,
}

impl Default for TeamPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_depth: 3,
            max_concurrent: 6,
            child_budget_pct: 40,
            allow_session: true,
            default_tools: vec!["read".into(), "glob".into(), "grep".into()],
            max_nodes: 16,
            mail_max_chars: 4_000,
            board_max_entries: 64,
            max_handoffs: 3,
            max_restarts: 8,
        }
    }
}

impl TeamPolicy {
    /// The `[team]` section of a policy file's text; other sections are
    /// ignored here (the gate reads them).
    pub fn parse(text: &str) -> Result<TeamPolicy, TeamError> {
        let top: toml::Table =
            toml::from_str(text).map_err(|e| TeamError::Policy(e.to_string()))?;
        let Some(section) = top.get("team") else {
            return Ok(TeamPolicy::default());
        };
        let policy: TeamPolicy = section
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| TeamError::Policy(format!("team: {e}")))?;
        if policy.child_budget_pct > 100 {
            return Err(TeamError::Policy(
                "team.child_budget_pct: at most 100".to_string(),
            ));
        }
        Ok(policy)
    }

    /// Reads `.govrun/policy.toml` under `workspace`; no file keeps the
    /// defaults.
    pub fn load(workspace: &Path) -> Result<TeamPolicy, TeamError> {
        let path = workspace.join(".govrun").join("policy.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TeamPolicy::default()),
            Err(e) => Err(TeamError::Io(e)),
        }
    }
}
