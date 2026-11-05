//! `edit`: exact-string replacement, atomic, line-ending preserving.

use std::sync::Arc;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;

use super::atomic_write;
use crate::{
    Candidate, Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome,
    parse,
};

/// Unchanged lines shown around each hunk.
const CONTEXT: usize = 2;
/// Diff lines returned before the rest is summarised.
const MAX_DIFF_LINES: usize = 80;
/// Characters compared per line when looking for the closest lines.
const SIMILARITY_CHARS: usize = 120;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: String,
    #[serde(default)]
    old: String,
    #[serde(default)]
    new: String,
    #[serde(default)]
    all: bool,
    /// Notebooks: the cell (1-based) `old` is matched in.
    cell: Option<u32>,
    /// Notebooks: `{after, kind, source}` adds a cell.
    new_cell: Option<serde_json::Value>,
    /// Notebooks: the cell (1-based) to remove.
    delete_cell: Option<u32>,
}

pub struct EditTool {
    limits: Arc<Limits>,
}

impl EditTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

/// Edit distance between two strings, by characters.
pub(crate) fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The three file lines most similar to the first non-blank line of `old`.
pub(crate) fn closest(content: &str, old: &str) -> Vec<Candidate> {
    let Some(needle) = old.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return Vec::new();
    };
    let needle: String = needle.chars().take(SIMILARITY_CHARS).collect();
    let nlen = needle.chars().count();
    let mut best: Vec<(usize, usize, &str)> = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let t: String = t.chars().take(SIMILARITY_CHARS).collect();
        // The length difference is a lower bound on the distance.
        let tlen = t.chars().count();
        if best.len() == 3 && tlen.abs_diff(nlen) >= best[2].0 {
            continue;
        }
        let d = levenshtein(&needle, &t);
        if best.len() < 3 || d < best[2].0 {
            best.push((d, i + 1, line));
            best.sort_by_key(|b| (b.0, b.1));
            best.truncate(3);
        }
    }
    best.into_iter()
        .map(|(_, line, text)| Candidate {
            line,
            text: text.trim_end().to_string(),
        })
        .collect()
}

fn line_of(s: &str, byte: usize) -> usize {
    s[..byte].matches('\n').count() + 1
}

/// A changed region: whole lines `[b0, b1)` of the old text and the matching
/// lines `[a0, a1)` of the new text, as byte ranges.
struct Region {
    b0: usize,
    b1: usize,
    a0: usize,
    a1: usize,
}

fn at_line_start(s: &str, i: usize) -> bool {
    i == 0 || i >= s.len() || s.as_bytes()[i - 1] == b'\n'
}

/// End of the line holding byte `i` (past its newline), or the text end.
fn line_end(s: &str, i: usize) -> usize {
    s[i..].find('\n').map_or(s.len(), |n| i + n + 1)
}

/// The changed regions for replacing each match at `starts` (byte offsets in
/// `before`, ascending, non-overlapping) of `old` with `new`.
fn regions(before: &str, after: &str, starts: &[usize], old: &str, new: &str) -> Vec<Region> {
    let grow = new.len() as isize - old.len() as isize;
    let mut out: Vec<Region> = Vec::new();
    for (k, &at) in starts.iter().enumerate() {
        let shift = |p: usize, n: usize| (p as isize + grow * n as isize) as usize;
        let b0 = before[..at].rfind('\n').map_or(0, |i| i + 1);
        let mut b1 = at + old.len();
        let e_after = shift(at, k) + new.len();
        if !(at_line_start(before, b1) && at_line_start(after, e_after)) {
            b1 = line_end(before, b1);
        }
        match out.last_mut() {
            Some(r) if b0 < r.b1 || (b0 == r.b1 && b0 == at) => {
                r.b1 = r.b1.max(b1);
                r.a1 = shift(r.b1, k + 1);
            }
            _ => out.push(Region {
                b0,
                b1,
                a0: shift(b0, k),
                a1: shift(b1, k + 1),
            }),
        }
    }
    out
}

/// A compact unified diff of the changed hunks only (never the whole file),
/// with `CONTEXT` lines around each change.
fn diff(before: &str, after: &str, starts: &[usize], old: &str, new: &str) -> String {
    let b: Vec<&str> = before.lines().collect();
    let rs = regions(before, after, starts, old, new);
    // Per region: first old line (1-based), old line count, new lines.
    let spans: Vec<(usize, usize, Vec<&str>)> = rs
        .iter()
        .map(|r| {
            let first = line_of(before, r.b0);
            let n_old = before[r.b0..r.b1].lines().count();
            (first, n_old, after[r.a0..r.a1].lines().collect())
        })
        .collect();
    let mut out = String::new();
    let mut i = 0;
    // Line offset between old and new numbering before the current hunk.
    let mut offset: isize = 0;
    while i < spans.len() {
        let mut j = i;
        while j + 1 < spans.len() {
            let end = spans[j].0 + spans[j].1;
            if spans[j + 1].0 <= end + 2 * CONTEXT {
                j += 1;
            } else {
                break;
            }
        }
        let from = spans[i].0.saturating_sub(CONTEXT).max(1);
        let last_end = spans[j].0 + spans[j].1; // first line after the change
        let to = (last_end + CONTEXT).min(b.len() + 1); // exclusive
        let mut body = String::new();
        let (mut n_old, mut n_new) = (0usize, 0usize);
        let mut line = from;
        let mut hunk_offset = offset;
        for (first, count, new_lines) in &spans[i..=j] {
            for l in line..*first {
                body.push_str(&format!(" {}\n", b[l - 1]));
                n_old += 1;
                n_new += 1;
            }
            for l in *first..first + count {
                body.push_str(&format!("-{}\n", b[l - 1]));
            }
            for l in new_lines {
                body.push_str(&format!("+{l}\n"));
            }
            n_old += count;
            n_new += new_lines.len();
            hunk_offset += new_lines.len() as isize - *count as isize;
            line = first + count;
        }
        for l in line..to {
            body.push_str(&format!(" {}\n", b[l - 1]));
            n_old += 1;
            n_new += 1;
        }
        let new_from = (from as isize + offset).max(0) as usize;
        out.push_str(&format!("@@ -{from},{n_old} +{new_from},{n_new} @@\n"));
        out.push_str(&body);
        offset = hunk_offset;
        i = j + 1;
    }
    let total = out.lines().count();
    if total > MAX_DIFF_LINES {
        let keep: usize = out
            .split_inclusive('\n')
            .take(MAX_DIFF_LINES)
            .map(str::len)
            .sum();
        out.truncate(keep);
        let first = spans.first().map_or(1, |s| s.0);
        let last = spans
            .last()
            .map_or(first, |s| (s.0 + s.1).saturating_sub(1).max(s.0));
        out.push_str(&govrun_toon::inline(&[
            ("diff", format!("{total} lines").into()),
            ("omitted", (total - MAX_DIFF_LINES).into()),
            ("changed", format!("{first}-{last}").into()),
        ]));
        out.push('\n');
    }
    out
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::edit(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let path = fence.resolve_write(&input.path)?;
        let n = input.old.lines().count().max(1);
        let scope = if input.all { "every match of " } else { "" };
        Ok(Intent {
            kind: ToolKind::Edit,
            summary: format!(
                "edit {} (replace {scope}{n} line{})",
                fence.display(&path),
                if n == 1 { "" } else { "s" }
            ),
            paths: vec![path],
            writes: true,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let path = cx.fence.resolve_write(&input.path)?;
        let notebook = crate::notebook::is_ipynb(&path);
        if input.old.is_empty()
            && !(notebook && (input.new_cell.is_some() || input.delete_cell.is_some()))
        {
            return Err(ToolError::BadInput("old is empty".into()));
        }
        cx.check(&path)?;
        let shown = cx.fence.display(&path);
        // Never read a file whole past the per-file cap: it could not be
        // checkpointed anyway.
        let cap = crate::file_cap(cx.fence);
        if let Ok(m) = tokio::fs::metadata(&path).await
            && m.len() > cap
        {
            return Err(crate::too_large(&shown, m.len(), cap));
        }
        let raw = match tokio::fs::read(&path).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ToolError::NotFound(path));
            }
            Err(e) => return Err(e.into()),
        };
        let original = String::from_utf8(raw)
            .map_err(|_| ToolError::BadInput(format!("{shown} is not UTF-8 text")))?;
        if notebook {
            return self.edit_notebook(cx, &input, path, shown, original).await;
        }
        // CRLF files are edited in LF form and converted back.
        let crlf = original.contains("\r\n")
            && original.matches("\r\n").count() == original.matches('\n').count();
        let (content, old, new) = if crlf {
            (
                original.replace("\r\n", "\n"),
                input.old.replace("\r\n", "\n"),
                input.new.replace("\r\n", "\n"),
            )
        } else {
            (original.clone(), input.old.clone(), input.new.clone())
        };
        let matches = content.matches(old.as_str()).count();
        if matches == 0 {
            return Err(ToolError::NoMatch {
                closest: closest(&content, &old),
            });
        }
        if matches > 1 && !input.all {
            return Err(ToolError::Ambiguous { matches });
        }
        let starts: Vec<usize> = if input.all {
            content
                .match_indices(old.as_str())
                .map(|(i, _)| i)
                .collect()
        } else {
            vec![content.find(old.as_str()).expect("counted a match")]
        };
        let replaced = if input.all {
            content.replace(old.as_str(), &new)
        } else {
            content.replacen(old.as_str(), &new, 1)
        };
        let on_disk = if crlf {
            replaced.replace('\n', "\r\n")
        } else {
            replaced.clone()
        };
        let target = path.clone();
        let bytes = on_disk.into_bytes();
        // The pre-image is kept before the file changes.
        let change = {
            let (fence, p, s, b, a) = (
                cx.fence.clone(),
                path.clone(),
                shown.clone(),
                original.clone().into_bytes(),
                bytes.clone(),
            );
            tokio::task::spawn_blocking(move || crate::prepare_change(&fence, &p, &s, Some(&b), &a))
                .await
                .map_err(|e| ToolError::Io(std::io::Error::other(e)))??
        };
        let wrote = tokio::task::spawn_blocking(move || atomic_write(&target, &bytes))
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e)))?;
        if let Err(e) = wrote {
            crate::unkeep(cx.fence, &change);
            return Err(e.into());
        }

        let count = if input.all { matches } else { 1 };
        let mut text = govrun_toon::inline(&[
            ("edit", shown.as_str().into()),
            ("replacements", count.into()),
        ]);
        text.push('\n');
        text.push_str(&diff(&content, &replaced, &starts, &old, &new));
        let mut out = ToolOutcome::new(
            text,
            format!(
                "edit {shown} ({count} replacement{}, -{} +{} lines)",
                if count == 1 { "" } else { "s" },
                old.lines().count(),
                new.lines().count()
            ),
        );
        out.files_touched.push(path);
        out.change = Some(change);
        Ok(out)
    }
}

impl EditTool {
    /// An edit of a `.ipynb` file by cell; the file is rewritten as JSON
    /// and the change's diff is the cell source's.
    async fn edit_notebook(
        &self,
        cx: &ToolCx<'_>,
        input: &Input,
        path: std::path::PathBuf,
        shown: String,
        original: String,
    ) -> Result<ToolOutcome, ToolError> {
        let edited = crate::notebook::edit(
            &original,
            &crate::notebook::Request {
                old: &input.old,
                new: &input.new,
                all: input.all,
                cell: input.cell,
                new_cell: input.new_cell.as_ref(),
                delete_cell: input.delete_cell,
            },
        )?;
        let bytes = edited.text.clone().into_bytes();
        let mut change = {
            let (fence, p, s, b, a) = (
                cx.fence.clone(),
                path.clone(),
                shown.clone(),
                original.into_bytes(),
                bytes.clone(),
            );
            tokio::task::spawn_blocking(move || crate::prepare_change(&fence, &p, &s, Some(&b), &a))
                .await
                .map_err(|e| ToolError::Io(std::io::Error::other(e)))??
        };
        let target = path.clone();
        let wrote = tokio::task::spawn_blocking(move || atomic_write(&target, &bytes))
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e)))?;
        if let Err(e) = wrote {
            crate::unkeep(cx.fence, &change);
            return Err(e.into());
        }
        // The column shows the cells' source, not the JSON around it.
        let total = edited.diff.len();
        change.diff = crate::redact_diff(
            &edited
                .diff
                .iter()
                .take(crate::CHANGE_DIFF_MAX)
                .cloned()
                .collect::<Vec<_>>(),
        );
        change.omitted = total.saturating_sub(crate::CHANGE_DIFF_MAX);
        change.note.clear();
        let mut pairs: Vec<(&str, serde_json::Value)> = vec![("edit", shown.as_str().into())];
        pairs.extend(edited.pairs.iter().cloned());
        let mut text = govrun_toon::inline(&pairs);
        text.push('\n');
        for l in edited.diff.iter().take(MAX_DIFF_LINES) {
            text.push_str(l);
            text.push('\n');
        }
        if total > MAX_DIFF_LINES {
            text.push_str(&format!("… {} more diff lines\n", total - MAX_DIFF_LINES));
        }
        let mut out = ToolOutcome::new(text, format!("edit {shown} ({})", edited.summary));
        out.files_touched.push(path);
        out.change = Some(change);
        Ok(out)
    }
}
