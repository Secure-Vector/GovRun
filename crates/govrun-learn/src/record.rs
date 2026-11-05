//! The learning record: one row per finished task, so a later
//! version can pick the approach that worked in this repository. This part
//! records only; it changes no decision.
//!
//! The record is `.govrun/learning/record.jsonl` in the workspace,
//! user-private (the folder 0700 with a `.gitignore` of `*`, the file
//! 0600), written only by the harness after a task finished, never by a
//! tool call, never read from the repository policy, and never read or
//! written when git tracks it (a cloned repository starts with an empty
//! record). A row holds a fingerprint of the task (a hash), never its
//! text. Every row is also an audit event (`learning`), so the audit stays
//! the source and the file is the fast index.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use govrun_core::EventKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The record's folder, under the workspace.
pub const LEARNING_DIR: &str = ".govrun/learning";
/// The record, one JSON row per line.
pub const RECORD_PATH: &str = ".govrun/learning/record.jsonl";
/// The proactive line's counters.
pub const STATE_PATH: &str = ".govrun/learning/state.json";
/// The approach every task runs with in this release: no enforced loop
/// variant. (`strategy` is the context strategist's word, never this.)
pub const APPROACH_PLAIN: &str = "plain";
/// The proactive line, shown on the notice row.
pub const RATE_LINE: &str = "rate the last task? 1 bad · 2 ok · 3 good · Enter skips";
/// `/rate` with no finished task.
pub const NOTHING_TO_RATE: &str = "nothing to rate yet";
/// How the record says a tracked record folder is left alone.
pub const TRACKED_NOTICE: &str =
    "learning record: .govrun/learning is tracked by git · ignored, nothing recorded";

/// `/undo` this soon after a task's end marks its row `undo_after`.
pub const UNDO_WINDOW: Duration = Duration::minutes(2);
/// The same task run again this soon marks the earlier row `rerun`.
pub const RERUN_WINDOW: Duration = Duration::minutes(30);
/// A file the task edited, changed outside GovRun this soon after the
/// end, marks the row `re_edited`.
pub const RE_EDIT_WINDOW: Duration = Duration::minutes(10);

/// The quiet signals' flags.
pub const QUIET_UNDO: &str = "undo_after";
pub const QUIET_RERUN: &str = "rerun";
pub const QUIET_RE_EDITED: &str = "re_edited";

/// One finished task (or one attempt of a bench task).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub at: DateTime<Utc>,
    /// A hash of the normalised task text and the files it names.
    pub task_fingerprint: String,
    /// The catalog id of the model.
    pub model: String,
    /// 1-based; one row per attempt.
    pub attempt: u32,
    /// The arm that ran (`plain` outside the bench).
    pub approach: String,
    /// `passed`, `failed` or `none`.
    pub check: String,
    /// The check's exit code, when one ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// 1 bad, 2 ok, 3 good; null until rated.
    #[serde(default)]
    pub rating: Option<u8>,
    /// `undo_after`, `rerun`, `re_edited`, filled in later.
    #[serde(default)]
    pub quiet: Vec<String>,
    pub cost_usd: f64,
    pub turns: u32,
    /// `met`, `max-turns`, `stuck`, `idle`, `user`, `budget` or `error`.
    pub stop: String,
    /// Tool calls the task ran.
    #[serde(default)]
    pub tools: u32,
    /// `session`, `queue`, `goal`, `subagent` or `bench`.
    #[serde(default)]
    pub source: String,
    /// The bench task's name (bench rows only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

impl Row {
    /// The row's audit event.
    pub fn event(&self) -> EventKind {
        EventKind::Learning {
            fingerprint: self.task_fingerprint.clone(),
            model: self.model.clone(),
            attempt: self.attempt,
            approach: self.approach.clone(),
            check: self.check.clone(),
            exit: self.exit,
            cost_usd: if self.cost_usd.is_finite() {
                self.cost_usd
            } else {
                0.0
            },
            turns: self.turns,
            stop: self.stop.clone(),
            source: self.source.clone(),
        }
    }

    /// The rating's audit event.
    pub fn rating_event(&self, value: u8) -> EventKind {
        EventKind::Rating {
            value,
            approach: self.approach.clone(),
            task: self.task_fingerprint.clone(),
        }
    }

    /// One line: `2026-10-21 14:02 · <model> · plain · attempt 1 · check
    /// passed · rated 3 · $0.04 · 3 turns · met`.
    pub fn line(&self) -> String {
        let mut s = format!(
            "{} · {} · {} · attempt {} · check {}",
            self.at.format("%Y-%m-%d %H:%M"),
            self.model,
            self.approach,
            self.attempt,
            self.check
        );
        if let Some(r) = self.rating {
            s.push_str(&format!(" · rated {r}"));
        }
        s.push_str(&format!(
            " · ${:.2} · {} · {}",
            self.cost_usd,
            if self.turns == 1 {
                "1 turn".to_string()
            } else {
                format!("{} turns", self.turns)
            },
            self.stop
        ));
        if !self.quiet.is_empty() {
            s.push_str(&format!(" · {}", self.quiet.join(", ")));
        }
        s
    }
}

/// The receipt's line for a recorded task.
pub fn receipt_line(approach: &str, check: &str) -> String {
    format!("recorded for learning · approach {approach} · check {check} · rate it with /rate")
}

/// The words a task names that look like files: a path with a `/`, or a
/// name with an extension (`src/lib.rs`, `README.md`), sorted, once each.
pub fn files_named(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            w.trim_start_matches('@')
                .trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '(' | ')' | '"' | '\'' | '`'))
                .trim_end_matches(['.', '!', '?'])
        })
        .filter(|w| !w.is_empty() && !w.contains("://"))
        .filter(|w| {
            let ext = w.rsplit_once('.').is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && b.len() <= 8
                    && b.chars().all(|c| c.is_ascii_alphanumeric())
            });
            w.contains('/') || ext
        })
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The task's fingerprint: a hash of its text (lower case, spaces
/// collapsed) and the files it names. 16 hex characters; the text is
/// never kept.
pub fn fingerprint(text: &str) -> String {
    let norm = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut h = Sha256::new();
    h.update(norm.as_bytes());
    h.update(b"\n");
    h.update(files_named(text).join("\n").as_bytes());
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The record file of `workspace`.
pub fn record_path(workspace: &Path) -> PathBuf {
    workspace.join(RECORD_PATH)
}

/// True when git tracks anything under `.govrun/learning`: the record is
/// then the repository's, never this user's, and is left alone.
pub fn tracked(workspace: &Path) -> bool {
    if !workspace.join(".git").exists() {
        return false;
    }
    std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["ls-files", "--error-unmatch", "--", LEARNING_DIR])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A real folder (never a link), made 0700 when new.
fn private_dir(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => Err(io::Error::other(format!(
            "{} is a link or not a folder",
            p.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(p)
            }
            #[cfg(not(unix))]
            {
                fs::DirBuilder::new().create(p)
            }
        }
        Err(e) => Err(e),
    }
}

/// Options for a private file: 0600 when made, links not followed.
fn private_opts() -> OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    o
}

/// The record's folder, made private with its `.gitignore`.
fn ensure_dir(workspace: &Path) -> io::Result<PathBuf> {
    let govrun = workspace.join(".govrun");
    let dir = workspace.join(LEARNING_DIR);
    private_dir(&govrun)?;
    private_dir(&dir)?;
    let ignore = dir.join(".gitignore");
    if fs::symlink_metadata(&ignore).is_err()
        && let Ok(mut f) = private_opts().write(true).create_new(true).open(&ignore)
    {
        let _ = f.write_all(b"*\n");
    }
    Ok(dir)
}

/// Appends `row` to the record. Refused when git tracks the record.
pub fn append(workspace: &Path, row: &Row) -> io::Result<()> {
    if tracked(workspace) {
        return Err(io::Error::other(TRACKED_NOTICE));
    }
    ensure_dir(workspace)?;
    let mut line = serde_json::to_string(row).map_err(io::Error::other)?;
    line.push('\n');
    let mut f = private_opts()
        .append(true)
        .create(true)
        .open(record_path(workspace))?;
    f.write_all(line.as_bytes())
}

/// Appends `row` to the record file `path` itself (the bench's run
/// record, `<out>.record.jsonl`): the file 0600, its folder made when
/// missing.
pub fn append_file(path: &Path, row: &Row) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(row).map_err(io::Error::other)?;
    line.push('\n');
    let mut f = private_opts().append(true).create(true).open(path)?;
    f.write_all(line.as_bytes())
}

/// The rows of a record file (the bench's run record).
pub fn load_file(path: &Path) -> Vec<Row> {
    fs::read_to_string(path)
        .map(|t| {
            t.lines()
                .filter_map(|l| serde_json::from_str::<Row>(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Every row that reads (a torn or foreign line is skipped); empty when
/// there is none or git tracks the record.
pub fn load(workspace: &Path) -> Vec<Row> {
    if tracked(workspace) {
        return Vec::new();
    }
    let Ok(text) = fs::read_to_string(record_path(workspace)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| serde_json::from_str::<Row>(l).ok())
        .collect()
}

/// The last row, after `f` changed it; the file is rewritten (0600) only
/// when `f` says it changed something. `None` when there is no row.
pub fn update_last(workspace: &Path, f: impl FnOnce(&mut Row) -> bool) -> io::Result<Option<Row>> {
    if tracked(workspace) {
        return Ok(None);
    }
    let path = record_path(workspace);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let Some((i, mut row)) = lines
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, l)| serde_json::from_str::<Row>(l).ok().map(|r| (i, r)))
    else {
        return Ok(None);
    };
    if f(&mut row) {
        lines[i] = serde_json::to_string(&row).map_err(io::Error::other)?;
        let mut out = lines.join("\n");
        out.push('\n');
        crate::apply::write_atomic(&path, &out)?;
    }
    Ok(Some(row))
}

/// Rates the last row: `value` 1..3. The rated row, or `None` when there
/// is no row.
pub fn rate_last(workspace: &Path, value: u8) -> io::Result<Option<Row>> {
    update_last(workspace, |r| {
        r.rating = Some(value);
        true
    })
}

/// Adds the quiet flag `flag` to the last row (once).
pub fn quiet_last(workspace: &Path, flag: &str) -> io::Result<Option<Row>> {
    update_last(workspace, |r| {
        if r.quiet.iter().any(|q| q == flag) {
            return false;
        }
        r.quiet.push(flag.to_string());
        true
    })
}

/// `/rate`'s argument: 1, 2 or 3.
pub fn parse_rating(arg: Option<&str>) -> Result<u8, String> {
    match arg.map(str::trim) {
        Some("1") => Ok(1),
        Some("2") => Ok(2),
        Some("3") => Ok(3),
        _ => Err("rate takes 1, 2 or 3: /rate 1 bad · 2 ok · 3 good".to_string()),
    }
}

/// The record section, for `/learn` and `govrun learn --record`: rows,
/// pass counts by model and approach, ratings, and the last 5 rows.
pub fn render(rows: &[Row]) -> Vec<String> {
    if rows.is_empty() {
        return vec![format!("record · no rows yet · {RECORD_PATH}")];
    }
    let rated: Vec<u8> = rows.iter().filter_map(|r| r.rating).collect();
    let ratings = if rated.is_empty() {
        "no ratings".to_string()
    } else {
        let mean = rated.iter().map(|&r| f64::from(r)).sum::<f64>() / rated.len() as f64;
        format!("ratings {} · mean {mean:.1}", rated.len())
    };
    let mut out = vec![format!(
        "record · {} · {ratings}",
        if rows.len() == 1 {
            "1 row".to_string()
        } else {
            format!("{} rows", rows.len())
        }
    )];
    out.push("by model and approach:".to_string());
    let mut keys: Vec<(String, String)> = Vec::new();
    for r in rows {
        let k = (r.model.clone(), r.approach.clone());
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.sort();
    for (model, approach) in keys {
        let of: Vec<&Row> = rows
            .iter()
            .filter(|r| r.model == model && r.approach == approach)
            .collect();
        let checked = of.iter().filter(|r| r.check != "none").count();
        let passed = of.iter().filter(|r| r.check == "passed").count();
        out.push(format!(
            "  {model} · {approach} · passed {passed} of {checked} checked · {} rows",
            of.len()
        ));
    }
    out.push("last 5:".to_string());
    for r in rows.iter().rev().take(5) {
        out.push(format!("  {}", r.line()));
    }
    out
}

/// The proactive line's counters, kept beside the record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LineState {
    /// Completed tasks since the last line (or the start).
    #[serde(default)]
    pub since: u32,
    /// When the last line showed.
    #[serde(default)]
    pub last: Option<DateTime<Utc>>,
    /// The last line was skipped: the next due slot is passed over.
    #[serde(default)]
    pub skipped: bool,
}

impl LineState {
    /// A task finished: true when the line shows now. It shows only when
    /// it is on, the task ran a tool and had no check, at least `every`
    /// tasks finished since the last line, none showed in the last day,
    /// and the last one was not skipped (a skipped line passes over the
    /// next slot).
    pub fn task_done(
        &mut self,
        on: bool,
        ran_tools: bool,
        had_check: bool,
        every: u32,
        now: DateTime<Utc>,
    ) -> bool {
        self.since = self.since.saturating_add(1);
        if !on || !ran_tools || had_check || self.since < every.max(1) {
            return false;
        }
        if self.last.is_some_and(|l| now - l < Duration::hours(24)) {
            return false;
        }
        self.since = 0;
        if std::mem::take(&mut self.skipped) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// The counters on disk (none yet: zero).
pub fn load_state(workspace: &Path) -> LineState {
    fs::read_to_string(workspace.join(STATE_PATH))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Writes the counters (0600), unless git tracks the record.
pub fn save_state(workspace: &Path, s: &LineState) -> io::Result<()> {
    if tracked(workspace) {
        return Ok(());
    }
    ensure_dir(workspace)?;
    let text = serde_json::to_string(s).map_err(io::Error::other)?;
    crate::apply::write_atomic(&workspace.join(STATE_PATH), &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(model: &str, approach: &str, check: &str, rating: Option<u8>) -> Row {
        Row {
            at: Utc::now(),
            task_fingerprint: fingerprint("fix the bug in src/lib.rs"),
            model: model.into(),
            attempt: 1,
            approach: approach.into(),
            check: check.into(),
            exit: (check != "none").then_some(if check == "passed" { 0 } else { 1 }),
            rating,
            quiet: Vec::new(),
            cost_usd: 0.01,
            turns: 2,
            stop: "met".into(),
            tools: 1,
            source: "session".into(),
            task: None,
        }
    }

    #[test]
    fn the_fingerprint_hashes_text_and_files_and_keeps_neither() {
        let a = fingerprint("Fix  the bug in src/lib.rs");
        assert_eq!(a, fingerprint("fix the bug in src/lib.rs"));
        assert_ne!(a, fingerprint("fix the bug in src/main.rs"));
        assert_eq!(a.len(), 16);
        assert!(!a.contains("bug"));
        assert_eq!(
            files_named("see @README.md, then src/a.rs and https://x.io/y."),
            ["README.md", "src/a.rs"]
        );
    }

    #[test]
    fn learn_record_prints_counts_by_model_and_approach() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        assert_eq!(
            render(&load(ws)),
            [format!("record · no rows yet · {RECORD_PATH}")]
        );
        for r in [
            row("claude-sonnet-5", "plain", "passed", Some(3)),
            row("claude-sonnet-5", "plain", "failed", None),
            row("claude-sonnet-5", "test-first", "passed", None),
            row("gpt-oss:20b", "plain", "none", Some(1)),
        ] {
            append(ws, &r).unwrap();
        }
        let lines = render(&load(ws));
        assert_eq!(lines[0], "record · 4 rows · ratings 2 · mean 2.0");
        assert_eq!(lines[1], "by model and approach:");
        assert_eq!(
            &lines[2..5],
            [
                "  claude-sonnet-5 · plain · passed 1 of 2 checked · 2 rows",
                "  claude-sonnet-5 · test-first · passed 1 of 1 checked · 1 rows",
                "  gpt-oss:20b · plain · passed 0 of 0 checked · 1 rows",
            ]
        );
        assert_eq!(lines[5], "last 5:");
        assert_eq!(lines.len(), 10);
        assert!(lines[6].contains("gpt-oss:20b · plain · attempt 1 · check none · rated 1"));
        // `govrun learn --record` prints the same lines.
        let mut out = Vec::new();
        assert_eq!(crate::cli::record_cli(ws, &mut out), 0);
        assert_eq!(String::from_utf8(out).unwrap(), lines.join("\n") + "\n");
    }

    #[test]
    fn the_line_waits_n_tasks_a_day_and_a_skip_and_never_follows_a_check() {
        let t0 = Utc::now();
        let mut s = LineState::default();
        assert!(!s.task_done(true, true, false, 3, t0));
        assert!(!s.task_done(true, true, false, 3, t0));
        // A check already gave the reward; no tool ran.
        assert!(!s.task_done(true, true, true, 3, t0));
        assert!(!s.task_done(true, false, false, 3, t0));
        assert!(s.task_done(true, true, false, 3, t0));
        for _ in 0..5 {
            assert!(!s.task_done(true, true, false, 3, t0 + Duration::hours(1)));
        }
        assert!(s.task_done(true, true, false, 3, t0 + Duration::hours(25)));
        // A skip passes over the next due slot.
        s.skipped = true;
        let t1 = t0 + Duration::hours(50);
        for _ in 0..3 {
            assert!(!s.task_done(true, true, false, 3, t1));
        }
        assert!(!s.skipped);
        assert!(!s.task_done(true, true, false, 3, t1));
        assert!(!s.task_done(true, true, false, 3, t1));
        assert!(s.task_done(true, true, false, 3, t1));
        // Off: never.
        let mut off = LineState::default();
        assert!((0..20).all(|_| !off.task_done(false, true, false, 1, t1)));
    }

    #[cfg(unix)]
    #[test]
    fn the_record_folder_is_private_and_ignored() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        append(ws, &row("m", "plain", "none", None)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&ws.join(LEARNING_DIR)), 0o700);
        assert_eq!(mode(&record_path(ws)), 0o600);
        assert_eq!(
            fs::read_to_string(ws.join(LEARNING_DIR).join(".gitignore")).unwrap(),
            "*\n"
        );
        rate_last(ws, 2).unwrap();
        assert_eq!(mode(&record_path(ws)), 0o600);
        assert_eq!(load(ws)[0].rating, Some(2));
        quiet_last(ws, QUIET_RERUN).unwrap();
        quiet_last(ws, QUIET_RERUN).unwrap();
        assert_eq!(load(ws)[0].quiet, [QUIET_RERUN]);
    }
}
