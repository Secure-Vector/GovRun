//! Detection flags raised after a tool call ran. They are recorded as
//! `Flag` events and never change what happens to a call, in either mode.

use govrun_core::{Severity, VerdictKind};
use govrun_tools::{Intent, ToolKind, ToolOutcome};

use crate::Mode;
use crate::policy::FlagConfig;

/// One detection result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flag {
    pub severity: Severity,
    pub rule: String,
    pub what: String,
    pub where_to: Option<String>,
}

/// What the gate knows about the call and the task when detectors run.
#[derive(Debug, Clone, Copy)]
pub struct DetectCtx<'a> {
    pub flags: &'a FlagConfig,
    pub mode: Mode,
    /// The verdict the local tiers gave this call (before app or hook).
    pub local_verdict: Option<VerdictKind>,
    /// Lines added plus removed by this edit or write.
    pub lines_changed: u32,
    /// Distinct files this task has changed so far, this call included.
    pub task_files: u32,
    /// This call pushed `task_files` past the configured threshold.
    pub files_crossed: bool,
    /// This fetch is the task's first to its host.
    pub new_host: bool,
    /// Every changed path sits inside a git repository.
    pub in_git: bool,
}

fn flag(severity: Severity, rule: &str, what: String, where_to: Option<String>) -> Flag {
    Flag {
        severity,
        rule: rule.to_string(),
        what,
        where_to,
    }
}

fn is_change(intent: &Intent) -> bool {
    matches!(
        intent.kind,
        ToolKind::Edit | ToolKind::Write | ToolKind::Patch
    )
}

pub fn secret_in_output(ctx: &DetectCtx, intent: &Intent, outcome: &ToolOutcome) -> Option<Flag> {
    let cfg = ctx.flags.secret_in_output;
    (cfg.enabled && outcome.redactions > 0).then(|| {
        flag(
            cfg.severity,
            "secret_in_output",
            format!(
                "{} secrets redacted in {} output",
                outcome.redactions,
                intent.kind.name()
            ),
            None,
        )
    })
}

pub fn large_change(ctx: &DetectCtx, intent: &Intent, _outcome: &ToolOutcome) -> Option<Flag> {
    let cfg = ctx.flags.large_change;
    if !cfg.enabled || !is_change(intent) {
        return None;
    }
    let what = if ctx.lines_changed > cfg.lines {
        format!(
            "{} changed {} lines in one call",
            intent.kind.name(),
            ctx.lines_changed
        )
    } else if ctx.files_crossed {
        format!("task has changed {} files", ctx.task_files)
    } else {
        return None;
    };
    Some(flag(cfg.severity, "large_change", what, None))
}

pub fn destructive_shape_observed(
    ctx: &DetectCtx,
    intent: &Intent,
    outcome: &ToolOutcome,
) -> Option<Flag> {
    let cfg = ctx.flags.destructive_shape_observed;
    if !cfg.enabled || ctx.mode != Mode::Observe {
        return None;
    }
    let shape = outcome.shape.as_ref().or(intent.shape.as_ref())?;
    // A write outside the workspace is the floor's to judge (write-outside,
    // or destructive-outside when it overwrites): alone it is no
    // destructive shape.
    if !shape
        .destructive()
        .iter()
        .any(|c| *c != govrun_tools::ShapeClass::WriteOutsideWorkspace)
    {
        return None;
    }
    let (severity, what) = if ctx.local_verdict == Some(VerdictKind::Deny) {
        (
            cfg.severity,
            format!("{}: would block in enforce mode", shape.summary),
        )
    } else {
        (Severity::Medium, format!("{} ran", shape.summary))
    };
    Some(flag(severity, "destructive_shape_observed", what, None))
}

pub fn egress_new_host(ctx: &DetectCtx, intent: &Intent, _outcome: &ToolOutcome) -> Option<Flag> {
    let cfg = ctx.flags.egress_new_host;
    if !cfg.enabled || intent.kind != ToolKind::Fetch || !ctx.new_host {
        return None;
    }
    let host = intent.network.clone()?;
    Some(flag(
        cfg.severity,
        "egress_new_host",
        format!("first fetch to {host} this task"),
        Some(host),
    ))
}

pub fn write_outside_git(ctx: &DetectCtx, intent: &Intent, _outcome: &ToolOutcome) -> Option<Flag> {
    let cfg = ctx.flags.write_outside_git;
    if !cfg.enabled || !is_change(intent) || ctx.in_git {
        return None;
    }
    let path = intent
        .paths
        .first()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    Some(flag(
        cfg.severity,
        "write_outside_git",
        format!("{} outside any git repository: {path}", intent.kind.name()),
        None,
    ))
}

/// Every detector, in a fixed order.
pub fn run_all(ctx: &DetectCtx, intent: &Intent, outcome: &ToolOutcome) -> Vec<Flag> {
    [
        secret_in_output,
        large_change,
        destructive_shape_observed,
        egress_new_host,
        write_outside_git,
    ]
    .iter()
    .filter_map(|d| d(ctx, intent, outcome))
    .collect()
}
