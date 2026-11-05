//! Plans: a graph of agent nodes run by the team. Workflow (a chain),
//! swarm (one worker per item plus a merge) and consensus (n voters plus a
//! judge) are shapes built on the same graph; the scheduler is one loop.
//!
//! Every node runs as a member through [`Team::spawn`]'s rules, so depth,
//! tools, budget and concurrency limits hold for plans as for single
//! children.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use govrun_agent::{AskView, NoteKind};
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolOutcome};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::queue::Queue;
use crate::{Mode, ParentView, SpawnExtra, SpawnInput, Status, Team, TeamError, clip};

/// What a node runs as.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    #[serde(default)]
    pub model: Option<String>,
    /// Empty: the read-only default set.
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub budget_micro_usd: Option<u64>,
    #[serde(default)]
    pub mode: Mode,
}

/// When a node with several deps may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Join {
    /// Every dep done.
    #[default]
    All,
    /// The first dep done; deps not yet started are skipped.
    Any,
}

/// One node of a plan.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub role: Role,
    /// Template: `{deps.<id>.text}`, `{deps.*.text}`, `{item}` and
    /// `{plan.goal}` are replaced; nothing else is.
    pub task: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub join: Join,
    /// Re-runs after a failure, each with the failure text appended.
    #[serde(default)]
    pub retries: u8,
    /// Enforce mode: an ask with this text before the node runs; Observe
    /// mode: a note.
    #[serde(default)]
    pub gate: Option<String>,
    /// `(node, max)`: when this node's text holds the token `REVISE`, run
    /// again from `node`, at most `max` times.
    #[serde(default)]
    pub loop_to: Option<(String, u8)>,
    /// Router: nodes this one may pick with `NEXT: <id>` in its text. A
    /// node named in some router's `next` runs only when picked.
    #[serde(default)]
    pub next: Vec<String>,
    /// How many picks this router may make in one run.
    #[serde(default)]
    pub max_hops: u8,
    /// Swarm worker: must lease paths before writing them.
    #[serde(default)]
    pub lease: bool,
}

impl Node {
    pub fn new(id: impl Into<String>, task: impl Into<String>) -> Node {
        Node {
            id: id.into(),
            role: Role::default(),
            task: task.into(),
            deps: Vec::new(),
            join: Join::All,
            retries: 0,
            gate: None,
            loop_to: None,
            next: Vec::new(),
            max_hops: 0,
            lease: false,
        }
    }

    pub fn after(mut self, deps: &[&str]) -> Node {
        self.deps = deps.iter().map(|d| d.to_string()).collect();
        self
    }

    pub fn role(mut self, role: Role) -> Node {
        self.role = role;
        self
    }
}

/// Where a plan came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PlanSource {
    /// The `plan` tool.
    #[default]
    Model,
    File(PathBuf),
}

/// A graph of nodes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub name: String,
    /// `{plan.goal}`; given at run time for a plan file.
    #[serde(default)]
    pub goal: String,
    pub nodes: Vec<Node>,
    /// The plan's budget, checked against the parent's share before the
    /// run and split evenly among nodes without a role budget. It is not a
    /// running total: a re-run node (retry, loop, route) gets its share
    /// again, each spawn still capped by the usual child share.
    #[serde(default)]
    pub budget_micro_usd: Option<u64>,
    /// Swarm items, pulled by `{item}` nodes as they start.
    #[serde(default)]
    pub items: Vec<String>,
    #[serde(skip)]
    pub source: PlanSource,
}

fn bad(msg: impl Into<String>) -> TeamError {
    TeamError::Plan(msg.into())
}

fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl Plan {
    pub fn new(name: impl Into<String>, nodes: Vec<Node>) -> Plan {
        Plan {
            name: name.into(),
            goal: String::new(),
            nodes,
            budget_micro_usd: None,
            items: Vec::new(),
            source: PlanSource::Model,
        }
    }

    /// Workflow: each stage runs after the one before it.
    pub fn chain(name: impl Into<String>, stages: Vec<Node>) -> Plan {
        let mut prev: Option<String> = None;
        let nodes = stages
            .into_iter()
            .map(|mut n| {
                if let Some(p) = prev.replace(n.id.clone()) {
                    n.deps = vec![p];
                }
                n
            })
            .collect();
        Plan::new(name, nodes)
    }

    /// Swarm: one worker per item (`worker-<n>`, each pulling its item
    /// from a shared queue as it starts), plus an optional merge node after
    /// every worker. Workers that may write must lease paths first.
    pub fn swarm(
        name: impl Into<String>,
        role: Role,
        task: &str,
        items: Vec<String>,
        merge: Option<Node>,
    ) -> Plan {
        let mut nodes: Vec<Node> = (1..=items.len())
            .map(|i| {
                let mut n = Node::new(format!("worker-{i}"), task).role(role.clone());
                // Every worker leases, whatever its tools (the defaults
                // included); `check_shape` refuses bash and session mode.
                n.lease = true;
                n
            })
            .collect();
        if let Some(mut m) = merge {
            m.deps = nodes.iter().map(|n| n.id.clone()).collect();
            nodes.push(m);
        }
        let mut plan = Plan::new(name, nodes);
        plan.items = items;
        plan
    }

    /// Consensus: `n` identical voters and a judge that reads all of them
    /// (its task may use `{deps.*.text}`).
    pub fn consensus(
        name: impl Into<String>,
        role: Role,
        task: &str,
        n: usize,
        judge: Node,
    ) -> Plan {
        let mut nodes: Vec<Node> = (1..=n)
            .map(|i| Node::new(format!("voter-{i}"), task).role(role.clone()))
            .collect();
        let mut judge = judge;
        judge.deps = nodes.iter().map(|v| v.id.clone()).collect();
        nodes.push(judge);
        Plan::new(name, nodes)
    }

    /// Reads a plan file (TOML, the same shape as the tool's JSON). Each
    /// problem names the node it is in.
    pub fn load(path: &Path) -> Result<Plan, TeamError> {
        let text = std::fs::read_to_string(path)?;
        let mut plan = Plan::parse_toml(&text)?;
        plan.source = PlanSource::File(path.to_path_buf());
        Ok(plan)
    }

    /// [`Plan::load`] from text.
    pub fn parse_toml(text: &str) -> Result<Plan, TeamError> {
        let mut top: toml::Table = toml::from_str(text).map_err(|e| bad(e.to_string()))?;
        let raw = match top.remove("nodes") {
            Some(toml::Value::Array(a)) => a,
            Some(_) => return Err(bad("nodes: expected a list of tables")),
            None => return Err(bad("nodes: missing")),
        };
        let mut nodes = Vec::with_capacity(raw.len());
        for (i, v) in raw.into_iter().enumerate() {
            let id = v
                .get("id")
                .and_then(|x| x.as_str())
                .map_or_else(|| format!("#{}", i + 1), str::to_string);
            let node: Node = v
                .try_into()
                .map_err(|e: toml::de::Error| bad(format!("node {id}: {}", e.message())))?;
            nodes.push(node);
        }
        top.insert("nodes".into(), toml::Value::Array(Vec::new()));
        let mut plan: Plan = toml::Value::Table(top)
            .try_into()
            .map_err(|e: toml::de::Error| bad(e.message().to_string()))?;
        plan.nodes = nodes;
        plan.check_shape()?;
        Ok(plan)
    }

    /// Everything that does not depend on the policy or the parent: ids,
    /// deps, cycles, loops, routes, templates, budgets.
    pub fn check_shape(&self) -> Result<(), TeamError> {
        if !plain_id(&self.name) {
            return Err(bad(format!(
                "plan name {:?}: use a-z, 0-9, - and _",
                self.name
            )));
        }
        if self.nodes.is_empty() {
            return Err(bad("a plan needs at least one node"));
        }
        let mut ids = HashSet::new();
        for n in &self.nodes {
            if !plain_id(&n.id) {
                return Err(bad(format!("node {:?}: use a-z, 0-9, - and _", n.id)));
            }
            if !ids.insert(n.id.as_str()) {
                return Err(bad(format!("node {}: id used twice", n.id)));
            }
            if n.task.trim().is_empty() {
                return Err(bad(format!("node {}: task is empty", n.id)));
            }
        }
        for n in &self.nodes {
            for d in &n.deps {
                if !ids.contains(d.as_str()) {
                    return Err(bad(format!("node {}: unknown dep {d}", n.id)));
                }
                if *d == n.id {
                    return Err(bad(format!("node {}: depends on itself", n.id)));
                }
            }
            for x in &n.next {
                if !ids.contains(x.as_str()) {
                    return Err(bad(format!("node {}: unknown next {x}", n.id)));
                }
            }
            if n.lease && n.role.tools.iter().any(|t| t == "bash") {
                return Err(bad(format!(
                    "node {}: a leased worker cannot have bash (it could write around its leases)",
                    n.id
                )));
            }
            if n.lease && n.role.mode == Mode::Session {
                return Err(bad(format!(
                    "node {}: a leased worker must run inline",
                    n.id
                )));
            }
            if !n.next.is_empty() && n.max_hops == 0 {
                return Err(bad(format!("node {}: a router needs max_hops", n.id)));
            }
            if let Some((target, _)) = &n.loop_to
                && *target != n.id
                && !self.upstream(&n.id).contains(target.as_str())
            {
                return Err(bad(format!(
                    "node {}: loop_to {target} is not upstream",
                    n.id
                )));
            }
            for r in template_deps(&n.task) {
                if r != "*" && !n.deps.contains(&r) {
                    return Err(bad(format!(
                        "node {}: {{deps.{r}.text}} names a node it does not depend on",
                        n.id
                    )));
                }
            }
        }
        let stuck = self.cycle();
        if !stuck.is_empty() {
            return Err(bad(format!("cycle through {}", stuck.join(", "))));
        }
        if let Some(total) = self.budget_micro_usd {
            let asked: u64 = self
                .nodes
                .iter()
                .filter_map(|n| n.role.budget_micro_usd)
                .sum();
            if asked > total {
                return Err(bad(format!(
                    "node budgets add up to {asked} micro-dollars, over the plan's {total}"
                )));
            }
        }
        Ok(())
    }

    /// Node ids left over by a topological sort (empty: no cycle).
    fn cycle(&self) -> Vec<String> {
        let mut indeg: HashMap<&str, usize> = self
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.deps.len()))
            .collect();
        let mut ready: Vec<&str> = indeg
            .iter()
            .filter(|(_, d)| **d == 0)
            .map(|(k, _)| *k)
            .collect();
        while let Some(id) = ready.pop() {
            for n in self.nodes.iter().filter(|n| n.deps.iter().any(|d| d == id)) {
                let d = indeg.get_mut(n.id.as_str()).expect("known node");
                *d -= 1;
                if *d == 0 {
                    ready.push(n.id.as_str());
                }
            }
            indeg.remove(id);
        }
        let mut left: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| indeg.contains_key(n.id.as_str()))
            .map(|n| n.id.clone())
            .collect();
        left.sort();
        left
    }

    /// Every node `id` depends on, directly or not.
    fn upstream(&self, id: &str) -> HashSet<&str> {
        let mut seen = HashSet::new();
        let mut todo = vec![id];
        while let Some(x) = todo.pop() {
            if let Some(n) = self.nodes.iter().find(|n| n.id == x) {
                for d in &n.deps {
                    if seen.insert(d.as_str()) {
                        todo.push(d.as_str());
                    }
                }
            }
        }
        seen
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    /// `i` and every node downstream of it.
    fn downstream(&self, i: usize) -> Vec<usize> {
        let mut out = vec![i];
        let mut k = 0;
        while k < out.len() {
            let id = self.nodes[out[k]].id.clone();
            for (j, n) in self.nodes.iter().enumerate() {
                if n.deps.contains(&id) && !out.contains(&j) {
                    out.push(j);
                }
            }
            k += 1;
        }
        out
    }
}

/// The `deps.<id>` names a template uses.
fn template_deps(task: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = task;
    while let Some(i) = rest.find("{deps.") {
        let tail = &rest[i + 6..];
        match tail.find(".text}") {
            Some(j) if !tail[..j].contains(['{', '}', ' ']) => {
                out.push(tail[..j].to_string());
                rest = &tail[j + 6..];
            }
            _ => rest = tail,
        }
    }
    out
}

/// Fills a node's task, in one pass.
fn render(task: &str, deps: &[(String, String)], item: Option<&str>, goal: &str) -> String {
    let mut out = String::with_capacity(task.len());
    let mut rest = task;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let mut done = false;
        if let Some(t) = tail.strip_prefix("{deps.")
            && let Some(j) = t.find(".text}")
        {
            let key = &t[..j];
            if key == "*" {
                let all: Vec<String> = deps.iter().map(|(id, x)| format!("## {id}\n{x}")).collect();
                out.push_str(&all.join("\n\n"));
                rest = &t[j + 6..];
                done = true;
            } else if let Some((_, x)) = deps.iter().find(|(id, _)| id == key) {
                out.push_str(x);
                rest = &t[j + 6..];
                done = true;
            }
        } else if let (Some(t), Some(item)) = (tail.strip_prefix("{item}"), item) {
            out.push_str(item);
            rest = t;
            done = true;
        } else if let Some(t) = tail.strip_prefix("{plan.goal}") {
            out.push_str(goal);
            rest = t;
            done = true;
        }
        if !done {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// True when `text` holds `word` as a whole token.
fn has_token(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| w == word)
}

/// The node a router's text picks: the first `NEXT: <id>` naming one of
/// `candidates`.
fn picked<'a>(text: &str, candidates: &'a [String]) -> Option<&'a String> {
    let mut rest = text;
    while let Some(i) = rest.find("NEXT:") {
        let after = rest[i + 5..].trim_start();
        let id: String = after
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-' || *c == '_')
            .collect();
        if let Some(c) = candidates.iter().find(|c| **c == id) {
            return Some(c);
        }
        rest = &rest[i + 5..];
    }
    None
}

/// A run of a plan.
#[derive(Debug, Clone)]
pub struct PlanRun {
    pub id: Uuid,
    pub plan: Plan,
    /// Node id and member, in start order (a re-run node appears again).
    pub members: Vec<(String, Uuid)>,
    pub status: Status,
    pub started: SystemTime,
    pub finished: Option<SystemTime>,
    pub cost_micro_usd: u64,
    pub tokens_in: u64,
    pub retries: u32,
    /// Each node's last text, in plan order (nodes that never ran absent).
    pub outputs: Vec<(String, String)>,
    /// Why the run failed, when it did.
    pub error: Option<String>,
}

impl PlanRun {
    /// `plan review-loop · done · 3 nodes · 1 retry · 74k in · $0.11`.
    pub fn line(&self) -> String {
        let retries = if self.retries == 1 {
            "retry"
        } else {
            "retries"
        };
        format!(
            "plan {} · {} · {} nodes · {} {retries} · {} in · ${:.2}",
            self.plan.name,
            self.status.word(),
            self.plan.nodes.len(),
            self.retries,
            govrun_core::tokens_k(self.tokens_in),
            self.cost_micro_usd as f64 / 1_000_000.0,
        )
    }

    /// Each node's text under `## <id>`, then [`PlanRun::line`].
    pub fn render(&self) -> String {
        let mut parts: Vec<String> = self
            .outputs
            .iter()
            .map(|(id, text)| format!("## {id}\n{}", text.trim()))
            .collect();
        if let Some(e) = &self.error {
            parts.push(format!("error: {e}"));
        }
        parts.push(self.line());
        parts.join("\n\n")
    }
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    Waiting,
    Running(Uuid),
    Done(String),
    Failed(String),
    Skipped,
}

/// The token a node's text uses to ask for another round of its loop.
pub const REVISE: &str = "REVISE";

impl Team {
    /// Runs `plan` under the calling agent (the turn in progress, or the
    /// top agent the team is bound to).
    pub async fn run_plan(
        &self,
        plan: Plan,
        cancel: CancellationToken,
    ) -> Result<PlanRun, TeamError> {
        let parent = self.parent_view(govrun_agent::scope::current());
        self.run_plan_as(plan, &parent, cancel).await
    }

    /// Loads `.govrun/plans/<name>.toml` (or any path) and runs it with
    /// `goal` as `{plan.goal}`.
    pub async fn run_plan_file(
        &self,
        path: &Path,
        goal: &str,
        cancel: CancellationToken,
    ) -> Result<PlanRun, TeamError> {
        let mut plan = Plan::load(path)?;
        plan.goal = goal.to_string();
        self.run_plan(plan, cancel).await
    }

    /// The largest budget a plan (or child) under `parent` may get now.
    pub(crate) fn share_for(&self, parent: &ParentView) -> Option<u64> {
        let s = self.lock();
        let remaining = parent.budget_remaining?;
        let held: u64 = s
            .slots
            .iter()
            .filter(|x| x.member.parent == Some(parent.id) && x.member.status.is_live())
            .filter_map(|x| x.budget)
            .sum();
        let spent = s.spent.get(&parent.id).copied().unwrap_or(0);
        let left = remaining.saturating_sub(held).saturating_sub(spent);
        Some((u128::from(left) * u128::from(self.policy.child_budget_pct) / 100) as u64)
    }

    /// [`Team::run_plan`] under an explicit parent.
    pub async fn run_plan_as(
        &self,
        mut plan: Plan,
        parent: &ParentView,
        cancel: CancellationToken,
    ) -> Result<PlanRun, TeamError> {
        if !self.policy.enabled {
            return Err(TeamError::Disabled);
        }
        plan.check_shape()?;
        let max_nodes = self.policy.max_nodes;
        if plan.nodes.len() > max_nodes {
            return Err(bad(format!(
                "{} nodes, the limit is {max_nodes}",
                plan.nodes.len()
            )));
        }
        let share = self.share_for(parent);
        let budget = match (plan.budget_micro_usd, share) {
            (Some(b), Some(s)) if b > s => {
                return Err(TeamError::PlanBudget { asked: b, share: s });
            }
            (Some(b), _) => Some(b),
            (None, s) => s,
        };
        plan.budget_micro_usd = budget;
        if parent.depth.saturating_add(1) > self.policy.max_depth {
            return Err(TeamError::TooDeep {
                depth: parent.depth.saturating_add(1),
                max: self.policy.max_depth,
            });
        }

        let run_id = Uuid::new_v4();
        let n = plan.nodes.len();
        let per_node = budget.map(|b| b / n as u64);
        let parent = ParentView {
            cancel: cancel.clone(),
            ..parent.clone()
        };
        let queue = Queue::new(plan.items.clone());
        let routed: HashSet<usize> = plan
            .nodes
            .iter()
            .flat_map(|x| x.next.iter())
            .filter_map(|id| plan.index(id))
            .collect();
        let mut state = vec![State::Waiting; n];
        let mut attempts = vec![0u8; n];
        let mut failure: Vec<Option<String>> = vec![None; n];
        let mut loops: HashMap<usize, u8> = HashMap::new();
        let mut hops: HashMap<usize, u8> = HashMap::new();
        let mut chosen: HashSet<usize> = HashSet::new();
        let mut run = PlanRun {
            id: run_id,
            plan: plan.clone(),
            members: Vec::new(),
            status: Status::Running,
            started: SystemTime::now(),
            finished: None,
            cost_micro_usd: 0,
            tokens_in: 0,
            retries: 0,
            outputs: Vec::new(),
            error: None,
        };
        let observer = parent.observer.clone();
        observer.note(
            NoteKind::Guide,
            &format!("plan {} · {n} nodes · started", plan.name),
        );
        let mut failed = false;
        let mut cancelled = false;
        // The item each `{item}` node pulled, kept for its re-runs.
        let mut items: Vec<Option<String>> = vec![None; n];
        // A ready node found no room this pass.
        let mut blocked;
        // No room and nothing else that could free some.
        let mut stalled = false;
        let above = self.ancestors(parent.id);
        // Registered in `plan_waiters` while blocked with nothing running.
        // Dropped (and so deregistered) however the run ends: returned,
        // panicked, or its future dropped.
        let mut waiting: Option<WaitGuard> = None;

        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            // Finished members.
            for i in 0..n {
                let State::Running(id) = state[i] else {
                    continue;
                };
                let Some(m) = self.get(&id.to_string()) else {
                    continue;
                };
                if m.status.is_live() {
                    continue;
                }
                let text = m
                    .result
                    .as_ref()
                    .map(|r| r.text.clone())
                    .unwrap_or_default();
                let node = &plan.nodes[i];
                if m.status == Status::Done {
                    state[i] = State::Done(text.clone());
                    failure[i] = None;
                    if let Some((target, max)) = &node.loop_to
                        && has_token(&text, REVISE)
                        && loops.get(&i).copied().unwrap_or(0) < *max
                        && let Some(t) = plan.index(target)
                    {
                        *loops.entry(i).or_insert(0) += 1;
                        for j in plan.downstream(t) {
                            if !matches!(state[j], State::Running(_)) {
                                state[j] = State::Waiting;
                            }
                        }
                    }
                    if !node.next.is_empty()
                        && let Some(pick) = picked(&text, &node.next)
                        && hops.get(&i).copied().unwrap_or(0) < node.max_hops
                        && let Some(j) = plan.index(pick)
                    {
                        *hops.entry(i).or_insert(0) += 1;
                        chosen.insert(j);
                        if !matches!(state[j], State::Running(_)) {
                            state[j] = State::Waiting;
                        }
                    }
                } else if cancelled || cancel.is_cancelled() {
                    state[i] = State::Failed(text);
                } else if attempts[i] < node.retries {
                    attempts[i] += 1;
                    run.retries += 1;
                    failure[i] = Some(text);
                    state[i] = State::Waiting;
                } else {
                    state[i] = State::Failed(text);
                    failed = true;
                    run.error
                        .get_or_insert_with(|| format!("node {} failed", node.id));
                }
            }

            if cancel.is_cancelled() && !cancelled {
                cancelled = true;
                let live: Vec<Uuid> = state
                    .iter()
                    .filter_map(|s| match s {
                        State::Running(id) => Some(*id),
                        _ => None,
                    })
                    .collect();
                self.stop_ids(&live);
            }

            // Start what is ready.
            blocked = false;
            if !failed && !cancelled {
                for i in 0..n {
                    if state[i] != State::Waiting {
                        continue;
                    }
                    let node = &plan.nodes[i];
                    let deps: Vec<usize> = node.deps.iter().filter_map(|d| plan.index(d)).collect();
                    let done = |j: &usize| matches!(state[*j], State::Done(_));
                    let ready = if routed.contains(&i) {
                        chosen.contains(&i)
                    } else {
                        match node.join {
                            Join::All => deps.iter().all(done),
                            Join::Any => deps.is_empty() || deps.iter().any(done),
                        }
                    };
                    if !ready {
                        continue;
                    }
                    if self.running() >= self.policy.max_concurrent {
                        blocked = true;
                        break;
                    }
                    chosen.remove(&i);
                    if node.join == Join::Any {
                        for j in &deps {
                            if state[*j] == State::Waiting {
                                state[*j] = State::Skipped;
                            }
                        }
                    }
                    if let Some(text) = &node.gate
                        && !self
                            .pass_gate(&plan.name, node, text, &parent, &cancel)
                            .await
                    {
                        state[i] = State::Failed(format!("declined at the gate: {text}"));
                        failed = true;
                        run.error.get_or_insert_with(|| {
                            format!("node {} declined at the gate", node.id)
                        });
                        break;
                    }
                    let dep_texts: Vec<(String, String)> = node
                        .deps
                        .iter()
                        .filter_map(|d| {
                            let j = plan.index(d)?;
                            match &state[j] {
                                State::Done(t) => Some((d.clone(), t.clone())),
                                _ => None,
                            }
                        })
                        .collect();
                    if node.task.contains("{item}") && items[i].is_none() {
                        items[i] = queue.pull();
                    }
                    let item = items[i].clone();
                    let mut task = render(&node.task, &dep_texts, item.as_deref(), &plan.goal);
                    if let Some(f) = &failure[i] {
                        task.push_str(&format!("\n\nThe previous attempt failed:\n{f}"));
                    }
                    let budget = node.role.budget_micro_usd.or(per_node);
                    let input = SpawnInput {
                        task,
                        name: None,
                        model: node.role.model.clone(),
                        tools: (!node.role.tools.is_empty()).then(|| node.role.tools.clone()),
                        budget_usd: budget.map(|b| b as f64 / 1_000_000.0),
                        mode: Some(node.role.mode),
                        wait: None,
                    };
                    let extra = SpawnExtra {
                        name: Some(format!("{}/{}", plan.name, node.id)),
                        plan_run: Some(run_id),
                        lease: node.lease,
                        ..SpawnExtra::default()
                    };
                    match self.spawn_with(input, &parent, extra) {
                        Ok(m) => {
                            state[i] = State::Running(m.id);
                            run.members.push((node.id.clone(), m.id));
                        }
                        Err(TeamError::TooMany { .. }) => {
                            blocked = true;
                            break;
                        }
                        Err(e) => {
                            state[i] = State::Failed(e.to_string());
                            failed = true;
                            run.error
                                .get_or_insert_with(|| format!("node {}: {e}", node.id));
                            break;
                        }
                    }
                }
            }

            let running = state.iter().any(|s| matches!(s, State::Running(_)));
            if !running {
                if !blocked {
                    break;
                }
                // Full, but members outside this plan's own line may free a
                // place; the agents above it wait on it and never will, nor
                // will agents whose own plans wait the same way.
                if waiting.is_none() {
                    waiting = Some(WaitGuard::new(self, parent.id));
                }
                if self.live_except(&self.stuck_line(&above)) == 0 {
                    stalled = true;
                    break;
                }
            } else {
                waiting = None;
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = cancel.cancelled(), if !cancelled => {}
            }
        }

        drop(waiting);
        for s in state.iter_mut() {
            if *s == State::Waiting {
                *s = State::Skipped;
            }
        }
        for (i, node) in plan.nodes.iter().enumerate() {
            if let State::Done(t) | State::Failed(t) = &state[i] {
                run.outputs.push((node.id.clone(), t.clone()));
            }
        }
        for (_, id) in &run.members {
            if let Some(m) = self.get(&id.to_string()) {
                run.cost_micro_usd += m.cost_micro_usd;
                run.tokens_in += m.tokens_in;
            }
        }
        let ids: Vec<Uuid> = run.members.iter().map(|(_, id)| *id).collect();
        self.collect(&ids);
        if stalled && !cancelled {
            failed = true;
            let why = format!(
                "no room to start a node: {} members are running, the limit is {}",
                self.running(),
                self.policy.max_concurrent
            );
            run.error = Some(if run.members.is_empty() {
                format!("no capacity: nothing of this plan could start; {why}")
            } else {
                format!("no capacity: {why}")
            });
        }
        self.lock().ended_runs.insert(run_id);
        run.status = if cancelled {
            Status::Stopped
        } else if failed {
            Status::Failed
        } else {
            Status::Done
        };
        run.finished = Some(SystemTime::now());
        observer.note(
            NoteKind::Guide,
            &format!(
                "plan {} · {} · ${:.2}",
                plan.name,
                run.status.word(),
                run.cost_micro_usd as f64 / 1_000_000.0
            ),
        );
        Ok(run)
    }

    /// `id` and every agent above it.
    pub(crate) fn ancestors(&self, id: Uuid) -> Vec<Uuid> {
        let s = self.lock();
        let mut out = vec![id];
        let mut at = id;
        while let Some(p) = s
            .slots
            .iter()
            .find(|x| x.member.id == at)
            .and_then(|x| x.member.parent)
        {
            if out.contains(&p) {
                break;
            }
            out.push(p);
            at = p;
        }
        out
    }

    /// Agents that cannot free a place for a blocked plan: its own line,
    /// every agent whose plan is blocked too, and their lines.
    fn stuck_line(&self, above: &[Uuid]) -> Vec<Uuid> {
        let waiters: Vec<Uuid> = self.lock().plan_waiters.keys().copied().collect();
        let mut out = above.to_vec();
        for w in waiters {
            out.extend(self.ancestors(w));
        }
        out
    }

    fn unwait(&self, id: Uuid) {
        {
            let mut s = self.lock();
            if let Some(n) = s.plan_waiters.get_mut(&id) {
                *n -= 1;
                if *n == 0 {
                    s.plan_waiters.remove(&id);
                }
            }
        }
        self.changed.notify_waiters();
    }

    /// Live members not in `skip`.
    pub(crate) fn live_except(&self, skip: &[Uuid]) -> usize {
        self.lock()
            .slots
            .iter()
            .filter(|x| x.member.status.is_live() && !skip.contains(&x.member.id))
            .count()
    }

    /// Enforce mode: raises an ask and waits for the answer; Observe mode:
    /// writes a note and passes.
    async fn pass_gate(
        &self,
        plan: &str,
        node: &Node,
        text: &str,
        parent: &ParentView,
        cancel: &CancellationToken,
    ) -> bool {
        let enforced = parent
            .gate
            .as_ref()
            .is_some_and(|g| g.mode() == govrun_govern::Mode::Enforce);
        let label = format!("{plan}/{}", node.id);
        if !enforced {
            parent
                .observer
                .note(NoteKind::Guide, &format!("{label} · gate: {text}"));
            return true;
        }
        let ask_id = format!("plan-gate-{}", Uuid::new_v4());
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.lock().plan_asks.insert(ask_id.clone(), tx);
        parent.observer.ask(AskView {
            ask_id: ask_id.clone(),
            subject: String::new(),
            tool: "plan".to_string(),
            summary: format!("{label}: {text}"),
            reason: Some("plan gate".to_string()),
            decision: None,
        });
        tokio::select! {
            a = rx => a.unwrap_or(false),
            _ = cancel.cancelled() => {
                self.lock().plan_asks.remove(&ask_id);
                false
            }
        }
    }
}

/// A blocked plan's entry in `plan_waiters`, removed on drop.
struct WaitGuard {
    team: Team,
    id: Uuid,
}

impl WaitGuard {
    fn new(team: &Team, id: Uuid) -> Self {
        *team.lock().plan_waiters.entry(id).or_insert(0) += 1;
        team.changed.notify_waiters();
        Self {
            team: team.clone(),
            id,
        }
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        self.team.unwait(self.id);
    }
}

/// `plan`: the model writes a plan as JSON and the team runs it.
pub struct PlanTool {
    team: Team,
}

impl PlanTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

fn plan_input(call: &ToolCall) -> Result<(Plan, bool), ToolError> {
    let mut v: Value = call.input.clone();
    let wait = v
        .as_object_mut()
        .and_then(|o| o.remove("wait"))
        .and_then(|w| w.as_bool())
        .unwrap_or(true);
    let plan: Plan = serde_json::from_value(v).map_err(|e| ToolError::BadInput(e.to_string()))?;
    Ok((plan, wait))
}

#[async_trait]
impl Tool for PlanTool {
    fn spec(&self) -> ToolSpec {
        let p = self.team.policy();
        let description = format!(
            "Run a plan: a graph of subagent nodes. Each node has an id, a task, and deps (ids \
             it waits for); a task may quote a dep's answer as {{deps.<id>.text}} or all deps' \
             answers as {{deps.*.text}}. A chain of nodes is a workflow; one node per item with \
             {{item}} in its task, listed in items, is a swarm; several voters and a judge is a \
             consensus. Options per node: join (all or any), retries, gate (a question for the \
             user first), loop_to [node, max] (repeat from node while the answer says REVISE), \
             next and max_hops (route with NEXT: <id>). At most {} nodes; each node's answer \
             comes back under ## <id>.",
            p.max_nodes
        );
        let node = json!({
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "task": {"type": "string"},
                "deps": {"type": "array", "items": {"type": "string"}},
                "join": {"type": "string", "enum": ["all", "any"]},
                "retries": {"type": "integer", "minimum": 0},
                "gate": {"type": "string"},
                "loop_to": {"type": "array", "prefixItems": [{"type": "string"}, {"type": "integer"}]},
                "next": {"type": "array", "items": {"type": "string"}},
                "max_hops": {"type": "integer", "minimum": 0},
                "lease": {"type": "boolean"},
                "role": {"type": "object", "properties": {
                    "model": {"type": "string"},
                    "tools": {"type": "array", "items": {"type": "string"}},
                    "budget_micro_usd": {"type": "integer", "minimum": 1},
                    "mode": {"type": "string", "enum": ["inline", "session"]},
                }},
            },
            "required": ["id", "task"],
        });
        ToolSpec {
            name: "plan".to_string(),
            description,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "a-z, 0-9, - and _"},
                    "goal": {"type": "string"},
                    "nodes": {"type": "array", "items": node},
                    "items": {"type": "array", "items": {"type": "string"}},
                    "budget_micro_usd": {"type": "integer", "minimum": 1},
                    "wait": {"type": "boolean"},
                },
                "required": ["name", "nodes"],
                "additionalProperties": false,
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let (plan, _) = plan_input(call)?;
        Ok(crate::tools::quiet_intent(format!(
            "plan {} · {} nodes",
            clip(&plan.name, 40),
            plan.nodes.len()
        )))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let (plan, wait) = plan_input(call)?;
        let parent = self.team.parent_view(govrun_agent::scope::current());
        if !wait {
            let name = plan.name.clone();
            plan.check_shape()
                .map_err(|e| ToolError::BadInput(e.to_string()))?;
            let team = self.team.clone();
            let cancel = parent.cancel.clone();
            tokio::spawn(async move {
                let _ = team.run_plan_as(plan, &parent, cancel).await;
            });
            let line = format!("plan {name} · started · use agent_wait to collect");
            return Ok(crate::tools::quiet_outcome(line.clone(), line));
        }
        let cancel = parent.cancel.clone();
        let run = self
            .team
            .run_plan_as(plan, &parent, cancel)
            .await
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        Ok(crate::tools::quiet_outcome(run.render(), run.line()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_fill_known_names_only() {
        let deps = vec![
            ("a".to_string(), "A!".to_string()),
            ("b".to_string(), "B!".to_string()),
        ];
        assert_eq!(
            render(
                "x {deps.a.text} {item} {plan.goal} {other} {deps.zz.text}",
                &deps,
                Some("it"),
                "g"
            ),
            "x A! it g {other} {deps.zz.text}"
        );
        assert_eq!(
            render("{deps.*.text}", &deps, None, ""),
            "## a\nA!\n\n## b\nB!"
        );
        assert_eq!(render("{item}", &deps, None, ""), "{item}");
    }

    #[test]
    fn tokens_and_routes() {
        assert!(has_token("please REVISE the tests", REVISE));
        assert!(!has_token("REVISED", REVISE));
        let c = vec!["fix".to_string(), "ship".to_string()];
        assert_eq!(
            picked("NEXT: nope\nNEXT: ship", &c).map(String::as_str),
            Some("ship")
        );
        assert_eq!(picked("next: fix", &c), None);
    }
}
