//! Path leases for swarm workers: a worker that will write a file leases
//! it first, so two workers never edit the same file at once. A lease ends
//! when its holder finishes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolOutcome, Toolbox};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::Team;

/// Who holds each leased path. Clones share the map.
#[derive(Debug, Clone, Default)]
pub struct Leases {
    held: Arc<Mutex<HashMap<PathBuf, (Uuid, String)>>>,
}

impl Leases {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, (Uuid, String)>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Leases every path to `member`, or none of them: the error names the
    /// first path another member holds, and its holder.
    pub fn lease(&self, member: Uuid, name: &str, paths: &[PathBuf]) -> Result<(), String> {
        let mut held = self.lock();
        for p in paths {
            if let Some((id, holder)) = held.get(p)
                && *id != member
            {
                return Err(format!("{} is leased by {holder}", p.display()));
            }
        }
        for p in paths {
            held.insert(p.clone(), (member, name.to_string()));
        }
        Ok(())
    }

    /// The holder of `path`.
    pub fn holder(&self, path: &Path) -> Option<(Uuid, String)> {
        self.lock().get(path).cloned()
    }

    /// Ends every lease `member` holds; returns the paths.
    pub fn release(&self, member: Uuid) -> Vec<PathBuf> {
        let mut held = self.lock();
        let gone: Vec<PathBuf> = held
            .iter()
            .filter(|(_, (id, _))| *id == member)
            .map(|(p, _)| p.clone())
            .collect();
        for p in &gone {
            held.remove(p);
        }
        gone
    }
}

impl Team {
    /// The team's path leases.
    pub fn leases(&self) -> Leases {
        self.lock().leases.clone()
    }
}

/// The member a lease-checked toolbox belongs to.
#[derive(Debug, Clone)]
pub struct LeaseScope {
    pub leases: Leases,
    pub member: Uuid,
    pub name: String,
}

/// The tools that write files; a leased worker's copies check the lease.
pub const WRITE_TOOLS: [&str; 3] = ["write", "edit", "patch"];

/// `name` from `base`, refusing any path the member has not leased.
pub(crate) struct LeasedTool {
    base: Toolbox,
    name: &'static str,
    scope: LeaseScope,
}

impl LeasedTool {
    pub(crate) fn wrap(toolbox: Toolbox, scope: &LeaseScope) -> Toolbox {
        let base = toolbox.clone();
        WRITE_TOOLS
            .iter()
            .filter(|n| base.get(n).is_some())
            .fold(toolbox, |tb, n| {
                tb.with_tool(Arc::new(LeasedTool {
                    base: base.clone(),
                    name: n,
                    scope: scope.clone(),
                }))
            })
    }

    fn inner(&self) -> Result<&dyn Tool, ToolError> {
        self.base
            .get(self.name)
            .ok_or_else(|| ToolError::BadInput(format!("unknown tool: {}", self.name)))
    }
}

#[async_trait]
impl Tool for LeasedTool {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.inner().map(|t| t.spec()).unwrap_or(ToolSpec {
            name: self.name.to_string(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            cache: true,
        });
        spec.description
            .push_str(" In a swarm, lease each path with agent_lease before changing it.");
        spec
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let intent = self.inner()?.intent(call, fence)?;
        for p in &intent.paths {
            let key = govrun_govern::normalize(p);
            match self.scope.leases.holder(&key) {
                Some((id, _)) if id == self.scope.member => {}
                Some((_, holder)) => {
                    return Err(ToolError::BadInput(format!(
                        "{} is leased by {holder}",
                        p.display()
                    )));
                }
                None => {
                    return Err(ToolError::BadInput(format!(
                        "lease {} with agent_lease before changing it",
                        p.display()
                    )));
                }
            }
        }
        Ok(intent)
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        self.inner()?.run(call, cx).await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseInput {
    paths: Vec<String>,
}

/// `agent_lease`: given to swarm workers only.
pub struct LeaseTool {
    team: Team,
    scope: LeaseScope,
}

impl LeaseTool {
    pub fn new(team: Team, scope: LeaseScope) -> Self {
        Self { team, scope }
    }
}

#[async_trait]
impl Tool for LeaseTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_lease".to_string(),
            description: "Lease files before you change them. Other workers of this swarm \
                          cannot change a file you hold; your leases end when you finish. \
                          If a file is held, the answer names the worker holding it."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "Paths relative to the workspace."},
                },
                "required": ["paths"],
                "additionalProperties": false,
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: LeaseInput = serde_json::from_value(call.input.clone())
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        Ok(crate::tools::quiet_intent(format!(
            "agent_lease: {}",
            crate::clip(&input.paths.join(", "), 80)
        )))
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: LeaseInput = serde_json::from_value(call.input.clone())
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        if input.paths.is_empty() {
            return Err(ToolError::BadInput("no paths".into()));
        }
        let ws = cx.fence.workspace();
        let paths: Vec<PathBuf> = input
            .paths
            .iter()
            .map(|p| govrun_govern::normalize(&ws.join(p)))
            .collect();
        self.scope
            .leases
            .lease(self.scope.member, &self.scope.name, &paths)
            .map_err(ToolError::BadInput)?;
        for p in &input.paths {
            self.team.event(crate::TeamEventKind::Lease {
                path: p.clone(),
                by: self.scope.name.clone(),
            });
        }
        let line = format!("leased {}", input.paths.join(", "));
        Ok(crate::tools::quiet_outcome(line.clone(), line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_path_names_its_holder_until_released() {
        let l = Leases::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let p = vec![PathBuf::from("/w/x.rs")];
        l.lease(a, "s/worker-1", &p).unwrap();
        l.lease(a, "s/worker-1", &p).unwrap();
        assert_eq!(
            l.lease(b, "s/worker-2", &p).unwrap_err(),
            "/w/x.rs is leased by s/worker-1"
        );
        assert_eq!(l.release(a), p);
        l.lease(b, "s/worker-2", &p).unwrap();
    }
}
