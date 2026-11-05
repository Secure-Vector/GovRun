//! `grep`: regex search over the workspace, grouped by file, capped.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::glob::{PathGlob, WALK_CAP};
use super::{floor_boundary, is_binary, walker};
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

/// Files larger than this are skipped.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// Longest line shown, in bytes.
const MAX_LINE: usize = 300;
const MAX_CONTEXT: u8 = 20;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    context: Option<u8>,
    #[serde(default)]
    case_insensitive: bool,
}

pub struct GrepTool {
    limits: Arc<Limits>,
}

impl GrepTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

fn clip(line: &str) -> &str {
    &line[..floor_boundary(line, MAX_LINE)]
}

struct Search {
    re: regex::Regex,
    context: usize,
    cap: usize,
    matches: usize,
    files: usize,
    capped: bool,
    timed_out: bool,
    rows: Vec<Row>,
}

/// One result line: a match, or a context line when `hit` is false.
pub(crate) struct Row {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) hit: bool,
    pub(crate) text: String,
}

impl Search {
    /// A notebook: each cell's source is searched as its own file,
    /// reported as `file:cell N`, never its outputs.
    fn notebook(&mut self, shown: &str, nb: &crate::notebook::Notebook) {
        let files = self.files;
        for (i, src) in nb.sources().iter().enumerate() {
            if self.capped {
                break;
            }
            self.file(&format!("{shown}:cell {}", i + 1), src);
        }
        self.files = files + usize::from(self.files > files);
    }

    fn file(&mut self, shown: &str, text: &str) {
        let lines: Vec<&str> = text.lines().collect();
        let hits: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| self.re.is_match(l))
            .map(|(i, _)| i)
            .collect();
        if hits.is_empty() {
            return;
        }
        let room = self.cap - self.matches;
        let hits = if hits.len() > room {
            self.capped = true;
            &hits[..room]
        } else {
            &hits[..]
        };
        self.files += 1;
        self.matches += hits.len();
        let mut last: Option<usize> = None;
        for &h in hits {
            let from = h.saturating_sub(self.context);
            let to = (h + self.context).min(lines.len() - 1);
            let from = match last {
                Some(l) if from <= l => l + 1,
                _ => from,
            };
            for (i, line) in lines.iter().enumerate().take(to + 1).skip(from) {
                self.rows.push(Row {
                    file: shown.to_string(),
                    line: i + 1,
                    hit: hits.contains(&i),
                    text: clip(line).to_string(),
                });
            }
            last = Some(to.max(last.unwrap_or(0)));
        }
    }
}

/// The result as TOON: `matches[N]{file,line,text}` (plus `hit` when
/// context lines are shown). Rows too wide for one table line go to `wide`
/// as list items so the table stays readable; `capped` and `stopped` say
/// why the search ended early.
pub(crate) fn render(
    rows: &[Row],
    with_context: bool,
    capped: Option<usize>,
    stopped: Option<String>,
) -> String {
    let opts = govrun_toon::Opts::default();
    let mut table = Vec::new();
    let mut wide = Vec::new();
    for r in rows {
        let mut m = Map::new();
        m.insert("file".into(), Value::from(r.file.as_str()));
        m.insert("line".into(), Value::from(r.line));
        if with_context {
            m.insert("hit".into(), Value::from(r.hit));
        }
        m.insert("text".into(), Value::from(r.text.as_str()));
        let cells: Vec<&Value> = m.values().collect();
        // Table rows sit one level in.
        if opts.indent + govrun_toon::row_width(&cells, &opts) > opts.max_row {
            wide.push(Value::Object(m));
        } else {
            table.push(Value::Object(m));
        }
    }
    let mut doc = Map::new();
    doc.insert("matches".into(), Value::Array(table));
    if !wide.is_empty() {
        doc.insert("wide".into(), Value::Array(wide));
    }
    if let Some(n) = capped {
        doc.insert("capped".into(), Value::from(n));
    }
    if let Some(why) = stopped {
        doc.insert("stopped".into(), Value::from(why));
    }
    let mut text = govrun_toon::to_toon(&Value::Object(doc));
    text.push('\n');
    text
}

fn read_text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if is_binary(&bytes) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::grep(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let root = fence.resolve(input.path.as_deref().unwrap_or("."))?;
        Ok(Intent {
            kind: ToolKind::Grep,
            summary: format!("grep '{}' in {}", input.pattern, fence.display(&root)),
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
        if !root.exists() {
            return Err(ToolError::NotFound(root));
        }
        let re = RegexBuilder::new(&input.pattern)
            .case_insensitive(input.case_insensitive)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| ToolError::BadInput(format!("bad pattern: {e}")))?;
        let filter = input.glob.as_deref().map(PathGlob::new).transpose()?;
        let mut search = Search {
            re,
            context: input.context.unwrap_or(0).min(MAX_CONTEXT) as usize,
            cap: cx.limits.grep_max_matches.max(1),
            matches: 0,
            files: 0,
            capped: false,
            timed_out: false,
            rows: Vec::new(),
        };
        let fence = cx.fence.clone();
        let deadline = std::time::Instant::now() + cx.limits.grep_timeout;
        let search = tokio::task::spawn_blocking(move || {
            let files: Vec<PathBuf> = if root.is_file() {
                vec![root.clone()]
            } else {
                walker(&root)
                    .take(WALK_CAP)
                    .flatten()
                    .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
                    .map(|e| e.into_path())
                    .filter(|p| {
                        let rel = p.strip_prefix(&root).unwrap_or(p);
                        filter.as_ref().is_none_or(|g| g.is_match(rel))
                    })
                    .collect()
            };
            for f in files {
                if search.capped {
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    search.timed_out = true;
                    break;
                }
                if let Some(text) = read_text(&f) {
                    match crate::notebook::open(&f, &text) {
                        Some(nb) => search.notebook(&fence.display(&f), &nb),
                        None => search.file(&fence.display(&f), &text),
                    }
                }
                if search.matches >= search.cap {
                    search.capped = true;
                }
            }
            search
        })
        .await
        .map_err(|e| ToolError::Io(std::io::Error::other(e)))?;
        let with_context = search.context > 0;
        let text = render(
            &search.rows,
            with_context,
            search.capped.then_some(search.matches),
            search
                .timed_out
                .then(|| format!("time cap {} s", cx.limits.grep_timeout.as_secs())),
        );
        Ok(ToolOutcome::new(
            text,
            format!(
                "grep '{}' → {} matches in {} files",
                input.pattern, search.matches, search.files
            ),
        ))
    }
}
