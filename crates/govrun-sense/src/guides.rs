//! Guides: what the model reads before it acts. L0 (cached, byte-stable)
//! holds the brief's goal, rules and never-touch list, short per-tool
//! guidance and the pinned sensor guides; L1 holds the memory digest and
//! the repository map slice.

use std::collections::HashMap;

use govrun_context::{Heuristic, Layer, TokenCounter};
use govrun_provider::ToolSpec;

use crate::brief::Brief;

/// Cap for the brief block, in tokens.
pub const BRIEF_TOKENS: u32 = 4_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuideBlock {
    /// `brief`, `tools`, `memory`, `repo-map`, `sensor:<rule>`.
    pub source: String,
    pub text: String,
    /// L0 or L1.
    pub layer: Layer,
    pub tokens: u32,
}

impl GuideBlock {
    pub fn new(source: &str, text: String, layer: Layer) -> GuideBlock {
        GuideBlock {
            source: source.to_string(),
            tokens: Heuristic.count(&text),
            text,
            layer,
        }
    }

    /// A pinned sensor guide (L0).
    pub fn sensor(rule: &str, text: &str) -> GuideBlock {
        GuideBlock::new(
            &format!("sensor:{rule}"),
            text.to_string(),
            Layer::StablePrefix,
        )
    }
}

/// Per-tool guidance owned by the harness, one short line per tool.
fn tool_line(name: &str, brief: Option<&Brief>) -> Option<String> {
    let test = brief.and_then(|b| b.commands.test.as_deref());
    Some(match name {
        "read" => "read: ask for a line range when you know it; long files come back as an \
                   outline first. Check the repository map before exploring."
            .to_string(),
        "edit" => "edit: read the current lines first, keep the old text unique, prefer \
                   several small edits to one rewrite. Sensors run after every edit."
            .to_string(),
        "write" => "write: new files only; change existing files with edit.".to_string(),
        "grep" | "glob" => format!(
            "{name}: search narrowly (a directory or a file type) before reading whole folders."
        ),
        "bash" => match test {
            Some(t) => format!(
                "bash: run tests with the brief's command (`{t}`); fmt, lint and the \
                 narrowest tests already run after each edit, so do not repeat them."
            ),
            None => "bash: fmt, lint and the narrowest tests already run after each edit, \
                     so do not repeat them."
                .to_string(),
        },
        _ => return None,
    })
}

fn clip_tokens(text: &str, max: u32) -> String {
    if Heuristic.count(text) <= max {
        return text.to_string();
    }
    // ceil(chars / 3.5) tokens: keep 3.5 characters per token, minus a
    // marker.
    let keep = (max as usize * 7 / 2).saturating_sub(40);
    let cut: String = text.chars().take(keep).collect();
    format!("{cut}\n… (brief truncated to {max} tokens)")
}

pub struct Guides;

impl Guides {
    /// The guide blocks for a session, in push order.
    pub fn compose(
        brief: Option<&Brief>,
        tool_specs: &[ToolSpec],
        memory_digest: &str,
        repo_map: &str,
    ) -> Vec<GuideBlock> {
        let mut out = Vec::new();
        if let Some(b) = brief {
            let mut text = String::new();
            if !b.goal.trim().is_empty() {
                text.push_str("Goal:\n");
                text.push_str(b.goal.trim());
                text.push('\n');
            }
            if !b.rules.is_empty() {
                text.push_str("Rules:\n");
                for r in &b.rules {
                    text.push_str(&format!("- {r}\n"));
                }
            }
            if !b.never_touch.is_empty() {
                text.push_str("Never touch:\n");
                for g in &b.never_touch {
                    text.push_str(&format!("- {}\n", g.glob()));
                }
            }
            if !text.is_empty() {
                let text = clip_tokens(text.trim_end(), BRIEF_TOKENS);
                out.push(GuideBlock::new("brief", text, Layer::StablePrefix));
            }
        }
        let mut names: Vec<&str> = tool_specs.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let lines: Vec<String> = names.iter().filter_map(|n| tool_line(n, brief)).collect();
        if !lines.is_empty() {
            let text = format!("How to work here:\n{}", lines.join("\n"));
            out.push(GuideBlock::new("tools", text, Layer::StablePrefix));
        }
        if !memory_digest.trim().is_empty() {
            out.push(GuideBlock::new(
                "memory",
                memory_digest.to_string(),
                Layer::MemoryDigest,
            ));
        }
        if !repo_map.trim().is_empty() {
            out.push(GuideBlock::new(
                "repo-map",
                repo_map.to_string(),
                Layer::MemoryDigest,
            ));
        }
        out
    }
}

/// Which guide texts were already reported this session, so `GuideApplied`
/// is emitted once per block, or again when its text changes.
#[derive(Debug, Clone, Default)]
pub struct GuideLog {
    seen: HashMap<String, String>,
}

impl GuideLog {
    /// True when `source` is new or its text changed since last time.
    pub fn fresh(&mut self, source: &str, text: &str) -> bool {
        match self.seen.get(source) {
            Some(t) if t == text => false,
            _ => {
                self.seen.insert(source.to_string(), text.to_string());
                true
            }
        }
    }
}
