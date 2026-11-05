//! The board: shared notes every agent of a team can read and write. Last
//! writer wins; the previous value comes back to the writer.

use std::collections::BTreeMap;
use std::time::SystemTime;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolOutcome};
use serde::Deserialize;
use serde_json::json;

use crate::{Team, TeamError, TeamEventKind, clip};

/// Characters kept per entry.
pub const ENTRY_MAX_CHARS: usize = 8_000;

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardEntry {
    pub text: String,
    /// The writer's name (`parent` for the top agent).
    pub by: String,
    pub at: SystemTime,
}

/// The board of one team.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Board {
    pub entries: BTreeMap<String, BoardEntry>,
}

impl Team {
    /// A copy of the board.
    pub fn board(&self) -> Board {
        self.lock().board.clone()
    }

    /// Writes `key` as `by`; returns the previous text. The text is capped
    /// and redacted; a new key past `[team] board_max_entries` is refused.
    pub fn board_write(
        &self,
        by: &str,
        key: &str,
        text: &str,
    ) -> Result<Option<String>, TeamError> {
        let key = key.trim();
        if key.is_empty() || key.chars().count() > 80 {
            return Err(TeamError::BadInput("key must be 1 to 80 characters".into()));
        }
        let (clean, _) = govrun_tools::secrets::redact(text);
        let text: String = clean.chars().take(ENTRY_MAX_CHARS).collect();
        let previous = {
            let mut s = self.lock();
            let max = self.policy.board_max_entries;
            if !s.board.entries.contains_key(key) && s.board.entries.len() >= max {
                return Err(TeamError::BadInput(format!(
                    "the board is full ({max} entries)"
                )));
            }
            s.board
                .entries
                .insert(
                    key.to_string(),
                    BoardEntry {
                        text,
                        by: by.to_string(),
                        at: SystemTime::now(),
                    },
                )
                .map(|e| e.text)
        };
        self.event(TeamEventKind::Board {
            key: key.to_string(),
            by: by.to_string(),
        });
        Ok(previous)
    }

    /// One entry.
    pub fn board_read(&self, key: &str) -> Option<BoardEntry> {
        self.lock().board.entries.get(key.trim()).cloned()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteInput {
    key: String,
    text: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    #[serde(default)]
    key: Option<String>,
}

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.input.clone()).map_err(|e| ToolError::BadInput(e.to_string()))
}

/// `board_write`.
pub struct BoardWriteTool {
    team: Team,
}

impl BoardWriteTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for BoardWriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "board_write".to_string(),
            description: "Write a note on the team board, which your parent and every subagent \
                          can read: findings, decisions, who is doing what. Writing a key again \
                          replaces it and returns the old text."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string"},
                    "text": {"type": "string"},
                },
                "required": ["key", "text"],
                "additionalProperties": false,
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: WriteInput = parse(call)?;
        Ok(crate::tools::quiet_intent(format!(
            "board_write: {}",
            clip(&input.key, 60)
        )))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: WriteInput = parse(call)?;
        let caller = self.team.caller();
        let previous = self
            .team
            .board_write(&caller.name, &input.key, &input.text)
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        let first = input.text.lines().next().unwrap_or("");
        self.team.record(
            caller.id,
            format!("board: {} = {}", input.key.trim(), clip(first, 200)),
        );
        let line = format!("board {} · written", input.key.trim());
        let text = match previous {
            Some(p) => format!("{line}\nprevious:\n{p}"),
            None => line.clone(),
        };
        Ok(crate::tools::quiet_outcome(text, line))
    }
}

/// `board_read`.
pub struct BoardReadTool {
    team: Team,
}

impl BoardReadTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for BoardReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "board_read".to_string(),
            description: "Read the team board: one entry by key, or without a key a list of \
                          every entry as key · writer · first line."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {"key": {"type": "string"}},
                "required": [],
                "additionalProperties": false,
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: ReadInput = parse(call)?;
        Ok(crate::tools::quiet_intent(format!(
            "board_read: {}",
            input.key.as_deref().unwrap_or("all")
        )))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: ReadInput = parse(call)?;
        let text = match input.key {
            Some(k) => match self.team.board_read(&k) {
                Some(e) => format!("{} · {}\n{}", k.trim(), e.by, e.text),
                None => format!("no entry {}", k.trim()),
            },
            None => {
                let board = self.team.board();
                if board.entries.is_empty() {
                    "the board is empty".to_string()
                } else {
                    board
                        .entries
                        .iter()
                        .map(|(k, e)| {
                            format!("{k} · {} · {}", e.by, e.text.lines().next().unwrap_or(""))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
        };
        let summary = format!("board_read · {} entries", self.team.board().entries.len());
        Ok(crate::tools::quiet_outcome(text, summary))
    }
}
