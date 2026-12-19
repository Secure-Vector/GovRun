//! The session receipt: one screen that says what a session did, decided,
//! cost, saved and learned, read from its records only (the audit task,
//! the checkpoint index, the session logs and the lessons the history
//! holds), never from the model's prose.
//!
//! The same rows go to the transcript (`/receipt`), to the terminal on
//! quit, to `.govrun/sessions/<id>.receipt.md` and to the clipboard as
//! markdown. Every piece of recorded text passes through
//! [`crate::pane::shown`] (secrets redacted, control characters replaced)
//! when the receipt is built, so all of them carry the same text.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use govrun_audit::LocalAudit;
use govrun_core::savings::SavingsLedger;
use govrun_core::{Event, EventKind, FinishReason, VerdictKind};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use uuid::Uuid;

use crate::pane::{shown, wrap};

/// The columns the receipt is laid out in (file, clipboard, quit).
pub const WIDTH: usize = 80;
/// Rows shown in `changes` before the fold.
pub const FOLD_CHANGES: usize = 8;
/// Rows shown in `decisions` before the fold.
pub const FOLD_DECISIONS: usize = 8;
/// Rows shown in `learned` before the fold.
pub const FOLD_LEARNED: usize = 5;
/// The fewest terminal rows that get the whole receipt on quit.
pub const QUIT_MIN_ROWS: u16 = 24;
/// The state word of a receipt taken while the session runs.
pub const RUNNING: &str = "running";

/// What a piece of the receipt is drawn in: the three text tones and the
/// state colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Headings: the text tone.
    Heading,
    /// Rows: the secondary tone.
    Row,
    /// Folds and times: the muted tone.
    Muted,
    /// `allowed …`: the allow colour.
    Allow,
    /// `denied by you`: the ask colour.
    Ask,
    /// `✗`: the block colour.
    Block,
    /// ` [d]`: the decision model's tag, amber (`d` where there is colour).
    Tag,
}

/// One piece of a row: kept whole, or clipped from the left (a path or a
/// target) when the row does not fit.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cell {
    Fixed(String, Tone),
    Clip(String, Tone),
}

impl Cell {
    fn text(&self) -> &str {
        match self {
            Cell::Fixed(t, _) | Cell::Clip(t, _) => t,
        }
    }

    fn tone(&self) -> Tone {
        match self {
            Cell::Fixed(_, t) | Cell::Clip(_, t) => *t,
        }
    }
}

/// One row: its cells, whether it wraps (prose) or clips, how deep it
/// sits, and whether it is a fold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    cells: Vec<Cell>,
    wrap: bool,
    depth: usize,
    fold: bool,
}

impl Row {
    fn new(cells: Vec<Cell>) -> Row {
        Row {
            cells,
            wrap: false,
            depth: 0,
            fold: false,
        }
    }

    fn text(t: impl Into<String>, tone: Tone) -> Row {
        Row::new(vec![Cell::Fixed(t.into(), tone)])
    }

    fn prose(t: impl Into<String>, depth: usize) -> Row {
        Row {
            cells: vec![Cell::Fixed(t.into(), Tone::Row)],
            wrap: true,
            depth,
            fold: false,
        }
    }

    fn fold(m: usize, command: &str) -> Row {
        Row {
            cells: vec![Cell::Fixed(
                format!("{} {m} more · {command}", govrun_tui::glyph("…", "...")),
                Tone::Muted,
            )],
            wrap: false,
            depth: 0,
            fold: true,
        }
    }

    /// The row's text on one line.
    pub fn plain(&self) -> String {
        self.cells.iter().map(Cell::text).collect()
    }

    /// The row laid out in `w` columns: one line, or more when it wraps.
    fn layout(&self, w: usize) -> Vec<Vec<(String, Tone)>> {
        let w = w.max(4);
        let total: usize = self.cells.iter().map(|c| c.text().width()).sum();
        if total <= w {
            return vec![
                self.cells
                    .iter()
                    .map(|c| (c.text().to_string(), c.tone()))
                    .collect(),
            ];
        }
        if self.wrap {
            let tone = self.cells.first().map_or(Tone::Row, Cell::tone);
            return wrap(&self.plain(), w)
                .into_iter()
                .map(|l| vec![(l, tone)])
                .collect();
        }
        let clip = self.cells.iter().position(|c| matches!(c, Cell::Clip(..)));
        let rest = total - clip.map_or(0, |i| self.cells[i].text().width());
        match clip {
            Some(i) if rest + 2 <= w => vec![
                self.cells
                    .iter()
                    .enumerate()
                    .map(|(k, c)| {
                        let t = if k == i {
                            clip_left(c.text(), w - rest)
                        } else {
                            c.text().to_string()
                        };
                        (t, c.tone())
                    })
                    .collect(),
            ],
            _ => vec![vec![(
                clip_right(&self.plain(), w),
                self.cells.first().map_or(Tone::Row, Cell::tone),
            )]],
        }
    }
}

/// `s` in at most `cols` columns, cut from the left behind `…`.
pub fn clip_left(s: &str, cols: usize) -> String {
    if s.width() <= cols {
        return s.to_string();
    }
    let room = cols.saturating_sub(1);
    let mut kept: Vec<char> = Vec::new();
    let mut w = 0;
    for ch in s.chars().rev() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > room {
            break;
        }
        w += cw;
        kept.push(ch);
    }
    kept.reverse();
    format!(
        "{}{}",
        govrun_tui::glyph("…", "<"),
        kept.into_iter().collect::<String>()
    )
}

/// `s` in at most `cols` columns, cut from the right before `…`.
fn clip_right(s: &str, cols: usize) -> String {
    if s.width() <= cols {
        return s.to_string();
    }
    let room = cols.saturating_sub(1);
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > room {
            break;
        }
        w += cw;
        out.push(ch);
    }
    out.push_str(govrun_tui::glyph("…", "~"));
    out
}

/// What kind of line a laid-out receipt line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Title,
    /// The progress line and the closing line.
    Text,
    Blank,
    Heading,
    Row,
    /// A wrapped row's next line.
    Cont,
    Fold,
}

/// One laid-out line: its kind, its depth and its pieces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub depth: usize,
    pub spans: Vec<(String, Tone)>,
}

impl Line {
    /// The lead a plain line carries: rows two columns in, deeper rows
    /// two more, a wrapped row's next lines two more again.
    pub fn plain_lead(&self) -> String {
        let d = "  ".repeat(self.depth);
        match self.kind {
            Kind::Row | Kind::Fold => format!("  {d}"),
            Kind::Cont => format!("  {d}  "),
            _ => String::new(),
        }
    }

    /// The lead a markdown line carries: `#`, `##`, `-` rows.
    pub fn markdown_lead(&self) -> String {
        let d = "  ".repeat(self.depth);
        match self.kind {
            Kind::Title => "# ".to_string(),
            Kind::Heading => "## ".to_string(),
            Kind::Row | Kind::Fold => format!("{d}- "),
            Kind::Cont => format!("{d}  "),
            _ => String::new(),
        }
    }

    /// The line's text, without its lead.
    pub fn text(&self) -> String {
        self.spans.iter().map(|(t, _)| t.as_str()).collect()
    }
}

/// A session's receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    /// The session id.
    pub session: String,
    title: Row,
    progress: Row,
    sections: Vec<(&'static str, Vec<Row>)>,
    closing: Row,
}

impl Receipt {
    /// Adds the `queue` section before `learned` (at the end when there
    /// is none): one row per task, `<n>  <state>  <text>  <spend>`. Empty
    /// `rows` leave the receipt as it is.
    pub fn set_queue(&mut self, rows: &[(usize, String, String, u64)]) {
        if rows.is_empty() {
            return;
        }
        let rows: Vec<Row> = rows
            .iter()
            .map(|(n, state, text, spend)| {
                Row::new(vec![
                    Cell::Fixed(format!("{n:>2}  {:<7}  ", shown(state)), Tone::Row),
                    Cell::Fixed(
                        shown(&crate::queue::clip(text, crate::queue::TEXT_COLS)),
                        Tone::Row,
                    ),
                    Cell::Fixed(
                        format!("  {}", govrun_core::savings::usd2(*spend)),
                        Tone::Muted,
                    ),
                ])
            })
            .collect();
        self.sections.retain(|(name, _)| *name != "queue");
        let at = self
            .sections
            .iter()
            .position(|(name, _)| *name == "learned")
            .unwrap_or(self.sections.len());
        self.sections.insert(at, ("queue", rows));
    }

    /// The receipt laid out in `width` columns.
    pub fn lines(&self, width: usize) -> Vec<Line> {
        let mut out = Vec::new();
        let push_row = |out: &mut Vec<Line>, row: &Row, kind: Kind, lead: usize| {
            for (i, spans) in row
                .layout(width.saturating_sub(lead))
                .into_iter()
                .enumerate()
            {
                out.push(Line {
                    kind: if i == 0 { kind } else { Kind::Cont },
                    depth: row.depth,
                    spans,
                });
            }
        };
        push_row(&mut out, &self.title, Kind::Title, 2);
        push_row(&mut out, &self.progress, Kind::Text, 0);
        for (name, rows) in &self.sections {
            out.push(Line {
                kind: Kind::Blank,
                depth: 0,
                spans: Vec::new(),
            });
            out.push(Line {
                kind: Kind::Heading,
                depth: 0,
                spans: vec![(name.to_string(), Tone::Heading)],
            });
            for r in rows {
                let kind = if r.fold { Kind::Fold } else { Kind::Row };
                // A wrapped row's next lines sit two columns deeper.
                let lead = 2 + 2 * r.depth + if r.wrap { 2 } else { 0 };
                push_row(&mut out, r, kind, lead);
            }
        }
        out.push(Line {
            kind: Kind::Blank,
            depth: 0,
            spans: Vec::new(),
        });
        push_row(&mut out, &self.closing, Kind::Text, 0);
        out
    }

    /// The receipt as plain text lines, `width` columns at most.
    pub fn plain(&self, width: usize) -> Vec<String> {
        self.lines(width)
            .iter()
            .map(|l| format!("{}{}", l.plain_lead(), l.text()))
            .collect()
    }

    /// The receipt as plain text at [`WIDTH`].
    pub fn text(&self) -> String {
        self.plain(WIDTH).join("\n")
    }

    /// The receipt as markdown: the same text the screen shows, `#` for
    /// the title, `##` for sections, `-` rows.
    pub fn markdown(&self) -> String {
        let mut s: String = self
            .lines(WIDTH)
            .iter()
            .map(|l| format!("{}{}", l.markdown_lead(), l.text()))
            .collect::<Vec<_>>()
            .join("\n");
        s.push('\n');
        s
    }

    /// The title line on its own.
    pub fn header(&self) -> String {
        self.lines(WIDTH)
            .first()
            .map(Line::text)
            .unwrap_or_default()
    }

    /// What quit prints before the exit lines: the whole receipt when the
    /// terminal has [`QUIT_MIN_ROWS`] rows or more, else the title and
    /// how to read it.
    pub fn quit_lines(&self, rows: Option<u16>) -> Vec<String> {
        if rows.is_some_and(|r| r >= QUIT_MIN_ROWS) {
            self.plain(WIDTH)
        } else {
            vec![
                self.header(),
                format!(
                    "the receipt: govrun receipt {}",
                    crate::session::short_id(&self.session)
                ),
            ]
        }
    }

    /// Writes the markdown to `.govrun/sessions/<id>.receipt.md` (0600):
    /// a new file under a temporary name in the same folder, then renamed
    /// over the target, so a link or a hard-linked file there is replaced,
    /// never written through. The path written.
    pub fn write(&self, workspace: &Path) -> std::io::Result<PathBuf> {
        use std::io::Write;
        let path = receipt_path(workspace, &self.session)
            .ok_or_else(|| std::io::Error::other("not a session id"))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let tmp = path.with_file_name(format!(
            ".{}.receipt.md.{}-{nanos}.tmp",
            self.session,
            std::process::id()
        ));
        let mut o = std::fs::OpenOptions::new();
        o.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let written = o.open(&tmp).and_then(|mut f| {
            f.write_all(self.markdown().as_bytes())?;
            f.sync_all()
        });
        let done = written.and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = done {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(path)
    }
}

/// `.govrun/sessions/<id>.receipt.md`, or `None` when `session` is not a
/// plain id (letters, digits, `-`).
pub fn receipt_path(workspace: &Path, session: &str) -> Option<PathBuf> {
    let ok = !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then(|| crate::session::sessions_dir(workspace).join(format!("{session}.receipt.md")))
}

/// Removes the receipts whose session log is gone (they go with it); the
/// number removed. A link is left alone.
pub fn prune_orphans(workspace: &Path) -> usize {
    let dir = crate::session::sessions_dir(workspace);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut n = 0;
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_suffix(".receipt.md") else {
            continue;
        };
        if !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if dir.join(format!("{id}.jsonl")).exists() {
            continue;
        }
        if std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// The session logs of this repo (not a child's), oldest first.
fn session_logs(workspace: &Path) -> Vec<(u64, String)> {
    let Ok(entries) = std::fs::read_dir(crate::session::sessions_dir(workspace)) else {
        return Vec::new();
    };
    let mut out: Vec<(u64, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let id = name.strip_suffix(".jsonl")?;
            if id.is_empty() || id.contains('.') || !e.file_type().ok()?.is_file() {
                return None;
            }
            let at = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            Some((at, id.to_string()))
        })
        .collect();
    out.sort();
    out
}

/// Which session this is in the repo, from 1, counting its own log.
pub fn ordinal(workspace: &Path, session: &str) -> usize {
    let logs = session_logs(workspace);
    match logs.iter().position(|(_, id)| id == session) {
        Some(i) => i + 1,
        None => logs.len() + 1,
    }
}

/// The session `which` names: `last` (the newest session log here), a
/// full id or a unique prefix.
pub fn resolve(workspace: &Path, which: &str) -> Result<String, String> {
    if which.trim() == "last" {
        return session_logs(workspace)
            .last()
            .map(|(_, id)| id.clone())
            .ok_or_else(|| "no session in this repo yet".to_string());
    }
    crate::session::find(workspace, which).map(|s| s.id)
}

/// One checkpoint as the receipt needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub n: u32,
    pub path: PathBuf,
    pub existed: bool,
}

/// Everything a receipt is built from.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// The session's audit task, oldest first.
    pub events: Vec<Event>,
    pub workspace: PathBuf,
    pub session: String,
    /// The checkpoint index, oldest first.
    pub checkpoints: Vec<Kept>,
    /// Which session this is in the repo.
    pub ordinal: usize,
    /// The lessons the repo holds.
    pub lessons: usize,
    /// The lines of the lessons this session's records made.
    pub learned: Vec<String>,
    /// `(spent, limit)` in micro-dollars, when a session limit is set.
    pub budget: Option<(u64, u64)>,
    /// The end state word; `None` reads it from the records.
    pub state: Option<String>,
    /// Why the audit could not be read, when it could not.
    pub audit_error: Option<String>,
    /// What the audit is missing, in words (`audit write failed: 2 rows
    /// missing`, `3 unreadable rows skipped`), when anything is.
    pub audit_notes: Vec<String>,
    /// The `spend` lines this process wrote to the session log, when the
    /// log could be read: more than the `ModelCall` rows means a call was
    /// cut before its audit row landed.
    pub spend_lines: Option<usize>,
    /// Every subagent the session started, at any depth, with its own
    /// audit rows' spend: the receipt's spend counts them and lists each.
    pub children: Vec<govrun_core::subspend::ChildRows>,
}

/// Where to read a receipt from.
pub struct Source<'a> {
    pub workspace: &'a Path,
    pub audit: &'a LocalAudit,
    pub task: Uuid,
    pub session: &'a str,
    pub state: Option<&'a str>,
    pub budget: Option<(u64, u64)>,
}

/// Reads the records and builds the receipt; an unreadable audit is a
/// row saying so.
pub fn load(src: &Source) -> Receipt {
    let read = src
        .audit
        .read_task_counted(src.task)
        .map_err(|e| e.to_string());
    let mut notes: Vec<String> = src.audit.health().indicator().into_iter().collect();
    let events = read.map(|r| {
        notes.extend(r.note().map(|n| format!("{n} skipped")));
        r.events
    });
    notes.extend(chain_note(src.audit, src.task));
    load_with(src, events, notes)
}

/// The audit chain's line (`audit chain · intact · head <32 hex>`, `·
/// broken at row N`, `· unchained`), when the task's file can be read.
fn chain_note(audit: &LocalAudit, task: Uuid) -> Option<String> {
    audit
        .verify_task(task)
        .ok()
        .map(|r| r.chain_line(govrun_audit::HEAD_RECEIPT))
}

/// [`load`] with the audit already read.
fn load_with(
    src: &Source,
    events: Result<Vec<Event>, String>,
    audit_notes: Vec<String>,
) -> Receipt {
    let (events, audit_error) = match events {
        Ok(e) => (e, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let checkpoints = govrun_tools::checkpoint::Checkpoints::new(src.workspace, src.session)
        .list()
        .into_iter()
        .map(|c| Kept {
            n: c.n,
            path: c.path,
            existed: c.existed,
        })
        .collect();
    let since = chrono::Duration::days(crate::LessonsCfg::load(src.workspace).since_days);
    let lessons = govrun_learn::Lessons::load_from(
        src.workspace,
        Some(src.audit.dir()),
        Some(since),
        Utc::now(),
    )
    .map(|(inputs, audit)| govrun_learn::Lessons::distil(&inputs, &audit))
    .unwrap_or_default();
    let task = src.task.to_string();
    let learned = lessons
        .iter()
        .filter(|l| {
            l.evidence
                .iter()
                .any(|e| e.session == src.session || e.session == task)
        })
        .map(|l| l.text.clone())
        .collect();
    let spend_lines = std::fs::read_to_string(
        crate::session::sessions_dir(src.workspace).join(format!("{}.jsonl", src.session)),
    )
    .ok()
    .map(|log| spend_lines_since(&log, process_anchor(&events)));
    let read = |id: Uuid| src.audit.read_task(id).unwrap_or_default();
    let children = govrun_core::subspend::subagent_rows(&events, &read);
    build(&Facts {
        events,
        workspace: src.workspace.to_path_buf(),
        session: src.session.to_string(),
        checkpoints,
        ordinal: ordinal(src.workspace, src.session),
        lessons: lessons.len(),
        learned,
        budget: src.budget,
        state: src.state.map(str::to_string),
        audit_error,
        audit_notes,
        spend_lines,
        children,
    })
}

/// When this process's task was already running: its first `ModelCall`
/// row, else its last row (a model line after it is a later `/effort`,
/// which can only undercount).
fn process_anchor(events: &[Event]) -> Option<DateTime<Utc>> {
    events
        .iter()
        .find(|e| matches!(e.kind, EventKind::ModelCall { .. }))
        .or(events.last())
        .map(|e| e.at)
}

/// The `spend` lines after the session log's last model (`start`) line at
/// or before `anchor` (the last one when `None`): the lines this process
/// wrote, not a resumed session's earlier ones.
fn spend_lines_since(log: &str, anchor: Option<DateTime<Utc>>) -> usize {
    let mut n = 0;
    for line in log.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match v.get("t").and_then(|t| t.as_str()) {
            Some("start") => {
                let ts = v
                    .get("ts")
                    .and_then(|t| t.as_str())
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&Utc));
                if anchor.is_none_or(|a| ts.is_none_or(|t| t <= a)) {
                    n = 0;
                }
            }
            Some("spend") => n += 1,
            _ => {}
        }
    }
    n
}

/// The workspace `dir` is in: the nearest folder, `dir` or above, that
/// holds `.govrun/sessions/`; `dir` itself when none does.
pub fn workspace_root(dir: &Path) -> PathBuf {
    dir.ancestors()
        .find(|d| {
            std::fs::symlink_metadata(crate::session::sessions_dir(d)).is_ok_and(|m| m.is_dir())
        })
        .unwrap_or(dir)
        .to_path_buf()
}

/// `govrun receipt <session|last>`, run in `dir`: the receipt written on
/// quit when there is one (the redacted record of the session's last
/// run, a resumed one included), else the receipt read from the audit
/// task the session id names. An unreadable audit is an error.
pub fn cli_lines(dir: &Path, audit: &LocalAudit, which: &str) -> Result<Vec<String>, String> {
    let workspace = workspace_root(dir);
    let id = resolve(&workspace, which)?;
    if let Some(path) = receipt_path(&workspace, &id)
        && std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
    {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("the receipt {} could not be read: {e}", path.display()))?;
        return Ok(text.lines().map(govrun_tui::sanitize).collect());
    }
    // The session's newest run: a resumed run has its own task id and
    // names the session in its `TaskStarted`.
    let first = Uuid::parse_str(&id).ok();
    let task = newest_run(audit, &id, first)
        .map_err(|e| format!("the audit could not be read · {e}"))?
        .ok_or_else(|| format!("session {id} has no audit record"))?;
    let read = audit
        .read_task_counted(task)
        .map_err(|e| format!("the audit could not be read · {e}"))?;
    let notes: Vec<String> = read
        .note()
        .map(|n| format!("{n} skipped"))
        .into_iter()
        .chain(chain_note(audit, task))
        .collect();
    let events = read.events;
    if events.is_empty() {
        return Err(format!("session {id} has no audit record"));
    }
    let r = load_with(
        &Source {
            workspace: &workspace,
            audit,
            task,
            session: &id,
            state: None,
            budget: None,
        },
        Ok(events),
        notes,
    );
    Ok(r.plain(WIDTH))
}

/// Every audit task of `session`, oldest first: the task the session id
/// names (its first run) and each task whose `TaskStarted` names the
/// session (a resumed run).
pub fn session_runs(
    audit: &LocalAudit,
    session: &str,
    first: Option<Uuid>,
) -> govrun_core::Result<Vec<Uuid>> {
    let mut runs: Vec<(DateTime<Utc>, Uuid)> = Vec::new();
    for task in audit.list_tasks()? {
        let Ok(Some(e)) = audit.first_event(task) else {
            continue;
        };
        let named = matches!(
            &e.kind,
            EventKind::TaskStarted { session: Some(s), .. } if s == session
        );
        if named || Some(task) == first {
            runs.push((e.at, task));
        }
    }
    runs.sort();
    Ok(runs.into_iter().map(|(_, t)| t).collect())
}

/// The newest run of `session` (see [`session_runs`]).
fn newest_run(
    audit: &LocalAudit,
    session: &str,
    first: Option<Uuid>,
) -> govrun_core::Result<Option<Uuid>> {
    Ok(session_runs(audit, session, first)?.pop())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn local(at: DateTime<Utc>) -> DateTime<Local> {
    at.with_timezone(&Local)
}

/// `path` as the repo names it: relative to the workspace when inside it.
fn rel(roots: &[PathBuf], path: &str) -> String {
    let p = Path::new(path);
    for ws in roots {
        if let Ok(r) = p.strip_prefix(ws) {
            return r.display().to_string();
        }
    }
    path.to_string()
}

/// What a started call names, without its tool word.
fn target_of(tool: &str, summary: &str, subject: &str) -> String {
    let s = if subject.is_empty() { summary } else { subject };
    let s = s.strip_prefix(&format!("{tool} · ")).unwrap_or(s);
    shown(s)
}

/// An MCP call's server and tool from the audit's form (tool `mcp`, its
/// summary `<server>.<tool>`, perhaps followed by ` · ` and more): a
/// server name holds no `.`, so the first one splits.
fn summary_parts(summary: &str) -> Option<(&str, &str)> {
    let head = summary.split(" · ").next()?;
    let (server, tool) = head.split_once('.')?;
    let ok = |s: &str| !s.is_empty() && !s.contains(char::is_whitespace);
    (ok(server) && ok(tool)).then_some((server, tool))
}

/// A started call's name as the receipt shows it, and what it names: an
/// MCP call (tool `mcp`, summary `<server>.<tool>`) reads `mcp <server> ·
/// <tool>`, its target without its model-facing name or `server.tool`.
fn call_of(tool: &str, summary: &str, subject: &str) -> (String, String) {
    let parts = (tool == "mcp").then(|| summary_parts(summary)).flatten();
    let Some((server, name)) = parts else {
        return (shown(tool), target_of(tool, summary, subject));
    };
    let label = govrun_core::ext::mcp_label(&shown(server), &shown(name));
    let leads = [
        format!("{}{server}__{name}", govrun_core::ext::MCP_TOOL_PREFIX),
        format!("{server}.{name}"),
    ];
    let s = if subject.trim().is_empty() {
        summary
    } else {
        subject
    };
    // As the pane strips it: the name alone, or the name and ` · `.
    let mut s = s.trim().to_string();
    for lead in &leads {
        s = crate::pane::strip_mcp_lead(&s, lead);
    }
    (label, shown(&s))
}

/// Builds the receipt from its facts.
/// The `jobs` section's line: `2 started · 1 stopped · 1 still running
/// at the end → stopped`; `None` when no job started. Read from the
/// audit: a `job` call with a command of its own is a start, one whose
/// command is `job · stop …` a stop, and a `job` flag a stop by the user
/// (`job stopped · user`) or by the session's end.
pub fn jobs_line(events: &[Event]) -> Option<String> {
    let (mut started, mut stopped, mut at_end) = (0usize, 0usize, 0usize);
    for e in events {
        match &e.kind {
            EventKind::ToolCall {
                tool,
                command: Some(c),
                error: None,
                ..
            } if tool == "job" => {
                if c.starts_with("job · stop") {
                    stopped += 1;
                } else if !c.starts_with("job · ") {
                    started += 1;
                }
            }
            EventKind::Flag { rule, what, .. } if rule == govrun_govern::JOB_RULE => {
                if what.starts_with("job stopped · session end") {
                    at_end += 1;
                } else if what.starts_with("job stopped") {
                    stopped += 1;
                }
            }
            _ => {}
        }
    }
    if started == 0 {
        return None;
    }
    let mut line = format!("{started} started · {stopped} stopped");
    if at_end > 0 {
        line.push_str(&format!(" · {at_end} still running at the end → stopped"));
    }
    Some(line)
}

/// The `tests` section's line, `tests 212 passed · 1 failed`: the last
/// `test` run's figure, read from the audit's `tests` flags; `None` when
/// no test ran.
pub fn tests_line(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| match &e.kind {
        EventKind::Flag { rule, what, .. } if rule == govrun_govern::TESTS_RULE => {
            Some(what.clone())
        }
        _ => None,
    })
}

pub fn build(f: &Facts) -> Receipt {
    let events = &f.events;
    // Header.
    let repo = f
        .workspace
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let model = events
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            EventKind::ModelCall { model, .. } => Some(model.clone()),
            _ => None,
        })
        .or_else(|| {
            events.iter().find_map(|e| match &e.kind {
                EventKind::TaskStarted { model, .. } => Some(model.clone()),
                _ => None,
            })
        })
        .unwrap_or_default();
    let now = Utc::now();
    let start = local(events.first().map_or(now, |e| e.at));
    let end = local(events.last().map_or(now, |e| e.at));
    let title = Row::new(vec![
        Cell::Fixed("receipt · ".to_string(), Tone::Heading),
        Cell::Clip(shown(&repo), Tone::Heading),
        Cell::Fixed(
            format!(
                " · {} · {} {}–{}",
                shown(&model),
                start.format("%Y-%m-%d"),
                start.format("%H:%M"),
                end.format("%H:%M")
            ),
            Tone::Heading,
        ),
    ]);
    let applied = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::LessonsApplied { count, .. } => Some(*count),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let progress = Row::text(
        format!(
            "session {} in this repo · {} · {applied} applied today",
            f.ordinal.max(1),
            plural(f.lessons, "lesson", "lessons")
        ),
        Tone::Row,
    );

    let mut sections: Vec<(&'static str, Vec<Row>)> = Vec::new();
    let changes = changes(f);
    if !changes.is_empty() {
        sections.push(("changes", folded(changes, FOLD_CHANGES, "/checkpoints")));
    }
    // An unreadable audit says so: no decisions or spend read as zero.
    let mut yours = None;
    if let Some(why) = &f.audit_error {
        sections.push((
            "audit",
            vec![Row::prose(
                format!("the audit could not be read · {}", shown(why)),
                0,
            )],
        ));
    } else {
        // Rows the audit is missing or could not read are named, so the
        // counts below are never taken for the whole story.
        if !f.audit_notes.is_empty() {
            sections.push((
                "audit",
                f.audit_notes
                    .iter()
                    .map(|n| Row::prose(shown(n), 0))
                    .collect(),
            ));
        }
        let (decisions, d) = decisions(events);
        yours = Some(d);
        if !decisions.is_empty() {
            sections.push(("decisions", folded(decisions, FOLD_DECISIONS, "/audit")));
        }
        // The model's questions to you, apart from the approvals above.
        if let Some(line) = question_counts(events) {
            sections.push(("questions", vec![Row::prose(line, 0)]));
        }
        sections.push(("cost and saving", cost(f)));
        // `/goal`: each goal that ended, how it was met or why it stopped,
        // its turns and its spend.
        let goals: Vec<Row> = crate::goal::end_rows(events)
            .iter()
            .map(|r| Row::prose(shown(r), 0))
            .collect();
        if !goals.is_empty() {
            sections.push(("goal", goals));
        }
        // Tool-call repair: how many calls came malformed, how
        // many the repair saved, and the rest, answered and never run.
        let (bad, fixed) = events.iter().fold((0u32, 0u32), |(b, f), e| match &e.kind {
            EventKind::ToolCallRepair { repaired, .. } => (b + 1, f + u32::from(*repaired)),
            _ => (b, f),
        });
        if bad > 0 {
            sections.push((
                "repairs",
                vec![Row::prose(
                    format!(
                        "{bad} malformed tool {} · {fixed} repaired · {} answered with the schema, never run",
                        if bad == 1 { "call" } else { "calls" },
                        bad - fixed
                    ),
                    0,
                )],
            ));
        }
        // Jobs: started, stopped, and those still running at
        // the end, which the end stopped.
        if let Some(line) = jobs_line(events) {
            sections.push(("jobs", vec![Row::prose(line, 0)]));
        }
        // The last `test` run's figure.
        if let Some(line) = tests_line(events) {
            sections.push(("tests", vec![Row::prose(line, 0)]));
        }
        // The learning record: one line for the last task
        // recorded.
        if let Some((approach, check)) = events.iter().rev().find_map(|e| match &e.kind {
            EventKind::Learning {
                approach, check, ..
            } => Some((approach.clone(), check.clone())),
            _ => None,
        }) {
            sections.push((
                "learning",
                vec![Row::prose(
                    govrun_learn::record::receipt_line(&approach, &check),
                    0,
                )],
            ));
        }
    }
    let learned: Vec<Row> = f.learned.iter().map(|l| Row::prose(shown(l), 0)).collect();
    if !learned.is_empty() {
        sections.push(("learned", folded(learned, FOLD_LEARNED, "/lessons")));
    }

    let state = f.state.clone().unwrap_or_else(|| {
        FinishReason::of(events).map_or(RUNNING.to_string(), |r| r.as_str().to_string())
    });
    let closing = match yours {
        None => shown(&state),
        Some(0) => format!("{} · no decision was needed", shown(&state)),
        Some(1) => format!("{} · 1 decision was yours", shown(&state)),
        Some(d) => format!("{} · {d} decisions were yours", shown(&state)),
    };
    let closing = Row::text(closing, Tone::Row);
    Receipt {
        session: f.session.clone(),
        title,
        progress,
        sections,
        closing,
    }
}

/// `rows` with at most `keep` shown and a fold naming `command`.
fn folded(mut rows: Vec<Row>, keep: usize, command: &str) -> Vec<Row> {
    if rows.len() > keep {
        let more = rows.len() - keep;
        rows.truncate(keep);
        rows.push(Row::fold(more, command));
    }
    rows
}

/// One row per file the agent changed, in the order first changed.
fn changes(f: &Facts) -> Vec<Row> {
    // The workspace as given and canonical, worked out once.
    let ws: Vec<PathBuf> = std::iter::once(f.workspace.clone())
        .chain(f.workspace.canonicalize().ok())
        .collect();
    let ws = ws.as_slice();
    let mut files: Vec<(String, u64, u64)> = Vec::new();
    for e in &f.events {
        if let EventKind::ChangeSet { files: changed } = &e.kind {
            for c in changed {
                let p = rel(ws, &c.path);
                match files.iter_mut().find(|(x, _, _)| *x == p) {
                    Some(x) => {
                        x.1 += u64::from(c.added);
                        x.2 += u64::from(c.removed);
                    }
                    None => files.push((p, u64::from(c.added), u64::from(c.removed))),
                }
            }
        }
    }
    let undone: Vec<(String, u32)> = f
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Undo {
                path, checkpoint, ..
            } => Some((rel(ws, path), *checkpoint)),
            _ => None,
        })
        .collect();
    files
        .into_iter()
        .map(|(path, added, removed)| {
            let kept: Vec<&Kept> = f
                .checkpoints
                .iter()
                .filter(|c| rel(ws, &c.path.display().to_string()) == path)
                .collect();
            let ns: BTreeSet<u32> = kept.iter().map(|c| c.n).collect();
            let k = kept
                .first()
                .map_or_else(|| "·".to_string(), |c| c.n.to_string());
            let created = kept.first().is_some_and(|c| !c.existed);
            let counts = if created {
                "new".to_string()
            } else {
                format!("+{added} −{removed}")
            };
            let mut cells = vec![
                Cell::Fixed(format!("{k}  "), Tone::Row),
                Cell::Clip(shown(&path), Tone::Row),
                Cell::Fixed(format!("  {counts}"), Tone::Row),
            ];
            if undone.iter().any(|(p, n)| *p == path || ns.contains(n)) {
                cells.push(Cell::Fixed("  undone".to_string(), Tone::Row));
            }
            Row::new(cells)
        })
        .collect()
}

/// Every ask with its answer, every floor block and every policy deny, in
/// order; and how many answers were the user's.
fn decisions(events: &[Event]) -> (Vec<Row>, usize) {
    let mut rows = Vec::new();
    let mut yours = 0;
    // The last started call: its tool, its shown name and its target.
    let mut last: Option<(String, String, String)> = None;
    let target_cells = |label: &str, target: &str| -> Vec<Cell> {
        if target.is_empty() {
            vec![Cell::Fixed(label.to_string(), Tone::Row)]
        } else {
            vec![
                Cell::Fixed(format!("{label} · "), Tone::Row),
                Cell::Clip(target.to_string(), Tone::Row),
            ]
        }
    };
    for (i, e) in events.iter().enumerate() {
        match &e.kind {
            EventKind::ToolCallStarted {
                tool,
                summary,
                subject,
            } => {
                let (label, target) = call_of(tool, summary, subject);
                last = Some((tool.clone(), label, target));
            }
            EventKind::Ask { tool, ask_id, .. } => {
                let (label, target) = last
                    .as_ref()
                    .filter(|(t, _, _)| t == tool)
                    .map(|(_, l, s)| (l.clone(), s.clone()))
                    .unwrap_or_else(|| (shown(tool), String::new()));
                let Some((j, answer, via)) =
                    events[i + 1..]
                        .iter()
                        .enumerate()
                        .find_map(|(k, x)| match &x.kind {
                            EventKind::AskResolved {
                                ask_id: a,
                                answer,
                                via,
                            } if a == ask_id => Some((i + 1 + k, answer.clone(), via.clone())),
                            _ => None,
                        })
                else {
                    continue;
                };
                // A deny no person gave (an unattended run) is not the
                // user's: its reason says why (`unattended: ...`).
                let unattended = events[j + 1..].iter().take(2).find_map(|x| match &x.kind {
                    EventKind::Verdict {
                        reason: Some(r), ..
                    } => r.strip_prefix("unattended: ").map(str::to_string),
                    _ => None,
                });
                // An ask the session's decision model answered: not the
                // user's.
                let by_model = via
                    .as_deref()
                    .and_then(|v| v.strip_prefix(govrun_govern::decide::DECISION_VIA_PREFIX))
                    .map(govrun_core::decision_short);
                let (word, tone) = match answer.as_str() {
                    "allow" if by_model.is_some() => (
                        format!("allowed once by {}", shown(&by_model.unwrap_or_default())),
                        Tone::Allow,
                    ),
                    "allow" => {
                        yours += 1;
                        (allow_scope(events, tool, i, j).to_string(), Tone::Allow)
                    }
                    "deny" if unattended.is_some() => (
                        format!("denied: {}", unattended.unwrap_or_default()),
                        Tone::Ask,
                    ),
                    "deny" => {
                        yours += 1;
                        ("denied by you".to_string(), Tone::Ask)
                    }
                    a if a == govrun_core::INTERRUPTED_REASON => {
                        ("interrupted".to_string(), Tone::Row)
                    }
                    _ => ("answered elsewhere".to_string(), Tone::Row),
                };
                let word = match via.as_deref() {
                    Some(govrun_core::remote::REMOTE_NTFY_VIA) => {
                        format!("{word} · from phone (ntfy)")
                    }
                    _ => word,
                };
                let mut cells = vec![Cell::Fixed(
                    format!("{}  ", local(e.at).format("%H:%M")),
                    Tone::Muted,
                )];
                cells.extend(target_cells(&label, &target));
                cells.push(Cell::Fixed("  → ".to_string(), Tone::Row));
                cells.push(Cell::Fixed(word, tone));
                // Scored or answered by the decision model: its tag.
                if events.iter().any(|x| {
                    matches!(&x.kind, EventKind::Decision { purpose, .. }
                        if purpose.strip_prefix(govrun_core::ASK_PURPOSE_PREFIX) == Some(ask_id.as_str()))
                }) {
                    cells.push(Cell::Fixed(" [d]".to_string(), Tone::Tag));
                }
                rows.push(Row::new(cells));
            }
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Deny,
                rule,
                reason,
            } => {
                if reason.as_deref() == Some(govrun_core::INTERRUPTED_REASON) {
                    continue;
                }
                let rule = rule.as_deref().unwrap_or("");
                // The user's own deny is the ask's row; an observed
                // `would block` stopped nothing.
                if rule == "user" || rule.starts_with("would ") {
                    continue;
                }
                let why = match rule.strip_prefix("floor · ") {
                    Some(rest) => shown(rest.split(':').next().unwrap_or(rest)),
                    // Who denied it: a hook, the app, a session
                    // setting; a policy rule (or the default) reads
                    // `policy`.
                    None => match rule.split(':').next().unwrap_or("") {
                        "hook" => "hook".to_string(),
                        "app" => "app".to_string(),
                        "this session" => "this session".to_string(),
                        _ => "policy".to_string(),
                    },
                };
                let (label, target) = last
                    .as_ref()
                    .filter(|(t, _, _)| t == tool)
                    .map(|(_, l, s)| (l.clone(), s.clone()))
                    .unwrap_or_else(|| (shown(tool), String::new()));
                let mut cells = vec![Cell::Fixed("✗ ".to_string(), Tone::Block)];
                cells.extend(target_cells(&label, &target));
                cells.push(Cell::Fixed(format!(" · {why}"), Tone::Row));
                rows.push(Row::new(cells));
            }
            // The app stopped answering: later calls were decided on local
            // rules alone.
            EventKind::AppLink { state, .. } if state == "lost" => {
                rows.push(Row::new(vec![Cell::Fixed(
                    format!("app lost at {}", local(e.at).format("%H:%M")),
                    Tone::Ask,
                )]));
            }
            _ => {}
        }
    }
    (rows, yours)
}

/// `questions 2 · answered 1 · skipped 1` from the `ask_user` calls the
/// audit recorded; `None` when the model asked none. A call that came back
/// with an answer is answered; a skip, a `busy` and a "no one to ask" are
/// skipped. They are never counted as approvals.
fn question_counts(events: &[Event]) -> Option<String> {
    let (mut asked, mut answered) = (0usize, 0usize);
    for e in events {
        if let EventKind::ToolCall {
            tool,
            command,
            error,
            ..
        } = &e.kind
            && tool == govrun_tools::tools::ask_user::ASK_USER
        {
            asked += 1;
            let tail = command
                .as_deref()
                .and_then(|c| c.rsplit_once(" → "))
                .map(|(_, t)| t);
            // A skip or a refusal reads `(skipped)`, `(busy)`, `(no one…)`.
            let refusals = [
                govrun_tools::tools::ask_user::SKIPPED_WORD.to_string(),
                format!("({})", govrun_tools::tools::ask_user::BUSY),
                format!("({})", govrun_tools::tools::ask_user::NO_ONE),
                format!("({})", govrun_tools::tools::ask_user::FIRST_SCREEN),
            ];
            let skipped = error.is_some() || tail.is_none_or(|t| refusals.iter().any(|r| r == t));
            if !skipped {
                answered += 1;
            }
        }
    }
    (asked > 0).then(|| {
        format!(
            "questions {asked} · answered {answered} · skipped {}",
            asked - answered
        )
    })
}

/// An allow's words, from the records tied to this ask only: a project
/// rule or a session setting for this tool's key written while it waited
/// (they are written just before the answer), or a site or folder grant
/// written right after the answer's own verdict; else once.
fn allow_scope(events: &[Event], tool: &str, ask: usize, resolved: usize) -> &'static str {
    // `bash` names the key `bash`; `mcp` names `mcp:<server>`.
    let names =
        |key: &str| key == tool || key.strip_prefix(tool).is_some_and(|r| r.starts_with(':'));
    let mut scope = "allowed by you";
    for e in &events[ask + 1..resolved] {
        let EventKind::Flag { rule, what, .. } = &e.kind else {
            continue;
        };
        if rule != govrun_govern::PERMISSION_RULE {
            continue;
        }
        if let Some(rest) = what.strip_prefix("user · project · ") {
            if names(rest.split(" · ").next().unwrap_or("")) {
                return "allowed for this project";
            }
        } else if let Some(rest) = what.strip_prefix("user · ")
            && names(rest.split(" · ").next().unwrap_or(""))
            && rest.ends_with("→ allow")
        {
            scope = "allowed for this session";
        }
    }
    let mut at = resolved + 1;
    if matches!(
        events.get(at).map(|e| &e.kind),
        Some(EventKind::Verdict { rule: Some(r), .. }) if r == "user"
    ) {
        at += 1;
    }
    if let Some(EventKind::Flag { rule, .. }) = events.get(at).map(|e| &e.kind)
        && (rule == govrun_govern::WEB_GRANT_RULE || rule == govrun_govern::READ_GRANT_RULE)
    {
        scope = "allowed for this session";
    }
    scope
}

/// The spend by agent under the spend line, as `/cost` lists it: `main`
/// (this session's own rows, the summarizer's among them), each subagent
/// by name (nested ones indented, a name taken before as `name (2)`),
/// then `total`. Nothing without subagents: the spend line is the total.
fn spend_breakdown(
    main_usd: f64,
    main_calls: usize,
    children: &[govrun_core::subspend::ChildRows],
) -> Vec<String> {
    if children.is_empty() {
        return Vec::new();
    }
    let usd = govrun_core::money::usd_text_f64;
    let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut rows: Vec<(String, String)> = vec![(
        "main".to_string(),
        format!(
            "{} · {}",
            usd(main_usd),
            plural(main_calls, "call", "calls")
        ),
    )];
    for c in children {
        let name = shown(&c.name);
        let n = seen.entry(name.clone()).or_insert(0);
        *n += 1;
        let name = if *n > 1 {
            format!("{name} ({n})")
        } else {
            name
        };
        rows.push((
            format!("{}{name}", "  ".repeat(c.depth)),
            format!("{} · {}", usd(c.usd), plural(c.calls, "call", "calls")),
        ));
    }
    let total: f64 = main_usd + children.iter().map(|c| c.usd).sum::<f64>();
    let calls: usize = main_calls + children.iter().map(|c| c.calls).sum::<usize>();
    rows.push((
        "total".to_string(),
        format!("{} · {}", usd(total), plural(calls, "call", "calls")),
    ));
    let width = rows
        .iter()
        .map(|(l, _)| unicode_width::UnicodeWidthStr::width(l.as_str()))
        .max()
        .unwrap_or(0);
    rows.into_iter()
        .map(|(l, v)| {
            let pad = width - unicode_width::UnicodeWidthStr::width(l.as_str());
            format!("{l}{} {v}", " ".repeat(pad))
        })
        .collect()
}

/// The spend, the model calls and the budget, then the ledger as `/cost`
/// says it.
fn cost(f: &Facts) -> Vec<Row> {
    let ok = |c: f64| if c.is_finite() && c > 0.0 { c } else { 0.0 };
    let mut calls = 0usize;
    // Calls that cost something: only they write a session `spend` line.
    let mut paid = 0usize;
    let mut unreported = 0usize;
    let mut summed = 0.0;
    let mut finished: f64 = 0.0;
    // Decision calls: their count, their model (the last one) and cost,
    // inside the spend.
    let (mut asked, mut decided, mut decision_model) = (0usize, 0.0, String::new());
    // Questions the user asked (`/decide`), and the last turn-end
    // checkpoint's line.
    let (mut by_you, mut checkpoint) = (0usize, None::<String>);
    // Asks the decision model answered, by its short name.
    let mut delegated = 0usize;
    for e in &f.events {
        match &e.kind {
            EventKind::AskResolved { via: Some(v), .. }
                if v.starts_with(govrun_govern::decide::DECISION_VIA_PREFIX) =>
            {
                delegated += 1;
            }
            EventKind::ModelCall { cost_usd, .. } => {
                calls += 1;
                if ok(*cost_usd) > 0.0 {
                    paid += 1;
                }
                summed += ok(*cost_usd);
            }
            EventKind::Decision {
                model,
                cost_usd,
                purpose,
                answers,
                ..
            } => {
                if purpose == govrun_govern::decided::USER_PURPOSE {
                    by_you += 1;
                }
                if purpose == govrun_govern::decided::CHECKPOINT_PURPOSE
                    && let Some(a) = answers.first()
                {
                    checkpoint = Some(govrun_govern::decided::checkpoint_line_from_audit(model, a));
                }
                asked += 1;
                decided += ok(*cost_usd);
                summed += ok(*cost_usd);
                decision_model = model.clone();
            }
            EventKind::TaskFinished { cost_usd, .. } => finished = finished.max(ok(*cost_usd)),
            EventKind::UsageMissing { .. } => unreported += 1,
            _ => {}
        }
    }
    // The subagents' own rows: in the spend and listed by name below.
    let child_usd: f64 = f.children.iter().map(|c| c.usd).sum();
    let child_calls: usize = f.children.iter().map(|c| c.calls).sum();
    let mut spend = format!(
        "spend {} · {}",
        govrun_core::money::usd_text_f64(finished.max(summed) + child_usd),
        plural(calls + child_calls, "model call", "model calls")
    );
    // The carried spend is more than the rows: a call charged and logged
    // whose audit row never landed (the process was cut between them).
    if finished - summed > 0.000_000_5 {
        // Only with evidence: an unreadable log claims no cut.
        let cut = f.spend_lines.map_or(0, |n| n.saturating_sub(paid));
        if cut > 0 {
            spend.push_str(&format!(
                " · includes {} cut before the audit",
                plural(cut, "call", "calls")
            ));
        }
    }
    if unreported > 0 {
        spend.push_str(&format!(
            " · {} (cost unknown)",
            plural(unreported, "call without usage", "calls without usage")
        ));
    }
    if let Some((spent, limit)) = f.budget {
        spend.push_str(&format!(
            " · budget {} of {}",
            govrun_core::savings::usd2(spent),
            govrun_core::savings::usd2(limit)
        ));
    }
    let mut rows = vec![Row::text(spend, Tone::Row)];
    for l in spend_breakdown(finished.max(summed), calls, &f.children) {
        rows.push(Row::text(l, Tone::Row));
    }
    // Under the total: what the figure is.
    rows.push(Row {
        cells: vec![Cell::Fixed(
            govrun_tui::brand::SPEND_ESTIMATE_LINE.to_string(),
            Tone::Muted,
        )],
        wrap: true,
        depth: 1,
        fold: false,
    });
    if asked > 0 {
        let mut line = format!(
            "decisions · {asked} asked · {} · {}",
            shown(&decision_model),
            govrun_core::money::usd_text_f64(decided)
        );
        if delegated > 0 {
            line.push_str(&format!(
                " · {delegated} answered by {}",
                shown(&govrun_core::decision_short(&decision_model))
            ));
        }
        if by_you > 0 {
            line.push_str(&format!(" · {by_you} by you"));
        }
        rows.push(Row::text(line, Tone::Row));
    }
    if let Some(c) = checkpoint {
        rows.push(Row::text(shown(&c), Tone::Row));
    }
    let ledger = SavingsLedger::from_events(&f.events);
    if ledger.is_empty() {
        rows.push(Row::text("nothing saved this session", Tone::Row));
    } else {
        for (i, l) in ledger.cost_lines().into_iter().enumerate() {
            let depth = usize::from(i > 0);
            rows.push(Row::prose(shown(l.trim_start()), depth));
        }
        rows.push(Row {
            cells: vec![Cell::Fixed(
                govrun_core::savings::SAVINGS_ESTIMATE_LINE.to_string(),
                Tone::Muted,
            )],
            wrap: true,
            depth: 1,
            fold: false,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_core::ChangedFile;

    fn ev(at: DateTime<Utc>, kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::nil(),
            at,
            kind,
        }
    }

    #[test]
    fn the_receipt_counts_questions_apart_from_approvals() {
        let t = base();
        let call = |summary: &str| EventKind::ToolCall {
            tool: "ask_user".into(),
            command: Some(summary.into()),
            paths: Vec::new(),
            exit_code: None,
            bytes_returned: 10,
            error: None,
        };
        let f = Facts {
            workspace: PathBuf::from("/w/shop"),
            events: vec![
                ev(t, started("bash", "ls")),
                ev(t, ask("bash", "a")),
                ev(t, resolved("a", "allow")),
                ev(t, call("asked you · \"which module?\" → auth")),
                ev(t, call("asked you · \"which db?\" → (skipped)")),
                ev(t, call("asked you · \"and now?\" → the cli")),
            ],
            ..Facts::default()
        };
        let text = build(&f).plain(WIDTH);
        assert!(
            text.iter()
                .any(|l| l.contains("questions 3 · answered 2 · skipped 1")),
            "{text:#?}"
        );
        // The approval is still the only decision that was yours.
        assert!(
            text.last().unwrap().ends_with("· 1 decision was yours"),
            "{text:#?}"
        );
        // No questions: no line.
        let none = Facts {
            events: vec![ev(t, started("bash", "ls"))],
            ..Facts::default()
        };
        assert!(
            !build(&none)
                .plain(WIDTH)
                .iter()
                .any(|l| l.contains("questions "))
        );
    }

    #[test]
    fn an_mcp_call_reads_mcp_server_tool_in_the_decisions() {
        let t = base();
        let mcp_started = |name: &str, summary: &str| EventKind::ToolCallStarted {
            tool: "mcp".into(),
            summary: summary.into(),
            subject: format!("mcp__{name} · "),
        };
        let deny = EventKind::Verdict {
            tool: "mcp".into(),
            verdict: VerdictKind::Deny,
            rule: Some("policy · rule 1".into()),
            reason: Some("no deletes".into()),
        };
        let events = vec![
            ev(t, mcp_started("github__delete_repo", "github.delete_repo")),
            ev(t, deny),
        ];
        let (rows, _) = decisions(&events);
        assert_eq!(rows.len(), 1);
        let row = rows[0].plain();
        assert!(row.starts_with("✗ mcp github · delete_repo · "), "{row}");
        assert!(
            !row.contains("mcp__") && !row.contains("github.delete_repo"),
            "{row}"
        );
    }

    #[test]
    fn an_mcp_target_drops_its_name_only_before_a_spaced_separator() {
        let (label, target) = call_of("mcp", "github.x", "mcp__github__x · #42");
        assert_eq!((label.as_str(), target.as_str()), ("mcp github · x", "#42"));
        let (_, target) = call_of("mcp", "github.x", "mcp__github__x·y");
        assert_eq!(target, "mcp__github__x·y");
        let (_, target) = call_of("mcp", "github.x", "mcp__github__x ·");
        assert_eq!(target, "");
        assert_eq!(summary_parts("github.x · 12 bytes"), Some(("github", "x")));
        assert_eq!(summary_parts("github"), None);
    }

    #[test]
    fn a_lost_app_is_named_in_the_decisions() {
        let t = base();
        let events = vec![
            ev(
                t,
                EventKind::AppLink {
                    state: "connected".into(),
                    address: "http://127.0.0.1:8741".into(),
                },
            ),
            ev(
                t,
                EventKind::AppLink {
                    state: "lost".into(),
                    address: "http://127.0.0.1:8741".into(),
                },
            ),
        ];
        let (rows, yours) = decisions(&events);
        assert_eq!(yours, 0);
        assert_eq!(rows.len(), 1, "only the loss is a decision row");
        assert!(
            rows[0].plain().starts_with("app lost at "),
            "{}",
            rows[0].plain()
        );
    }

    fn base() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-06T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn started(tool: &str, subject: &str) -> EventKind {
        EventKind::ToolCallStarted {
            tool: tool.into(),
            summary: String::new(),
            subject: format!("{tool} · {subject}"),
        }
    }

    fn change(path: &str, added: u32, removed: u32) -> EventKind {
        EventKind::ChangeSet {
            files: vec![ChangedFile {
                path: path.into(),
                added,
                removed,
                protected: false,
            }],
        }
    }

    fn ask(tool: &str, id: &str) -> EventKind {
        EventKind::Ask {
            tool: tool.into(),
            ask_id: id.into(),
            justification: String::new(),
        }
    }

    fn resolved(id: &str, answer: &str) -> EventKind {
        EventKind::AskResolved {
            ask_id: id.into(),
            answer: answer.into(),
            via: None,
        }
    }

    fn deny(tool: &str, rule: &str) -> EventKind {
        EventKind::Verdict {
            tool: tool.into(),
            verdict: VerdictKind::Deny,
            rule: Some(rule.into()),
            reason: None,
        }
    }

    fn saved(source: &str, tokens: u64, usd: f64, count: u32) -> EventKind {
        EventKind::Saved {
            source: source.into(),
            tokens,
            usd,
            count,
        }
    }

    fn hm(at: DateTime<Utc>) -> String {
        local(at).format("%H:%M").to_string()
    }

    /// The scripted session of the brief: two edits (one undone), one ask
    /// allowed, one denied, one floor block, two savings sources, one
    /// lesson.
    fn scripted() -> Facts {
        let t = base();
        let m = |s: i64| t + chrono::Duration::seconds(s);
        let ws = PathBuf::from("/w/shop");
        let events = vec![
            ev(
                m(0),
                EventKind::TaskStarted {
                    engine: govrun_core::EngineId::Native,
                    model: "claude-sonnet-5".into(),
                    cwd: "/w/shop".into(),
                    pid: None,
                    enforced: Some(true),
                    rules: None,
                    name: None,
                    session: None,
                    continues: None,
                },
            ),
            ev(
                m(10),
                EventKind::ModelCall {
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    provider: "anthropic".into(),
                    route: None,
                    model: "claude-sonnet-5".into(),
                    input_tokens: 100,
                    output_tokens: 10,
                    cost_usd: 0.0123,
                    latency_ms: 5,
                    context_files: vec![],
                },
            ),
            ev(m(20), started("edit", "src/lib.rs")),
            ev(m(21), change("/w/shop/src/lib.rs", 12, 3)),
            ev(m(30), started("write", "notes.md")),
            ev(m(31), change("/w/shop/notes.md", 4, 0)),
            ev(m(60), started("bash", "rm -rf build")),
            ev(m(61), ask("bash", "a1")),
            ev(m(62), resolved("a1", "allow")),
            ev(m(120), started("bash", "rm -rf dist")),
            ev(m(121), ask("bash", "a2")),
            ev(m(122), resolved("a2", "deny")),
            ev(m(123), deny("bash", "user")),
            ev(m(180), started("bash", "echo x >> .govrun/policy.toml")),
            ev(
                m(181),
                EventKind::Flag {
                    severity: govrun_core::Severity::Critical,
                    rule: "floor".into(),
                    what: "block · govrun-config: writes the policy".into(),
                    where_to: None,
                },
            ),
            ev(
                m(181),
                deny("bash", "floor · govrun-config: writes the policy"),
            ),
            ev(m(200), saved("strategist", 23_000, 0.07, 6)),
            ev(m(201), saved("cache", 100_000, 0.18, 2)),
            ev(
                m(240),
                EventKind::Undo {
                    path: "/w/shop/notes.md".into(),
                    checkpoint: 2,
                    by: "user".into(),
                },
            ),
            ev(
                m(300),
                EventKind::TaskFinished {
                    cost_usd: 0.0123,
                    files_changed: 2,
                    flags: 1,
                    exit_code: Some(0),
                    reason: Some(FinishReason::Completed),
                    error: None,
                },
            ),
        ];
        Facts {
            events,
            workspace: ws,
            session: "0b9c7a52-1111-2222-3333-444455556666".into(),
            checkpoints: vec![
                Kept {
                    n: 1,
                    path: "/w/shop/src/lib.rs".into(),
                    existed: true,
                },
                Kept {
                    n: 2,
                    path: "/w/shop/notes.md".into(),
                    existed: false,
                },
            ],
            ordinal: 3,
            lessons: 4,
            learned: vec!["refused: bash rm -rf <path> · 1 time · last 2026-10-06".into()],
            budget: None,
            state: None,
            audit_error: None,
            audit_notes: Vec::new(),
            spend_lines: None,
            children: Vec::new(),
        }
    }

    #[test]
    fn a_spend_line_without_its_audit_row_is_named_not_left_a_mismatch() {
        // One `spend` line in the session log, its `ModelCall` row never
        // landed: the carried spend is more than the rows add up to.
        let mut f = scripted();
        f.events
            .retain(|e| !matches!(e.kind, EventKind::ModelCall { .. }));
        f.spend_lines = Some(1);
        let text = build(&f).text();
        assert!(
            text.contains("  spend $0.01 · 0 model calls · includes 1 call cut before the audit"),
            "{text:?}"
        );
        // The log could not be read: no evidence, no claim.
        f.spend_lines = None;
        assert!(!build(&f).text().contains("cut before the audit"));
        // A zero-cost call (no usage, a local model) has a row but writes
        // no spend line: it does not hide the cut one.
        f.events.push(ev(
            base() + chrono::Duration::seconds(12),
            EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                route: None,
                provider: "ollama".into(),
                model: "qwen3".into(),
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                latency_ms: 5,
                context_files: vec![],
            },
        ));
        f.spend_lines = Some(1);
        assert!(
            build(&f)
                .text()
                .contains("1 model call · includes 1 call cut before the audit")
        );
        f.events
            .retain(|e| !matches!(e.kind, EventKind::ModelCall { .. }));
        // Every spend line has its row (a resumed session's carried
        // spend from an earlier process): no suffix.
        f.spend_lines = Some(0);
        assert!(!build(&f).text().contains("cut before the audit"));
        // Rows and spend agree: unchanged.
        let mut ok = scripted();
        ok.spend_lines = Some(1);
        assert!(!build(&ok).text().contains("cut before the audit"));
    }

    #[test]
    fn spend_lines_count_from_this_process_start() {
        let at = |s: i64| (base() + chrono::Duration::seconds(s)).to_rfc3339();
        let start = |s: i64| {
            format!(
                r#"{{"t":"start","model":"m","window":1,"cwd":"/w","ts":"{}"}}"#,
                at(s)
            )
        };
        let spend = r#"{"t":"spend","turn":1,"micro_usd":5}"#;
        let log = [
            start(0),
            spend.to_string(),
            spend.to_string(),
            // A resume: this process starts here.
            start(100),
            spend.to_string(),
            // An `/effort` change mid-process writes another model line.
            start(200),
            spend.to_string(),
        ]
        .join("\n");
        // The first row of this process's task came after its start.
        assert_eq!(
            spend_lines_since(&log, Some(base() + chrono::Duration::seconds(150))),
            2
        );
        assert_eq!(
            spend_lines_since(&log, Some(base() + chrono::Duration::seconds(50))),
            4
        );
        // No rows to place it: from the last model line.
        assert_eq!(spend_lines_since(&log, None), 1);
    }

    #[test]
    fn calls_without_usage_are_counted_apart_not_shown_as_free() {
        let mut f = scripted();
        let missing = EventKind::UsageMissing {
            provider: "cerebras".into(),
            model: "gpt-oss-120b".into(),
        };
        f.events
            .push(ev(base() + chrono::Duration::seconds(15), missing.clone()));
        f.events
            .push(ev(base() + chrono::Duration::seconds(16), missing));
        let text = build(&f).text();
        assert!(
            text.contains("  spend $0.01 · 1 model call · 2 calls without usage (cost unknown)"),
            "{text:?}"
        );
        // Without any, the line is unchanged.
        assert!(
            build(&scripted())
                .text()
                .contains("  spend $0.01 · 1 model call")
        );
    }

    #[test]
    fn the_scripted_session_reads_every_section_with_its_rows() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let f = scripted();
        let r = build(&f);
        let t = base();
        let at = |s: i64| hm(t + chrono::Duration::seconds(s));
        let date = local(t).format("%Y-%m-%d").to_string();
        let want = vec![
            format!(
                "receipt · shop · claude-sonnet-5 · {date} {}–{}",
                at(0),
                at(300)
            ),
            "session 3 in this repo · 4 lessons · 0 applied today".to_string(),
            String::new(),
            "changes".to_string(),
            "  1  src/lib.rs  +12 −3".to_string(),
            "  2  notes.md  new  undone".to_string(),
            String::new(),
            "decisions".to_string(),
            format!("  {}  bash · rm -rf build  → allowed by you", at(61)),
            format!("  {}  bash · rm -rf dist  → denied by you", at(121)),
            "  ✗ bash · echo x >> .govrun/policy.toml · govrun-config".to_string(),
            String::new(),
            "cost and saving".to_string(),
            "  spend $0.01 · 1 model call".to_string(),
            // Under the total, muted: what the figure is.
            "    estimate: tokens counted by GovRun × the vendor's published prices (Amazon"
                .to_string(),
            "      Bedrock, Anthropic, OpenAI, …), dated in the catalog. Your bill may differ"
                .to_string(),
            "      a little: taxes, rounding, cache and tier rules. The vendor's billing page"
                .to_string(),
            "      is the final figure.".to_string(),
            "  saved this session ≈ 23k tokens · $0.25".to_string(),
            "    context strategist · 6 decisions · 23k · ≈ $0.07 (tokens not sent)".to_string(),
            "    prompt cache · 2 calls · 100k read · ≈ $0.18 (billed at the cached price,"
                .to_string(),
            "      not the input price)".to_string(),
            "    savings are estimates: what the same tokens would have cost at the full"
                .to_string(),
            "      input price, minus what was paid; your bill shows only what was charged."
                .to_string(),
            String::new(),
            "learned".to_string(),
            "  refused: bash rm -rf <path> · 1 time · last 2026-10-06".to_string(),
            String::new(),
            "completed · 2 decisions were yours".to_string(),
        ];
        assert_eq!(r.plain(WIDTH), want, "{}", r.text());
        for l in r.plain(WIDTH) {
            assert!(l.width() <= WIDTH, "{l}");
        }
        // Tones: the time muted, the answer words in the state colours,
        // the block mark in the block colour.
        let lines = r.lines(WIDTH);
        let allowed = lines
            .iter()
            .find(|l| l.text().ends_with("allowed by you"))
            .unwrap();
        assert_eq!(allowed.spans[0].1, Tone::Muted);
        assert_eq!(allowed.spans.last().unwrap().1, Tone::Allow);
        let denied = lines
            .iter()
            .find(|l| l.text().ends_with("denied by you"))
            .unwrap();
        assert_eq!(denied.spans.last().unwrap().1, Tone::Ask);
        let block = lines.iter().find(|l| l.text().starts_with('✗')).unwrap();
        assert_eq!(block.spans[0], ("✗ ".to_string(), Tone::Block));
        let heading = lines.iter().find(|l| l.kind == Kind::Heading).unwrap();
        assert_eq!(heading.spans[0].1, Tone::Heading);
    }

    #[test]
    fn the_markdown_is_the_screens_text_with_markdown_leads() {
        let r = build(&scripted());
        let md = r.markdown();
        let lines: Vec<&str> = md.lines().collect();
        assert!(lines[0].starts_with("# receipt · shop"));
        assert!(lines.contains(&"## changes"));
        assert!(lines.contains(&"- 1  src/lib.rs  +12 −3"));
        assert!(
            lines.contains(
                &"  - context strategist · 6 decisions · 23k · ≈ $0.07 (tokens not sent)"
            )
        );
        // Without the leads, the markdown and the screen are one text.
        let strip = |l: &str| {
            l.trim_start()
                .trim_start_matches("## ")
                .trim_start_matches("# ")
                .trim_start_matches("- ")
                .to_string()
        };
        let screen: Vec<String> = r.plain(WIDTH).iter().map(|l| strip(l)).collect();
        let copied: Vec<String> = lines.iter().map(|l| strip(l)).collect();
        assert_eq!(screen, copied);
    }

    #[test]
    fn nine_files_and_nine_decisions_fold_after_eight() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t = base();
        let mut f = scripted();
        f.events.clear();
        for i in 0..9 {
            f.events
                .push(ev(t, change(&format!("/w/shop/f{i}.rs"), 1, 0)));
            f.events.push(ev(t, started("bash", &format!("rm f{i}"))));
            f.events.push(ev(t, ask("bash", &format!("a{i}"))));
            f.events.push(ev(t, resolved(&format!("a{i}"), "allow")));
        }
        f.checkpoints.clear();
        f.learned = (0..6).map(|i| format!("lesson {i}")).collect();
        let text = build(&f).plain(WIDTH);
        let changes: Vec<&String> = text.iter().filter(|l| l.contains(".rs  +1")).collect();
        assert_eq!(changes.len(), 8, "{text:#?}");
        assert!(
            text.contains(&"  … 1 more · /checkpoints".to_string()),
            "{text:#?}"
        );
        assert!(
            text.contains(&"  … 1 more · /audit".to_string()),
            "{text:#?}"
        );
        assert_eq!(text.iter().filter(|l| l.contains("→ allowed")).count(), 8);
        assert!(
            text.contains(&"  … 1 more · /lessons".to_string()),
            "{text:#?}"
        );
        // No checkpoint for a file: its number reads `·`.
        assert!(text.contains(&"  ·  f0.rs  +1 −0".to_string()), "{text:#?}");
        let r = build(&f);
        let fold = r
            .lines(WIDTH)
            .into_iter()
            .find(|l| l.kind == Kind::Fold)
            .unwrap();
        assert_eq!(fold.spans[0].1, Tone::Muted);
        assert!(text.last().unwrap().ends_with("· 9 decisions were yours"));
    }

    #[test]
    fn sections_with_no_rows_are_left_out() {
        let f = Facts {
            workspace: PathBuf::from("/w/shop"),
            session: "s".into(),
            state: Some(RUNNING.into()),
            ..Facts::default()
        };
        let text = build(&f).plain(WIDTH);
        for s in ["changes", "decisions", "learned"] {
            assert!(!text.contains(&s.to_string()), "{text:#?}");
        }
        assert!(text.contains(&"cost and saving".to_string()));
        assert!(text.contains(&"  nothing saved this session".to_string()));
        assert_eq!(
            text.last().unwrap(),
            "running · no decision was needed",
            "{text:#?}"
        );
    }

    #[test]
    fn a_secret_in_a_path_is_redacted_and_long_paths_clip_from_the_left() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut f = scripted();
        let t = base();
        f.events = vec![
            ev(
                t,
                change("/w/shop/keys/sk-ant-api03-abcdefghijklmnop.txt", 1, 0),
            ),
            ev(
                t,
                change(
                    &format!(
                        "/w/shop/{}/deep/file.rs",
                        "very-long-folder-name/".repeat(6)
                    ),
                    2,
                    1,
                ),
            ),
        ];
        f.checkpoints.clear();
        let r = build(&f);
        let all = format!("{}\n{}", r.text(), r.markdown());
        assert!(!all.contains("sk-ant-api03"), "{all}");
        assert!(all.contains("[redacted:anthropic]"), "{all}");
        let long = r
            .plain(WIDTH)
            .into_iter()
            .find(|l| l.contains("file.rs"))
            .unwrap();
        assert!(long.width() <= WIDTH, "{long}");
        assert!(
            long.contains("  …") && long.ends_with("deep/file.rs  +2 −1"),
            "{long}"
        );
    }

    #[test]
    fn the_receipt_and_record_carry_the_last_test_figure() {
        let t = base();
        let flag = |what: &str| EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: govrun_govern::TESTS_RULE.into(),
            what: what.into(),
            where_to: None,
        };
        // The gate writes the figure from the tool's summary.
        let first = govrun_govern::tests_figure("test · 212 passed · 0 failed → exit 0");
        let last = govrun_govern::tests_figure("test · 212 passed · 1 failed → exit 1");
        assert_eq!(first.as_deref(), Some("tests 212 passed · 0 failed"));
        assert_eq!(
            last.as_deref(),
            Some("tests 212 passed · 1 failed · exit 1")
        );
        assert_eq!(
            govrun_govern::tests_figure("test · not parsed → exit 2").as_deref(),
            Some("tests not parsed · exit 2")
        );
        assert_eq!(govrun_govern::tests_figure("bash ls → exit 0"), None);
        // The receipt names the last run only.
        let events = vec![
            ev(t, flag(&first.unwrap())),
            ev(t, started("bash", "ls")),
            ev(t, flag(&last.clone().unwrap())),
        ];
        assert_eq!(tests_line(&events), last);
        assert_eq!(tests_line(&events[1..2]), None);
        // The record's check: passed only when nothing failed and the
        // run exited 0.
        use crate::learning::test_check;
        assert_eq!(test_check("tests 212 passed · 0 failed"), (true, Some(0)));
        assert_eq!(
            test_check("tests 212 passed · 1 failed · exit 1"),
            (false, Some(1))
        );
        assert_eq!(
            test_check("tests 3 passed · 0 failed · exit 101"),
            (false, Some(101))
        );
        assert_eq!(test_check("tests not parsed · exit 2"), (false, Some(2)));
    }

    #[test]
    fn quit_prints_the_receipt_at_forty_rows_and_the_header_at_twenty() {
        let r = build(&scripted());
        assert_eq!(r.quit_lines(Some(40)), r.plain(WIDTH));
        assert_eq!(
            r.quit_lines(Some(20)),
            vec![
                r.header(),
                "the receipt: govrun receipt 0b9c7a52".to_string()
            ]
        );
        assert_eq!(r.quit_lines(None).len(), 2);
    }

    #[test]
    fn asks_answered_for_the_session_the_project_or_elsewhere() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t = base();
        let flag = |what: &str| EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: govrun_govern::PERMISSION_RULE.into(),
            what: what.into(),
            where_to: None,
        };
        let f = Facts {
            workspace: PathBuf::from("/w/shop"),
            events: vec![
                ev(t, started("bash", "ls")),
                ev(t, ask("bash", "a")),
                ev(t, flag("user · bash · ask → allow")),
                ev(t, resolved("a", "allow")),
                ev(t, started("mcp", "docs")),
                ev(t, ask("mcp", "b")),
                ev(t, flag("user · project · mcp:docs · allow · x")),
                ev(t, resolved("b", "allow")),
                ev(t, started("bash", "make")),
                ev(t, ask("bash", "c")),
                ev(t, resolved("c", "auto")),
                ev(t, started("bash", "sleep 9")),
                ev(t, ask("bash", "d")),
                ev(t, resolved("d", govrun_core::INTERRUPTED_REASON)),
                ev(
                    t,
                    EventKind::Verdict {
                        tool: "bash".into(),
                        verdict: VerdictKind::Deny,
                        rule: None,
                        reason: Some(govrun_core::INTERRUPTED_REASON.into()),
                    },
                ),
                ev(t, started("bash", "git push -f")),
                ev(t, deny("bash", "policy rule 1: destructive shell")),
                ev(t, started("bash", "rm x")),
                ev(t, deny("bash", "would block · policy rule 2")),
            ],
            ..Facts::default()
        };
        let text = build(&f).plain(WIDTH);
        let rows: Vec<&String> = text
            .iter()
            .filter(|l| l.contains("→") || l.contains('✗'))
            .collect();
        let tails: Vec<String> = rows
            .iter()
            .map(|l| l.split("  ").last().unwrap().to_string())
            .collect();
        assert_eq!(
            tails,
            vec![
                "→ allowed for this session",
                "→ allowed for this project",
                "→ answered elsewhere",
                "→ interrupted",
                "✗ bash · git push -f · policy",
            ],
            "{text:#?}"
        );
        assert!(text.last().unwrap().ends_with("· 2 decisions were yours"));
    }

    #[test]
    fn receipts_go_with_their_session_log() {
        let ws = tempfile::tempdir().unwrap();
        let dir = crate::session::sessions_dir(ws.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a1.jsonl"), "").unwrap();
        let mut f = scripted();
        f.session = "a1".into();
        let kept = build(&f).write(ws.path()).unwrap();
        f.session = "b2".into();
        let gone = build(&f).write(ws.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(prune_orphans(ws.path()), 1);
        assert!(kept.exists() && !gone.exists());
        assert!(receipt_path(ws.path(), "../x").is_none());
        // Only this repo's own logs count, oldest first.
        std::fs::write(dir.join("a1.child.jsonl"), "").unwrap();
        assert_eq!(ordinal(ws.path(), "a1"), 1);
        assert_eq!(ordinal(ws.path(), "zz"), 2);
        assert_eq!(resolve(ws.path(), "last").unwrap(), "a1");
    }

    fn allow_flag(what: &str) -> EventKind {
        EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: govrun_govern::PERMISSION_RULE.into(),
            what: what.into(),
            where_to: None,
        }
    }

    fn tails(f: &Facts) -> Vec<String> {
        build(f)
            .plain(WIDTH)
            .iter()
            .filter(|l| l.contains('→') || l.contains('✗'))
            .map(|l| l.rsplit("  ").next().unwrap().to_string())
            .collect()
    }

    #[test]
    fn an_allow_reads_only_the_records_tied_to_its_ask() {
        let t = base();
        let user = EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Allow,
            rule: Some("user".into()),
            reason: None,
        };
        let f = Facts {
            workspace: PathBuf::from("/w/shop"),
            events: vec![
                // A later `/permissions edit allow` is not this ask's.
                ev(t, started("bash", "ls")),
                ev(t, ask("bash", "a")),
                ev(t, resolved("a", "allow")),
                ev(t, user.clone()),
                ev(t, allow_flag("user · edit · unset → allow")),
                // An `/add-dir` while it waits is not this ask's either.
                ev(t, started("bash", "make")),
                ev(t, ask("bash", "b")),
                ev(
                    t,
                    allow_flag("user · session · add-dir · /tmp/x · read+write"),
                ),
                ev(t, resolved("b", "allow")),
                // A parallel ask answered with `s` first: only its own key.
                ev(t, started("bash", "rm x")),
                ev(t, ask("bash", "c")),
                ev(t, started("mcp", "docs")),
                ev(t, ask("mcp", "d")),
                ev(t, allow_flag("user · mcp:docs · unset → allow")),
                ev(t, resolved("d", "allow")),
                ev(t, resolved("c", "allow")),
                // A site grant right after the answer's verdict.
                ev(t, started("fetch", "site.test")),
                ev(t, ask("fetch", "e")),
                ev(t, resolved("e", "allow")),
                ev(t, user),
                ev(
                    t,
                    EventKind::Flag {
                        severity: govrun_core::Severity::Low,
                        rule: govrun_govern::WEB_GRANT_RULE.into(),
                        what: "web grant · site.test".into(),
                        where_to: None,
                    },
                ),
            ],
            ..Facts::default()
        };
        assert_eq!(
            tails(&f),
            vec![
                "→ allowed by you",
                "→ allowed by you",
                "→ allowed by you",
                "→ allowed for this session",
                "→ allowed for this session",
            ]
        );
    }

    #[test]
    fn a_deny_names_who_denied_it() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t = base();
        let mut events = Vec::new();
        for (cmd, rule) in [
            ("a", "hook: refused"),
            ("b", "app"),
            ("c", "this session: /permissions bash deny"),
            ("d", "policy rule 2: destructive shell"),
        ] {
            events.push(ev(t, started("bash", cmd)));
            events.push(ev(t, deny("bash", rule)));
        }
        let f = Facts {
            workspace: PathBuf::from("/w/shop"),
            events,
            ..Facts::default()
        };
        let rows: Vec<String> = build(&f)
            .plain(WIDTH)
            .into_iter()
            .filter(|l| l.contains('✗'))
            .collect();
        assert_eq!(
            rows,
            vec![
                "  ✗ bash · a · hook",
                "  ✗ bash · b · app",
                "  ✗ bash · c · this session",
                "  ✗ bash · d · policy",
            ]
        );
    }

    #[test]
    fn missing_and_unreadable_audit_rows_are_named_in_the_receipt() {
        let ws = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let task = Uuid::new_v4();
        for e in scripted().events {
            audit.append(&Event { task_id: task, ..e }).unwrap();
        }
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(audit.task_file(task))
            .unwrap();
        std::io::Write::write_all(&mut f, b"garbage\n").unwrap();
        audit.health().note_lost();
        audit.health().note_lost();
        let r = load(&Source {
            workspace: ws.path(),
            audit: &audit,
            task,
            session: "s1",
            state: Some("completed"),
            budget: None,
        });
        let text = r.plain(WIDTH);
        assert!(
            text.contains(&"  audit write failed: 2 rows missing".to_string()),
            "{text:#?}"
        );
        assert!(
            text.contains(&"  1 unreadable row skipped".to_string()),
            "{text:#?}"
        );
        // The garbage row breaks the audit chain where it is.
        let rows = scripted().events.len() + 1;
        assert!(
            text.contains(&format!("  audit chain · broken at row {rows}")),
            "{text:#?}"
        );
        // The rows that were read still count.
        assert!(text.iter().any(|l| l == "decisions"), "{text:#?}");
    }

    #[test]
    fn an_unreadable_audit_says_so_instead_of_zeros() {
        let mut f = scripted();
        f.events.clear();
        f.audit_error = Some("permission denied".into());
        f.state = Some("completed".into());
        let text = build(&f).plain(WIDTH);
        assert!(
            text.contains(&"  the audit could not be read · permission denied".to_string()),
            "{text:#?}"
        );
        for gone in ["decisions", "cost and saving"] {
            assert!(!text.contains(&gone.to_string()), "{text:#?}");
        }
        assert!(!text.iter().any(|l| l.contains("spend $")), "{text:#?}");
        assert_eq!(text.last().unwrap(), "completed");
    }

    #[test]
    fn the_markdown_title_fits_eighty_columns_with_its_lead() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut f = scripted();
        f.workspace = PathBuf::from(format!("/w/{}", "a-very-long-repository-name".repeat(4)));
        let r = build(&f);
        let md = r.markdown();
        let title = md.lines().next().unwrap();
        assert!(title.width() <= WIDTH, "{title}");
        assert!(title.starts_with("# receipt · …"), "{title}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_receipt_path_is_replaced_not_written_through() {
        let ws = tempfile::tempdir().unwrap();
        let dir = crate::session::sessions_dir(ws.path());
        std::fs::create_dir_all(&dir).unwrap();
        let outside = ws.path().join("outside.txt");
        std::fs::write(&outside, "keep").unwrap();
        let mut f = scripted();
        f.session = "a1".into();
        let target = receipt_path(ws.path(), "a1").unwrap();
        std::os::unix::fs::symlink(&outside, &target).unwrap();
        let r = build(&f);
        r.write(ws.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        let m = std::fs::symlink_metadata(&target).unwrap();
        assert!(m.file_type().is_file());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), r.markdown());
        // A hard link to the old receipt keeps the old bytes.
        let hard = ws.path().join("hard.md");
        std::fs::hard_link(&target, &hard).unwrap();
        f.state = Some("interrupted".into());
        build(&f).write(ws.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&hard).unwrap(), r.markdown());
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left, vec!["a1.receipt.md".to_string()]);
    }

    #[test]
    fn a_remotely_answered_ask_says_it_came_from_the_phone() {
        let mut f = scripted();
        for e in &mut f.events {
            if let EventKind::AskResolved { answer, via, .. } = &mut e.kind
                && answer == "allow"
            {
                *via = Some(govrun_core::remote::REMOTE_NTFY_VIA.into());
            }
        }
        let lines = build(&f).lines(WIDTH);
        let row = lines
            .iter()
            .find(|l| l.text().contains("allowed by you"))
            .unwrap();
        assert!(
            row.text().ends_with("allowed by you · from phone (ntfy)"),
            "{}",
            row.text()
        );
        // The local answer keeps its plain row.
        assert!(
            lines
                .iter()
                .any(|l| l.text().ends_with("denied by you") && !l.text().contains("phone"))
        );
    }

    #[test]
    fn the_cli_prints_the_written_receipt_else_the_audit_from_the_workspace_root() {
        let root = tempfile::tempdir().unwrap();
        let ws = root.path().join("shop");
        let sub = ws.join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        let dir = crate::session::sessions_dir(&ws);
        std::fs::create_dir_all(&dir).unwrap();
        let audit = LocalAudit::open(root.path().join("audit")).unwrap();
        let task = Uuid::new_v4();
        std::fs::write(dir.join(format!("{task}.jsonl")), "").unwrap();
        let mut f = scripted();
        for e in &mut f.events {
            e.task_id = task;
            audit.append(e).unwrap();
        }
        // No receipt written: read from the audit, found from a subfolder.
        let lines = cli_lines(&sub, &audit, "last").unwrap();
        assert!(lines[0].starts_with("receipt · shop · "), "{lines:#?}");
        assert!(
            lines
                .iter()
                .any(|l| l.trim().starts_with("audit chain · intact · head ")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.ends_with("→ denied by you")),
            "{lines:#?}"
        );
        // Written (a resumed run's record): that file is what prints.
        f.session = task.to_string();
        f.state = Some("stopped by you".into());
        let r = build(&f);
        r.write(&ws).unwrap();
        let lines = cli_lines(&sub, &audit, &task.to_string()[..8]).unwrap();
        assert_eq!(lines, r.markdown().lines().collect::<Vec<_>>());
        assert!(cli_lines(&sub, &audit, "zzzz").is_err());
    }

    #[test]
    fn the_receipt_and_exit_line_count_sub_agents() {
        // The receipt's spend counts every subagent's own rows
        // and lists each by name, nested ones indented; the exit line
        // shows the session total.
        govrun_tui::glyphs::force(Some(false));
        let mut f = scripted();
        f.children = vec![
            govrun_core::subspend::ChildRows {
                id: Uuid::new_v4(),
                name: "arch-review".into(),
                depth: 0,
                usd: 0.41,
                calls: 2,
            },
            govrun_core::subspend::ChildRows {
                id: Uuid::new_v4(),
                name: "deep-check".into(),
                depth: 1,
                usd: 0.10,
                calls: 1,
            },
        ];
        let lines = build(&f).plain(WIDTH);
        let words = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
        let at = |w: &str| {
            lines
                .iter()
                .position(|l| words(l) == w)
                .unwrap_or_else(|| panic!("{w:?} not in {lines:#?}"))
        };
        let spend = at("spend $0.52 · 4 model calls");
        assert_eq!(at("main $0.01 · 1 call"), spend + 1);
        assert_eq!(at("arch-review $0.41 · 2 calls"), spend + 2);
        let deep = at("deep-check $0.10 · 1 call");
        assert_eq!(deep, spend + 3);
        assert!(
            lines[deep].starts_with("    deep-check"),
            "{:?}",
            lines[deep]
        );
        assert_eq!(at("total $0.52 · 4 calls"), spend + 4);
        assert!(
            lines[spend + 5]
                .trim_start()
                .starts_with("estimate: tokens counted by GovRun")
        );

        // The exit line: the session total, its subagents included.
        let mut pane = crate::pane::PaneState::new(crate::pane::PaneInfo {
            model: "claude-sonnet-5".into(),
            enforced: false,
            standalone: true,
            session: "a1b2c3d4-5555-6666-7777-888899990000".into(),
            color: false,
            mascot: false,
            animate: false,
            shift_enter: true,
            mascot_mode: govrun_mascot::ColorMode::None,
            version: "0.1.0".into(),
            connected: false,
            app_installed: false,
            app_configured: true,
            hosted: false,
            tile: false,
            window: 200_000,
            brief: false,
            launcher: false,
            colors16: false,
            caps: None,
        });
        pane.totals.cost_micro_usd = 270_000;
        let team = govrun_team::Team::new(Uuid::new_v4(), "/tmp", Default::default());
        for (name, cost) in [("arch-review", 410_000u64), ("code-quality", 300_000)] {
            team.insert_row(govrun_team::Member {
                id: Uuid::new_v4(),
                name: name.into(),
                parent: None,
                depth: 1,
                task: "review".into(),
                model: "claude-haiku-4-5".into(),
                mode: govrun_team::Mode::Inline,
                status: govrun_team::Status::Done,
                started: std::time::SystemTime::now(),
                finished: None,
                steps: 1,
                tokens_in: 1,
                tokens_out: 1,
                cost_micro_usd: cost,
                context_tokens: 0,
                context_window: 200_000,
                session_log: "/tmp/x.jsonl".into(),
                result: None,
            });
        }
        pane.team = Some(crate::pane::TeamView(team));
        let line = crate::exit_line(&pane, "agent", "1a2b3c4d", crate::Finish::Completed);
        assert!(line.contains("$0.98"), "{line}");
    }
}
