//! Handoff: a member passes its work to a new sibling and ends. The new
//! member takes the caller's place in the tree (same parent, same level)
//! and what is left of its budget.

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolOutcome};
use serde::Deserialize;
use serde_json::json;

use crate::{Team, TeamError, clip};

/// Whether the new member gets a summary of the caller's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandoffContext {
    #[default]
    Summary,
    None,
}

/// A handoff the caller asked for; carried out when the caller's turn ends.
#[derive(Debug, Clone)]
pub(crate) struct HandoffRequest {
    pub(crate) to_name: String,
    pub(crate) task: String,
    pub(crate) context: HandoffContext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffInput {
    #[serde(default)]
    to_name: Option<String>,
    task: String,
    #[serde(default)]
    context: HandoffContext,
}

impl Team {
    /// Records a handoff for member `from` and stops it; the new sibling
    /// starts once `from` has ended. Returns the new member's name.
    pub(crate) fn request_handoff(
        &self,
        from: uuid::Uuid,
        to_name: Option<&str>,
        task: &str,
        context: HandoffContext,
    ) -> Result<String, TeamError> {
        if from == self.root_task {
            return Err(TeamError::BadInput(
                "the top agent has no parent to hand off under".into(),
            ));
        }
        if task.trim().is_empty() {
            return Err(TeamError::BadInput("task is empty".into()));
        }
        let name = {
            let mut s = self.lock();
            if !s
                .slots
                .iter()
                .any(|x| x.member.id == from && x.member.status.is_live())
            {
                return Err(TeamError::NotFound(from.to_string()));
            }
            if s.handoff.contains_key(&from) {
                return Err(TeamError::BadInput("a handoff is already pending".into()));
            }
            // Counted along the chain of successors, not across the team.
            if s.chain.get(&from).copied().unwrap_or(0) >= self.policy.max_handoffs {
                return Err(TeamError::TooManyHandoffs {
                    max: self.policy.max_handoffs,
                });
            }
            let prefix = to_name.unwrap_or("agent");
            let name = crate::next_in(&mut s, prefix);
            s.handoff.insert(
                from,
                HandoffRequest {
                    to_name: name.clone(),
                    task: task.to_string(),
                    context,
                },
            );
            name
        };
        self.stop_ids(&[from]);
        Ok(name)
    }
}

/// `agent_handoff`.
pub struct HandoffTool {
    team: Team,
}

impl HandoffTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for HandoffTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_handoff".to_string(),
            description: "Hand your work to a new subagent and stop. It takes your place under \
                          your parent with what is left of your budget. With context \
                          \"summary\" (default) it gets a summary of what you did; with \
                          \"none\" only the task."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to_name": {"type": "string", "description": "A short role word for the new subagent."},
                    "task": {"type": "string"},
                    "context": {"type": "string", "enum": ["summary", "none"]},
                },
                "required": ["task"],
                "additionalProperties": false,
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: HandoffInput = serde_json::from_value(call.input.clone())
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        Ok(crate::tools::quiet_intent(format!(
            "agent_handoff: {}",
            clip(&input.task, 80)
        )))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: HandoffInput = serde_json::from_value(call.input.clone())
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        let caller = self.team.caller();
        let name = self
            .team
            .request_handoff(
                caller.id,
                input.to_name.as_deref(),
                &input.task,
                input.context,
            )
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        let line = format!("handing off to {name}");
        Ok(crate::tools::quiet_outcome(line.clone(), line))
    }
}
