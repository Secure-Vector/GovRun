//! `glob`: files matching a pattern, newest first, gitignore-aware.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use globset::{Glob, GlobMatcher};
use govrun_provider::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

use super::walker;
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

/// Entries visited before a walk gives up.
pub(crate) const WALK_CAP: usize = 200_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
}

pub struct GlobTool {
    limits: Arc<Limits>,
}

impl GlobTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

/// A glob that matches the path relative to the search root, or the file
/// name alone when the pattern has no slash.
pub(crate) struct PathGlob {
    matcher: GlobMatcher,
    name_only: bool,
}

impl PathGlob {
    pub(crate) fn new(pattern: &str) -> Result<Self, ToolError> {
        let glob = globset::GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .or_else(|_| Glob::new(pattern))
            .map_err(|e| ToolError::BadInput(format!("bad glob: {e}")))?;
        Ok(Self {
            matcher: glob.compile_matcher(),
            name_only: !pattern.contains('/'),
        })
    }

    pub(crate) fn is_match(&self, rel: &std::path::Path) -> bool {
        if self.matcher.is_match(rel) {
            return true;
        }
        self.name_only
            && rel
                .file_name()
                .is_some_and(|n| self.matcher.is_match(std::path::Path::new(n)))
    }
}

/// Splits a display path into its folder (`.` for the workspace root) and
/// file name.
fn split_dir(p: &str) -> (&str, &str) {
    match p.rfind('/') {
        Some(i) => (&p[..i], &p[i + 1..]),
        None => (".", p),
    }
}

/// Paths grouped by folder, in first-seen order: `dirs[K]` list items of
/// `dir` plus inline `files`. A folder whose files would run past one
/// readable line is split into several items.
fn grouped(paths: &[String]) -> Value {
    let opts = govrun_toon::Opts::default();
    let mut order: Vec<&str> = Vec::new();
    let mut by_dir: std::collections::HashMap<&str, Vec<&str>> = Default::default();
    for p in paths {
        let (d, f) = split_dir(p);
        by_dir
            .entry(d)
            .or_insert_with(|| {
                order.push(d);
                Vec::new()
            })
            .push(f);
    }
    let mut dirs = Vec::new();
    for d in order {
        let files = &by_dir[d];
        let mut chunk: Vec<Value> = Vec::new();
        let mut width = 0;
        for f in files {
            let v = Value::from(*f);
            let w = govrun_toon::row_width(&[&v], &opts) + 1;
            // `    files[NNN]: ` sits two levels in.
            let head = 2 * opts.indent + "files[]: ".len() + (chunk.len() + 1).to_string().len();
            if !chunk.is_empty() && head + width + w > opts.max_row {
                dirs.push(json!({ "dir": d, "files": std::mem::take(&mut chunk) }));
                width = 0;
            }
            width += w;
            chunk.push(v);
        }
        dirs.push(json!({ "dir": d, "files": chunk }));
    }
    json!({ "dirs": dirs })
}

/// The result as TOON: `paths[N]: a,b` or, when it is smaller, grouped by
/// folder; `more` counts matches past the cap.
pub(crate) fn render(paths: &[String], more: usize) -> String {
    let with_more = |mut v: Value| {
        if more > 0 {
            v["more"] = Value::from(more);
        }
        govrun_toon::to_toon(&v)
    };
    let flat = with_more(json!({ "paths": paths }));
    let mut text = if paths.len() > 1 {
        let g = with_more(grouped(paths));
        if govrun_toon::token_estimate(&g) < govrun_toon::token_estimate(&flat) {
            g
        } else {
            flat
        }
    } else {
        flat
    };
    text.push('\n');
    text
}

#[async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::glob(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let root = fence.resolve(input.path.as_deref().unwrap_or("."))?;
        Ok(Intent {
            kind: ToolKind::Glob,
            summary: format!("glob {} in {}", input.pattern, fence.display(&root)),
            paths: vec![root],
            writes: false,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let root = cx.fence.resolve(input.path.as_deref().unwrap_or("."))?;
        cx.check(&root)?;
        if !root.is_dir() {
            return Err(ToolError::NotFound(root));
        }
        let glob = PathGlob::new(&input.pattern)?;
        let cap = cx.limits.glob_max_entries;
        let walk_root = root.clone();
        let mut found: Vec<(SystemTime, PathBuf)> = tokio::task::spawn_blocking(move || {
            let mut found = Vec::new();
            for entry in walker(&walk_root).take(WALK_CAP).flatten() {
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&walk_root)
                    .unwrap_or(entry.path());
                if glob.is_match(rel) {
                    let mtime = entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    found.push((mtime, entry.path().to_path_buf()));
                }
            }
            found
        })
        .await
        .map_err(|e| ToolError::Io(std::io::Error::other(e)))?;
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = found.len();
        let shown: Vec<String> = found
            .iter()
            .take(cap)
            .map(|(_, p)| cx.fence.display(p))
            .collect();
        let text = render(&shown, total.saturating_sub(cap));
        Ok(ToolOutcome::new(
            text,
            format!("glob {} → {total} files", input.pattern),
        ))
    }
}
