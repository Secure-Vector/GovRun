//! `todo`: the agent's task list, kept in memory per toolbox.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::{Deserialize, Serialize};

use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TodoState {
    Open,
    Doing,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoItem {
    pub text: String,
    pub state: TodoState,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    items: Vec<TodoItem>,
}

pub struct TodoTool {
    limits: Arc<Limits>,
    items: Arc<Mutex<Vec<TodoItem>>>,
}

impl TodoTool {
    pub fn new(limits: Arc<Limits>, items: Arc<Mutex<Vec<TodoItem>>>) -> Self {
        Self { limits, items }
    }
}

/// The list as TOON: `todos[N]{id,status,text}`, ids 1-based in list order.
pub(crate) fn render(items: &[TodoItem]) -> String {
    let rows: Vec<serde_json::Value> = items
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let status = match t.state {
                TodoState::Open => "open",
                TodoState::Doing => "doing",
                TodoState::Done => "done",
            };
            serde_json::json!({ "id": i + 1, "status": status, "text": t.text })
        })
        .collect();
    let mut text = govrun_toon::to_toon(&serde_json::json!({ "todos": rows }));
    text.push('\n');
    text
}

fn counts(items: &[TodoItem]) -> String {
    let n = |s| items.iter().filter(|i| i.state == s).count();
    format!(
        "todo: {} items ({} doing, {} done)",
        items.len(),
        n(TodoState::Doing),
        n(TodoState::Done)
    )
}

#[async_trait]
impl Tool for TodoTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::todo(&self.limits)
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        Ok(Intent {
            kind: ToolKind::Todo,
            summary: counts(&input.items),
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let text = render(&input.items);
        let summary = counts(&input.items);
        if let Ok(mut items) = self.items.lock() {
            *items = input.items;
        }
        Ok(ToolOutcome::new(text, summary))
    }
}
