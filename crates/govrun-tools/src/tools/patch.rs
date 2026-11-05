//! `patch`: several edits, writes and deletes across files as one change.
//! Every entry is resolved, checked and matched before any file is
//! written; the files' pre-images are kept as one checkpoint group, so the
//! gate decides once, the audit writes one row and `/undo` takes the whole
//! change back in one step.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;
use serde_json::Value;

use super::atomic_write;
use crate::{
    Fence, FileChange, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome,
    parse,
};

/// The most entries one patch carries.
pub const MAX_ENTRIES: usize = 50;
/// Diff lines returned to the model before the rest is counted.
const MAX_DIFF_LINES: usize = 80;
/// The longest note kept in the summary.
const NOTE_MAX: usize = 80;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    edits: Vec<Value>,
    #[serde(default)]
    note: Option<String>,
}

/// One entry, read from the model's object.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    Edit { old: String, new: String, all: bool },
    Write { content: String },
    Delete,
}

#[derive(Debug, Clone)]
struct Entry {
    path: String,
    op: Op,
}

fn bad(i: usize, why: impl std::fmt::Display) -> ToolError {
    ToolError::BadInput(format!("entry {}: {why} · patch not applied", i + 1))
}

fn str_of(v: &Value, i: usize, key: &str) -> Result<Option<String>, ToolError> {
    match v.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad(i, format!("{key} must be a string"))),
    }
}

fn entries(input: &Input) -> Result<Vec<Entry>, ToolError> {
    let n = input.edits.len();
    if n == 0 {
        return Err(ToolError::BadInput("edits is empty".into()));
    }
    if n > MAX_ENTRIES {
        return Err(ToolError::BadInput(format!(
            "{n} entries, at most {MAX_ENTRIES} in one patch"
        )));
    }
    let mut out = Vec::with_capacity(n);
    for (i, v) in input.edits.iter().enumerate() {
        let Some(obj) = v.as_object() else {
            return Err(bad(i, "not an object"));
        };
        if let Some(k) = obj.keys().find(|k| {
            !matches!(
                k.as_str(),
                "path" | "old" | "new" | "all" | "content" | "delete"
            )
        }) {
            return Err(bad(i, format!("unknown field `{k}`")));
        }
        let path = str_of(v, i, "path")?.ok_or_else(|| bad(i, "path is missing"))?;
        let old = str_of(v, i, "old")?;
        let new = str_of(v, i, "new")?;
        let content = str_of(v, i, "content")?;
        let all = match v.get("all") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(bad(i, "all must be true or false")),
        };
        let delete = match v.get("delete") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(bad(i, "delete must be true or false")),
        };
        let op = match (old, new, content, delete) {
            (Some(old), Some(new), None, false) => {
                if old.is_empty() {
                    return Err(bad(i, "old is empty"));
                }
                Op::Edit { old, new, all }
            }
            (None, None, Some(content), false) if !all => Op::Write { content },
            (None, None, None, true) if !all => Op::Delete,
            _ => {
                return Err(bad(
                    i,
                    "give old and new (an edit), content (a write) or delete: true",
                ));
            }
        };
        out.push(Entry { path, op });
    }
    Ok(out)
}

/// One file the patch changes: what it held and what it will hold.
struct FilePlan {
    path: PathBuf,
    shown: String,
    /// The bytes before (`None`: it did not exist).
    before: Option<Vec<u8>>,
    /// The bytes after (`None`: the patch removes it).
    after: Option<Vec<u8>>,
    /// The file's text with LF line ends while edits apply, and whether it
    /// goes back to CRLF.
    crlf: bool,
    /// Edits applied to it (for the model's line).
    verbs: Vec<&'static str>,
}

pub struct PatchTool {
    limits: Arc<Limits>,
}

impl PatchTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {one}s")
    }
}

fn clean_note(note: &Option<String>) -> Option<String> {
    // The note is the model's text: secrets go before it reaches the
    // intent's summary and the audit.
    let (redacted, _) = crate::secrets::redact(note.as_deref()?);
    let n = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if n.is_empty() {
        return None;
    }
    let mut t: String = n.chars().take(NOTE_MAX).collect();
    if t.len() < n.len() {
        t.push('…');
    }
    Some(t)
}

/// `patch · 3 files · <note>`.
fn headline(files: usize, note: &Option<String>) -> String {
    let mut s = format!("patch · {}", plural(files, "file"));
    if let Some(n) = clean_note(note) {
        s.push_str(" · ");
        s.push_str(&n);
    }
    s
}

/// Applies one entry to the file's planned content.
fn apply(plan: &mut FilePlan, op: &Op, i: usize) -> Result<(), ToolError> {
    let shown = plan.shown.clone();
    match op {
        Op::Edit { old, new, all } => {
            if shown.to_ascii_lowercase().ends_with(".ipynb") {
                return Err(bad(
                    i,
                    format!(
                        "{shown} is a notebook: patch does not edit cells, use the edit tool with cell"
                    ),
                ));
            }
            let Some(bytes) = plan.after.as_ref() else {
                return Err(bad(i, format!("{shown} does not exist")));
            };
            let content = std::str::from_utf8(bytes)
                .map_err(|_| bad(i, format!("{shown} is not UTF-8 text")))?;
            let (old, new) = if plan.crlf {
                (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"))
            } else {
                (old.clone(), new.clone())
            };
            let matches = content.matches(old.as_str()).count();
            if matches == 0 {
                let e = ToolError::NoMatch {
                    closest: super::edit::closest(content, &old),
                };
                return Err(bad(i, format!("{shown}: {e}")));
            }
            if matches > 1 && !all {
                let e = ToolError::Ambiguous { matches };
                return Err(bad(i, format!("{shown}: {e}")));
            }
            let replaced = if *all {
                content.replace(old.as_str(), &new)
            } else {
                content.replacen(old.as_str(), &new, 1)
            };
            plan.after = Some(replaced.into_bytes());
            plan.verbs.push("edited");
        }
        Op::Write { content } => {
            // A written file keeps the line ends it is given.
            plan.crlf = false;
            plan.after = Some(content.clone().into_bytes());
            plan.verbs.push("written");
        }
        Op::Delete => {
            if plan.after.is_none() {
                return Err(bad(i, format!("{shown} does not exist")));
            }
            plan.after = None;
            plan.verbs.push("deleted");
        }
    }
    Ok(())
}

/// The bytes a planned file goes to disk with (CRLF restored).
fn on_disk(plan: &FilePlan) -> Option<Vec<u8>> {
    let after = plan.after.as_ref()?;
    if plan.crlf {
        let text = String::from_utf8_lossy(after).replace('\n', "\r\n");
        Some(text.into_bytes())
    } else {
        Some(after.clone())
    }
}

/// Lines removed and added in a change's diff.
fn delta(c: &FileChange) -> (usize, usize) {
    let removed = c.diff.iter().filter(|l| l.starts_with('-')).count();
    let added = c.diff.iter().filter(|l| l.starts_with('+')).count();
    (removed, added)
}

/// Puts back what the patch wrote: each file's pre-image, or removes a
/// file it created. Returns the files that could not be put back.
fn roll_back(fence: &Fence, done: &[(PathBuf, String, Option<Vec<u8>>)]) -> Vec<String> {
    let mut failed = Vec::new();
    for (path, shown, before) in done.iter().rev() {
        let r = still_here(fence, path, shown).and_then(|()| match before {
            Some(b) => atomic_write(path, b),
            None => match std::fs::remove_file(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                r => r,
            },
        });
        if r.is_err() {
            failed.push(shown.clone());
        }
    }
    failed
}

/// Tests only: called with each file's path right before it is written
/// or removed, so a test can swap a folder for a link in between.
#[cfg(feature = "test-seams")]
type BeforeWrite = Box<dyn Fn(&std::path::Path) + Send + Sync>;
#[cfg(feature = "test-seams")]
static BEFORE_WRITE: std::sync::Mutex<Vec<BeforeWrite>> = std::sync::Mutex::new(Vec::new());

/// Tests only: adds a hook run before each file a patch writes.
#[cfg(feature = "test-seams")]
pub fn on_before_write(f: impl Fn(&std::path::Path) + Send + Sync + 'static) {
    BEFORE_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Box::new(f));
}

fn before_write(_path: &std::path::Path) {
    #[cfg(feature = "test-seams")]
    for f in BEFORE_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
    {
        f(_path);
    }
}

/// Right before a file is written or removed: it still resolves through
/// the fence to the path the intent named, so a folder swapped for a link
/// since cannot carry the change elsewhere.
fn still_here(fence: &Fence, path: &std::path::Path, shown: &str) -> std::io::Result<()> {
    match fence.resolve_write(&path.to_string_lossy()) {
        Ok(q) if q == path => Ok(()),
        _ => Err(std::io::Error::other(format!(
            "path changed between intent and run: {shown}"
        ))),
    }
}

#[async_trait]
impl Tool for PatchTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::patch(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let list = entries(&input)?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for e in &list {
            let p = fence.resolve_write(&e.path)?;
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        Ok(Intent {
            kind: ToolKind::Patch,
            summary: headline(paths.len(), &input.note),
            paths,
            writes: true,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let list = entries(&input)?;
        let fence = cx.fence.clone();
        let intent_paths = cx.intent.map(|i| i.paths.clone());
        // Everything is resolved, read and matched before anything is
        // written; the work is blocking file IO.
        let plans = tokio::task::spawn_blocking(move || plan_all(&fence, &list, intent_paths))
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e)))??;
        let fence = cx.fence.clone();
        let note = input.note.clone();
        tokio::task::spawn_blocking(move || write_all(&fence, plans, &note))
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e)))?
    }
}

/// Resolves, checks and applies every entry in memory. One failure
/// refuses the patch, naming the entry.
fn plan_all(
    fence: &Fence,
    list: &[Entry],
    intent_paths: Option<Vec<PathBuf>>,
) -> Result<Vec<FilePlan>, ToolError> {
    let cap = crate::file_cap(fence);
    let mut plans: Vec<FilePlan> = Vec::new();
    for (i, e) in list.iter().enumerate() {
        let path = fence.resolve_write(&e.path).map_err(|f| bad(i, f))?;
        if let Some(paths) = &intent_paths
            && !paths.contains(&path)
        {
            return Err(bad(i, crate::FenceError::Changed(path)));
        }
        let at = match plans.iter().position(|p| p.path == path) {
            Some(at) => at,
            None => {
                let shown = fence.display(&path);
                let before = match std::fs::symlink_metadata(&path) {
                    Ok(m) if m.is_dir() => {
                        return Err(bad(i, format!("{shown} is a folder")));
                    }
                    Ok(m) if m.len() > cap => {
                        return Err(bad(i, crate::too_large(&shown, m.len(), cap)));
                    }
                    Ok(_) => Some(
                        std::fs::read(&path)
                            .map_err(|err| bad(i, format!("{shown} cannot be read ({err})")))?,
                    ),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(bad(i, format!("{shown}: {err}"))),
                };
                let crlf = before.as_deref().is_some_and(|b| {
                    let t = String::from_utf8_lossy(b);
                    t.contains("\r\n") && t.matches("\r\n").count() == t.matches('\n').count()
                });
                let after = before.as_ref().map(|b| {
                    if crlf {
                        String::from_utf8_lossy(b)
                            .replace("\r\n", "\n")
                            .into_bytes()
                    } else {
                        b.clone()
                    }
                });
                plans.push(FilePlan {
                    path,
                    shown,
                    before,
                    after,
                    crlf,
                    verbs: Vec::new(),
                });
                plans.len() - 1
            }
        };
        apply(&mut plans[at], &e.op, i)?;
    }
    // A file left as it was (created and deleted again, or edited back)
    // is not part of the change.
    plans.retain(|p| p.before != on_disk(p));
    if plans.is_empty() {
        return Err(ToolError::BadInput(
            "the patch leaves every file as it was · nothing to change".into(),
        ));
    }
    Ok(plans)
}

/// Keeps every pre-image as one checkpoint group, then writes every file.
/// A failure before the first write changes nothing; a write that fails
/// after others succeeded puts those back from their pre-images.
fn write_all(
    fence: &Fence,
    plans: Vec<FilePlan>,
    note: &Option<String>,
) -> Result<ToolOutcome, ToolError> {
    let mut group: Option<u32> = None;
    let mut changes: Vec<FileChange> = Vec::new();
    let unkeep_all = |changes: &[FileChange]| {
        for c in changes {
            crate::unkeep(fence, c);
        }
    };
    for p in &plans {
        let after = on_disk(p);
        match crate::prepare_change_in(
            fence,
            &p.path,
            &p.shown,
            p.before.as_deref(),
            after.as_deref(),
            Some(&mut group),
        ) {
            Ok(c) => changes.push(c),
            Err(e) => {
                unkeep_all(&changes);
                return Err(ToolError::Unavailable(format!(
                    "{e} · patch not applied, no file changed"
                )));
            }
        }
    }
    let mut done: Vec<(PathBuf, String, Option<Vec<u8>>)> = Vec::new();
    for p in &plans {
        before_write(&p.path);
        let wrote = match on_disk(p) {
            Some(bytes) => (|| {
                if let Some(parent) = p.path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                // The folders exist now: a link raced into place cannot
                // carry the write elsewhere.
                still_here(fence, &p.path, &p.shown)?;
                atomic_write(&p.path, &bytes)
            })(),
            None => {
                still_here(fence, &p.path, &p.shown).and_then(|()| std::fs::remove_file(&p.path))
            }
        };
        match wrote {
            Ok(()) => done.push((p.path.clone(), p.shown.clone(), p.before.clone())),
            Err(e) => {
                let left = roll_back(fence, &done);
                if left.is_empty() {
                    unkeep_all(&changes);
                    let put_back = if done.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " · {} put back",
                            done.iter()
                                .map(|d| d.1.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    return Err(ToolError::Unavailable(format!(
                        "patch not applied: writing {} failed ({e}){put_back} · no file changed",
                        p.shown
                    )));
                }
                // Some files could not be put back: their checkpoints
                // stay, so /undo can still take them back.
                return Err(ToolError::Unavailable(format!(
                    "patch half applied: writing {} failed ({e}) and {} could not be put back · /undo takes the patch back",
                    p.shown,
                    left.join(", ")
                )));
            }
        }
    }
    Ok(outcome(&plans, changes, group, note))
}

fn outcome(
    plans: &[FilePlan],
    changes: Vec<FileChange>,
    group: Option<u32>,
    note: &Option<String>,
) -> ToolOutcome {
    let head = headline(plans.len(), note);
    let (mut removed, mut added) = (0, 0);
    let mut text = govrun_toon::inline(&[
        ("patch", plural(plans.len(), "file").into()),
        (
            "checkpoint",
            group.map_or("none".to_string(), |g| g.to_string()).into(),
        ),
    ]);
    text.push('\n');
    let mut diff: Vec<String> = Vec::new();
    let mut kept_notes: Vec<String> = Vec::new();
    let mut omitted = 0;
    for (p, c) in plans.iter().zip(&changes) {
        let (r, a) = delta(c);
        removed += r;
        added += a;
        let verb = match (&p.before, &p.after) {
            (None, Some(_)) => "created",
            (Some(_), None) => "deleted",
            _ => {
                if p.verbs.iter().all(|v| *v == "edited") {
                    "edited"
                } else {
                    "written"
                }
            }
        };
        text.push_str(&format!("{} · {verb} · -{r} +{a}", p.shown));
        if !c.note.is_empty() {
            text.push_str(&format!(" · {}", c.note));
        }
        text.push('\n');
        diff.push(format!("@@ {}", p.shown));
        diff.extend(c.diff.iter().cloned());
        omitted += c.omitted;
        if !c.kept_note.is_empty() && !kept_notes.contains(&c.kept_note) {
            kept_notes.push(c.kept_note.clone());
        }
    }
    let shown_diff = diff.len().min(MAX_DIFF_LINES);
    for l in &diff[..shown_diff] {
        text.push_str(l);
        text.push('\n');
    }
    if diff.len() > shown_diff {
        text.push_str(&format!(
            "{} more diff lines · read the files to see them\n",
            diff.len() - shown_diff
        ));
    }
    let summary = format!("{head} (-{removed} +{added} lines)");
    let mut out = ToolOutcome::new(text, summary);
    out.files_touched = plans.iter().map(|p| p.path.clone()).collect();
    if diff.len() > crate::CHANGE_DIFF_MAX {
        omitted += diff.len() - crate::CHANGE_DIFF_MAX;
        diff.truncate(crate::CHANGE_DIFF_MAX);
    }
    out.change = Some(FileChange {
        path: head,
        diff,
        omitted,
        note: String::new(),
        checkpoint: group,
        kept_note: kept_notes.join(" · "),
    });
    out
}

/// Each entry's path resolved through `fence`, in entry order (`None`
/// where the fence refuses it): what the behaviour rules judge.
pub fn entry_targets(input: &Value, fence: &Fence) -> Vec<Option<PathBuf>> {
    entry_paths(input)
        .into_iter()
        .map(|p| fence.resolve_write(p).ok())
        .collect()
}

/// The files a patch input names, as the model wrote them (behaviour rules
/// and summaries read them without a fence).
pub fn entry_paths(input: &Value) -> Vec<&str> {
    input
        .get("edits")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|e| e.get("path").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(v: Value) -> Input {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn entries_read_each_kind_and_refuse_a_mix() {
        let i = input(serde_json::json!({"edits": [
            {"path": "a", "old": "x", "new": "y"},
            {"path": "b", "content": "c"},
            {"path": "c", "delete": true},
        ]}));
        let e = entries(&i).unwrap();
        assert!(matches!(e[0].op, Op::Edit { .. }));
        assert!(matches!(e[1].op, Op::Write { .. }));
        assert_eq!(e[2].op, Op::Delete);
        let i = input(serde_json::json!({"edits": [
            {"path": "a", "old": "x", "new": "y"},
            {"path": "b", "old": "x", "content": "c"},
        ]}));
        let err = entries(&i).unwrap_err().to_string();
        assert!(err.contains("entry 2"), "{err}");
    }

    #[test]
    fn too_many_entries_are_refused() {
        let edits: Vec<Value> = (0..=MAX_ENTRIES)
            .map(|n| serde_json::json!({"path": format!("f{n}"), "content": ""}))
            .collect();
        let i = input(serde_json::json!({ "edits": edits }));
        assert!(entries(&i).is_err());
    }

    #[test]
    fn headline_counts_files_and_keeps_the_note_short() {
        assert_eq!(headline(1, &None), "patch · 1 file");
        let long = Some("x ".repeat(100));
        assert!(headline(7, &long).starts_with("patch · 7 files · x x"));
        assert!(headline(7, &long).ends_with('…'));
    }

    #[test]
    fn a_secret_in_the_note_is_redacted() {
        let h = headline(2, &Some("rotate AKIAQWERTYUIOPASDFGH now".into()));
        assert!(!h.contains("AKIAQWERTYUIOPASDFGH"), "{h}");
        assert!(h.contains("redacted"), "{h}");
    }

    #[test]
    fn entry_paths_lists_every_path() {
        let v = serde_json::json!({"edits": [{"path": "a"}, {"path": "b"}]});
        assert_eq!(entry_paths(&v), vec!["a", "b"]);
    }
}
