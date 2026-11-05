//! `govrun init`'s brief templates, one per detected stack: the detected
//! commands, an empty but explained never-touch list, a file-size structure
//! rule, and a comment on each section. Comments are `<!-- … -->`, which
//! the brief parser skips, so every template parses back as written.

use std::path::Path;

use crate::brief::{Brief, Commands};
use crate::coverage::Coverage;

/// The project kind a template is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stack {
    Rust,
    Node,
    TypeScript,
    Python,
    Go,
    Generic,
}

impl Stack {
    pub fn word(self) -> &'static str {
        match self {
            Stack::Rust => "rust",
            Stack::Node => "node",
            Stack::TypeScript => "typescript",
            Stack::Python => "python",
            Stack::Go => "go",
            Stack::Generic => "generic",
        }
    }

    /// From the files at the workspace root.
    pub fn detect(ws: &Path) -> Stack {
        let has = |f: &str| ws.join(f).is_file();
        if has("Cargo.toml") {
            Stack::Rust
        } else if has("package.json") && has("tsconfig.json") {
            Stack::TypeScript
        } else if has("package.json") {
            Stack::Node
        } else if has("pyproject.toml") || has("requirements.txt") {
            Stack::Python
        } else if has("go.mod") {
            Stack::Go
        } else {
            Stack::Generic
        }
    }

    fn never_touch_example(self) -> &'static str {
        match self {
            Stack::Rust => "target/**",
            Stack::Node | Stack::TypeScript => "dist/**",
            Stack::Python => "migrations/**",
            Stack::Go => "vendor/**",
            Stack::Generic => "generated/**",
        }
    }
}

/// The brief template for the workspace, with its detected commands.
pub fn brief(ws: &Path, product: &str) -> String {
    let stack = Stack::detect(ws);
    let Commands {
        fmt,
        lint,
        typecheck,
        test,
    } = Brief::detect(ws);
    let cmd = |name: &str, c: Option<String>| match c {
        Some(c) => format!("- {name}: {c}\n"),
        None => format!("- {name}:\n"),
    };
    let mut out = String::new();
    out.push_str("# Project brief\n\n");
    out.push_str(&format!("<!-- {product} reads this file at the start of every session. Lines inside\n     these markers are notes for you; the harness skips them. -->\n\n"));
    out.push_str("## Goal\n\n<!-- What this repository is for, in a sentence or two. The agent reads\n     it before every task. -->\n\n");
    out.push_str("## Rules\n\n<!-- One `- ` line per convention the agent must follow, for example:\n     - keep public functions documented\n     /gc suggests removing rules no session ever needed. -->\n\n");
    out.push_str("## Commands\n\n<!-- The sensors run these after every edit, directly, without a shell (no\n     pipes, && or redirects). `{crate}` and `{file}` are filled from the\n     edited path. Leave a command empty to switch that sensor off. -->\n\n");
    out.push_str(&cmd("fmt", fmt));
    out.push_str(&cmd("lint", lint));
    out.push_str(&cmd("typecheck", typecheck));
    out.push_str(&cmd("test", test));
    out.push_str(&format!(
        "\n## Never touch\n\n<!-- Globs the agent may read but never edit. Empty on purpose; for example:\n     - {} -->\n",
        stack.never_touch_example()
    ));
    out.push_str("\n## Structure\n\n<!-- Rules checked in process after every edit: max-file-lines, no-import\n     (`crate_a -> crate_b`) and boundary (`<glob> may not use <name>`). -->\n\n- max-file-lines: 800\n");
    out.push_str("\n## Options\n\n<!-- check-first: true asks for a failing acceptance check before edits;\n     gc-on-exit: true collects drift when a session ends. -->\n");
    out
}

/// Writes the brief atomically, never through a link: neither the brief
/// nor `.govrun` may be one (see [`crate::checks::guarded_brief_path`]).
fn write_brief(ws: &Path, text: &str) -> std::io::Result<()> {
    let path = crate::checks::guarded_brief_path(ws, true)?;
    govrun_core::fsutil::write_atomic(&path, text)
}

/// After `govrun init` wrote its files: the brief `init` just wrote (or,
/// with `force`, any brief) becomes the stack's template; a brief the user
/// already had is kept. Returns the lines to print, the coverage line last.
pub fn after_init(
    ws: &Path,
    init_lines: &[String],
    force: bool,
    product: &str,
) -> std::io::Result<Vec<String>> {
    // `init` reports each file it wrote as `wrote <path>`.
    let fresh = init_lines
        .iter()
        .any(|l| l.starts_with("wrote ") && l.trim_end().ends_with("brief.md"));
    let mut out = Vec::new();
    if fresh || force {
        write_brief(ws, &brief(ws, product))?;
        out.push(format!(
            "template {} · .govrun/brief.md{}",
            Stack::detect(ws).word(),
            if force && !fresh {
                " (overwritten)"
            } else {
                ""
            }
        ));
    }
    out.push(Coverage::of(ws).line());
    Ok(out)
}
