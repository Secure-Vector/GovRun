//! The report `/learn` produces and its two renderings.

use serde::{Deserialize, Serialize};

use crate::clean::display;

/// Which analysis produced a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// Tokens spent on tool results: repeated reads, large whole reads,
    /// generated folders.
    WasteByTool,
    /// Shell output that exceeded the cap or kept coming back large.
    BashOutput,
    /// Compaction pressure.
    Compaction,
    /// Sensor rules that keep firing across sessions.
    SensorCorrection,
    /// Journal facts nobody uses, or facts re-explained but never kept.
    MemoryHygiene,
    /// Learned guide lines that stopped earning their place.
    Guides,
    /// The model's window against what the sessions actually used.
    ModelFit,
}

impl FindingKind {
    pub fn word(self) -> &'static str {
        match self {
            FindingKind::WasteByTool => "tools",
            FindingKind::BashOutput => "bash",
            FindingKind::Compaction => "compaction",
            FindingKind::SensorCorrection => "sensor",
            FindingKind::MemoryHygiene => "memory",
            FindingKind::Guides => "guides",
            FindingKind::ModelFit => "model",
        }
    }
}

/// One concrete change `apply` can make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Proposal {
    /// A line for the brief's `## Rules`.
    BriefRule(String),
    /// A line for the brief's `## Commands` (`name` is fmt, lint,
    /// typecheck or test).
    BriefCommand { name: String, cmd: String },
    /// A glob for the brief's `## Never touch`.
    NeverTouch(String),
    /// `limits.<key>` and `model.<key>` go to `policy.toml`,
    /// `options.<key>` to the brief's `## Options`.
    Limit { key: String, value: String },
    /// A fact for the memory journal.
    MemoryAdd(String),
    /// A journal fact id to retract.
    MemoryPrune(String),
    /// A learned brief rule (by sensor rule name) to remove.
    Unpin(String),
    /// `[model] model` in `policy.toml`.
    DefaultModel(String),
}

impl Proposal {
    /// One short line for the table.
    pub fn short(&self) -> String {
        let text = match self {
            Proposal::BriefRule(t) => format!("brief rule \"{t}\""),
            Proposal::BriefCommand { name, cmd } => format!("brief command {name}: {cmd}"),
            Proposal::NeverTouch(g) => format!("never touch {g}"),
            Proposal::Limit { key, value } => format!("set {key} = {value}"),
            Proposal::MemoryAdd(t) => format!("remember \"{t}\""),
            Proposal::MemoryPrune(id) => format!("retract fact {id}"),
            Proposal::Unpin(r) => format!("unpin learned rule {r}"),
            Proposal::DefaultModel(m) => format!("default model {m}"),
        };
        display(&text)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub title: String,
    /// Session ids, turns and numbers behind the finding.
    pub evidence: Vec<String>,
    /// Estimated tokens saved per session once the proposal applies.
    pub saving_tokens: u64,
    pub proposal: Proposal,
}

/// Input tokens one tool's results put into the context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpend {
    pub tool: String,
    pub calls: u64,
    pub tokens: u64,
    /// Up to three targets (path or command) with their tokens.
    pub top_targets: Vec<(String, u64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub sessions: u64,
    /// Provider input tokens, cache reads and writes included.
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// Micro-dollars.
    pub cost: u64,
    /// Sum of the findings' savings over the average session input.
    pub estimated_saving_pct: f64,
    /// Brief plus memory digest, the stable prefix every call carries.
    pub l0_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// Sorted by saving, largest first; the table numbers them from 1.
    pub findings: Vec<Finding>,
    pub totals: Totals,
    pub by_tool: Vec<ToolSpend>,
}

/// The line shown when there is nothing to learn from.
pub const EMPTY_HISTORY: &str =
    "No session history to learn from yet. Run a few sessions, then try /learn again.";
/// The line shown when history exists but nothing is worth changing.
pub const NOTHING_FOUND: &str =
    "Nothing to change: the recorded sessions show no avoidable token spend.";

/// `950`, `1.5k`, `38k`, `1.2M`.
pub fn fmt_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 10_000 {
        let tenths = (n + 50) / 100;
        if tenths % 10 == 0 {
            format!("{}k", tenths / 10)
        } else {
            format!("{}.{}k", tenths / 10, tenths % 10)
        }
    } else if n < 1_000_000 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        let tenths = (n + 50_000) / 100_000;
        format!("{}.{}M", tenths / 10, tenths % 10)
    }
}

fn fmt_cost(micro: u64) -> String {
    format!(
        "${}.{:02}",
        micro / 1_000_000,
        (micro % 1_000_000 + 5_000) / 10_000
    )
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }

    fn headline(&self) -> String {
        let t = &self.totals;
        format!(
            "{} session{} · {} in · {} out · {} · saving about {:.1}% per session",
            t.sessions,
            if t.sessions == 1 { "" } else { "s" },
            fmt_tokens(t.tokens_in),
            fmt_tokens(t.tokens_out),
            fmt_cost(t.cost),
            t.estimated_saving_pct
        )
    }

    /// One line per finding, numbered from 1, for the CLI.
    pub fn render_table(&self) -> String {
        if self.totals.sessions == 0 {
            return format!("{EMPTY_HISTORY}\n");
        }
        let mut out = format!("{}\n", self.headline());
        if self.findings.is_empty() {
            out.push_str(NOTHING_FOUND);
            out.push('\n');
            return out;
        }
        for (i, f) in self.findings.iter().enumerate() {
            out.push_str(&format!(
                "{:>2}. −{}/session · {}: {} · propose: {}\n",
                i + 1,
                fmt_tokens(f.saving_tokens),
                f.kind.word(),
                display(&f.title),
                f.proposal.short()
            ));
        }
        out
    }

    /// The transcript and `learn.md` rendering.
    pub fn render_markdown(&self) -> String {
        let mut out = String::from("# govrun /learn\n\n");
        if self.totals.sessions == 0 {
            out.push_str(EMPTY_HISTORY);
            out.push('\n');
            return out;
        }
        out.push_str(&self.headline());
        out.push_str("\n\n");
        if self.findings.is_empty() {
            out.push_str(NOTHING_FOUND);
            out.push('\n');
        } else {
            out.push_str("## Findings\n\n");
            for (i, f) in self.findings.iter().enumerate() {
                out.push_str(&format!(
                    "{}. **{}: {}** (−{} tokens per session)\n   - propose: {}\n",
                    i + 1,
                    f.kind.word(),
                    display(&f.title),
                    fmt_tokens(f.saving_tokens),
                    f.proposal.short()
                ));
                for e in &f.evidence {
                    out.push_str(&format!("   - {}\n", display(e)));
                }
            }
        }
        if !self.by_tool.is_empty() {
            out.push_str("\n## Tool results\n\n");
            for t in &self.by_tool {
                let targets: Vec<String> = t
                    .top_targets
                    .iter()
                    .map(|(k, v)| format!("{} ({})", display(k), fmt_tokens(*v)))
                    .collect();
                out.push_str(&format!(
                    "- {}: {} tokens in {} call{}",
                    display(&t.tool),
                    fmt_tokens(t.tokens),
                    t.calls,
                    if t.calls == 1 { "" } else { "s" }
                ));
                if !targets.is_empty() {
                    out.push_str(&format!(" · top: {}", targets.join(", ")));
                }
                out.push('\n');
            }
        }
        out
    }
}
