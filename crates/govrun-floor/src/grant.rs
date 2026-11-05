//! What a child agent may be given: never more than its parent holds.

use std::collections::BTreeSet;

use crate::{Category, Hit};

/// How strictly a task is governed. `Enforce` is the stricter one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    Observe,
    Enforce,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Observe => "observe",
            Mode::Enforce => "enforce",
        }
    }
}

/// The powers a task runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub mode: Mode,
    /// Tool names the task may call.
    pub tools: BTreeSet<String>,
    /// Spend limit in millionths of a dollar.
    pub budget_micro_usd: u64,
    /// Nesting level: 0 for the task the person started, 1 for its child.
    pub depth: u32,
}

/// `Ok` when `child` asks for no more than `parent` allows: no tool the
/// parent lacks, a mode at least as strict, a budget no larger, and a
/// depth below the parent's. Otherwise a [`Category::ChildEscalation`] hit
/// naming the first excess.
pub fn child_grant(parent: &Grant, child: &Grant) -> Result<(), Hit> {
    let extra: Vec<&str> = child
        .tools
        .difference(&parent.tools)
        .map(String::as_str)
        .collect();
    if !extra.is_empty() {
        return Err(Hit::new(
            Category::ChildEscalation,
            &format!(
                "child asks for tools the parent does not hold: {}",
                extra.join(", ")
            ),
        ));
    }
    if child.mode < parent.mode {
        return Err(Hit::new(
            Category::ChildEscalation,
            &format!(
                "child mode {} is looser than the parent's {}",
                child.mode.name(),
                parent.mode.name()
            ),
        ));
    }
    if child.budget_micro_usd > parent.budget_micro_usd {
        return Err(Hit::new(
            Category::ChildEscalation,
            &format!(
                "child budget ${} is larger than the parent's ${}",
                dollars(child.budget_micro_usd),
                dollars(parent.budget_micro_usd)
            ),
        ));
    }
    if child.depth <= parent.depth {
        return Err(Hit::new(
            Category::ChildEscalation,
            &format!(
                "child depth {} does not sit below the parent's {}",
                child.depth, parent.depth
            ),
        ));
    }
    Ok(())
}

fn dollars(micro: u64) -> String {
    format!("{}.{:02}", micro / 1_000_000, (micro % 1_000_000) / 10_000)
}
