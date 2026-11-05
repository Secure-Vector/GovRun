//! A local, append-only JSON-lines audit log, used when govrun is not
//! connected to the SecureVector app.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use govrun_core::{Error, Event, Result};
use uuid::Uuid;

mod oslock;

/// The longest first line [`LocalAudit::first_event`] reads, in bytes.
pub const FIRST_LINE_MAX: u64 = 64 * 1024;

/// The exit log the launcher keeps beside the audit files.
pub const EXIT_LOG: &str = "govrun.log";

/// The name [`LocalAudit::check_writable`]'s probe file starts with.
const PROBE_PREFIX: &str = ".write-check-";

/// Bytes [`LocalAudit::check_writable`] writes: room for a few records,
/// so a disk (or a file size limit) with no room left fails the check.
pub const PROBE_BYTES: usize = 16 * 1024;

/// The longest audit row a reader takes, in bytes; a longer line is
/// skipped and counted, never held in memory.
pub const LINE_MAX: usize = 16 * 1024 * 1024;

/// The buffer a reader streams a task file through.
pub const READ_BUF: usize = 64 * 1024;

/// The most bytes of a `ToolCall` command an audit row keeps; the rest is
/// replaced by `[truncated N bytes]`.
pub const COMMAND_MAX: usize = 64 * 1024;

/// The most files a `ChangeSet` row lists; one more entry,
/// `[N more files]`, counts the rest.
pub const FILES_MAX: usize = 1000;

/// Whether the session's audit writes are landing: shared by every clone
/// of a [`LocalAudit`] (and so by every gate built on it), read by the
/// pane and the receipt.
#[derive(Debug, Default)]
pub struct AuditHealth {
    degraded: AtomicBool,
    missing: AtomicU64,
}

impl AuditHealth {
    /// True while the last write failed (a later write that lands clears
    /// it).
    pub fn degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }

    /// Rows lost this session (sticky: never goes down).
    pub fn missing(&self) -> u64 {
        self.missing.load(Ordering::Relaxed)
    }

    /// A row landed: the audit is writable again.
    pub fn note_written(&self) {
        self.degraded.store(false, Ordering::Relaxed);
    }

    /// A row was lost: the audit is degraded and one more row is missing.
    pub fn note_lost(&self) {
        self.degraded.store(true, Ordering::Relaxed);
        self.missing.fetch_add(1, Ordering::Relaxed);
    }

    /// The pane's and the receipt's words, once a row is missing.
    pub fn indicator(&self) -> Option<String> {
        missing_text(self.missing())
    }
}

/// `audit write failed: 3 rows missing`, or `None` for none.
pub fn missing_text(missing: u64) -> Option<String> {
    (missing > 0).then(|| {
        format!(
            "audit write failed: {missing} row{} missing",
            if missing == 1 { "" } else { "s" }
        )
    })
}

/// What a task file held: its events (a row of a kind this binary does not
/// know is kept as [`govrun_core::EventKind::Unknown`]) and the lines that
/// could not be read.
#[derive(Debug, Default)]
pub struct TaskRead {
    pub events: Vec<Event>,
    /// Complete lines that are not an event (or longer than
    /// [`LINE_MAX`]). A torn final fragment is not counted.
    pub unreadable: usize,
    /// Rows of a kind written by a newer GovRun.
    pub unknown: usize,
}

impl TaskRead {
    /// `3 unreadable rows`, `1 row of a newer kind`, both, or `None`.
    pub fn note(&self) -> Option<String> {
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let mut parts = Vec::new();
        if self.unreadable > 0 {
            parts.push(format!(
                "{} unreadable row{}",
                self.unreadable,
                plural(self.unreadable)
            ));
        }
        if self.unknown > 0 {
            parts.push(format!(
                "{} row{} of a newer kind",
                self.unknown,
                plural(self.unknown)
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// One line of an audit file, as [`each_line`] hands it over.
enum Line<'a> {
    /// A line without its newline; `ended` is false for a final fragment
    /// with no newline.
    Text { body: &'a [u8], ended: bool },
    /// A line longer than [`LINE_MAX`], skipped without being held;
    /// `ended` is false when it is a final fragment with no newline.
    TooLong { ended: bool },
}

/// Splits `r` into lines, one at a time (memory stays near [`LINE_MAX`]),
/// skipping lines that are only whitespace.
fn each_line<R: BufRead>(mut r: R, mut f: impl FnMut(Line<'_>)) -> Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut r)
            .take(LINE_MAX as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        let ended = line.last() == Some(&b'\n');
        if !ended && line.len() > LINE_MAX {
            // Too long to hold: drop the rest of it.
            let mut rest_ended = false;
            loop {
                let buf = r.fill_buf()?;
                if buf.is_empty() {
                    break;
                }
                match buf.iter().position(|&b| b == b'\n') {
                    Some(i) => {
                        r.consume(i + 1);
                        rest_ended = true;
                        break;
                    }
                    None => {
                        let len = buf.len();
                        r.consume(len);
                    }
                }
            }
            f(Line::TooLong { ended: rest_ended });
            continue;
        }
        let body = if ended {
            &line[..line.len() - 1]
        } else {
            &line[..]
        };
        if body.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        f(Line::Text { body, ended });
    }
    Ok(())
}

/// Reads events from `r` one line at a time (memory stays near
/// [`LINE_MAX`] whatever the file's size): a line that is not an event is
/// skipped and counted, a line longer than [`LINE_MAX`] is skipped without
/// being held, and a final fragment with no newline that does not parse is
/// a torn write, dropped uncounted.
pub fn read_events<R: BufRead>(r: R) -> Result<TaskRead> {
    let mut out = TaskRead::default();
    each_line(r, |line| match line {
        Line::TooLong { ended } => {
            if ended {
                out.unreadable += 1;
            }
        }
        Line::Text { body, ended } => match serde_json::from_slice::<Event>(body) {
            Ok(e) => {
                if matches!(e.kind, govrun_core::EventKind::Unknown) {
                    out.unknown += 1;
                }
                out.events.push(e);
            }
            // A torn write after a crash: no newline and no event.
            Err(_) if !ended => {}
            Err(_) => out.unreadable += 1,
        },
    })?;
    Ok(out)
}

/// The `prev` of a task file's first row: the hash of the task id, so a
/// file moved under another task, or one whose first rows were removed,
/// fails at row 1.
pub fn chain_anchor(task: Uuid) -> String {
    govrun_core::fsutil::sha256_hex(task.to_string().as_bytes())
}

/// What walking a task file's hash chain found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainState {
    /// Every row names the row before it; the first names the task.
    Intact,
    /// Rows written before the chain (no `prev`, or not from the first
    /// row on): nothing to check them against.
    Unchained,
    /// The first row (1-based) where the chain does not hold, and why.
    Broken { row: usize, why: String },
}

/// [`LocalAudit::verify_task`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainReport {
    /// Complete rows (a torn final fragment is not one).
    pub rows: usize,
    pub state: ChainState,
    /// The hash of the last complete row: the next row's `prev`, and what
    /// a reader notes outside the machine.
    pub head: Option<String>,
    /// The file ends in a torn fragment (ignored, as readers ignore it).
    pub torn_tail: bool,
    /// With a noted head ([`LocalAudit::verify_task_noted`]): the first
    /// complete row whose hash starts with it.
    pub noted_row: Option<usize>,
}

/// The whole head, as `govrun audit verify` and `govrun summary` print it.
pub const HEAD_FULL: usize = 64;
/// The head as the receipt prints it: 128 bits, too long to forge a
/// matching prefix for, short enough for the receipt's width.
pub const HEAD_RECEIPT: usize = 32;
/// The shortest noted head `--head` accepts.
pub const HEAD_NOTED_MIN: usize = 32;

/// A noted head as typed: lowercase hex, [`HEAD_NOTED_MIN`] to
/// [`HEAD_FULL`] characters.
pub fn parse_noted_head(s: &str) -> std::result::Result<String, String> {
    let h = s.trim().to_ascii_lowercase();
    if h.len() < HEAD_NOTED_MIN || h.len() > HEAD_FULL || !h.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(format!(
            "a noted head is {HEAD_NOTED_MIN} to {HEAD_FULL} hex characters, as the receipt or `govrun audit verify` printed it"
        ));
    }
    Ok(h)
}

impl ChainReport {
    fn head_cut(&self, chars: usize) -> Option<&str> {
        self.head.as_deref().map(|h| &h[..h.len().min(chars)])
    }

    /// `intact · head <64 hex>`, `unchained (written before the audit
    /// chain)` or `broken at row N: <why>`.
    pub fn status(&self) -> String {
        self.status_with(HEAD_FULL)
    }

    fn status_with(&self, chars: usize) -> String {
        match &self.state {
            ChainState::Intact => match self.head_cut(chars) {
                Some(h) => format!("intact · head {h}"),
                None => "intact".to_string(),
            },
            ChainState::Unchained => "unchained (written before the audit chain)".to_string(),
            ChainState::Broken { row, why } => format!("broken at row {row}: {why}"),
        }
    }

    /// The chain's one line, its head cut to `chars` hex ([`HEAD_RECEIPT`]
    /// on the receipt, [`HEAD_FULL`] in the summary): `audit chain ·
    /// intact · head <hex>`, `· broken at row N` or `· unchained`.
    pub fn chain_line(&self, chars: usize) -> String {
        match &self.state {
            ChainState::Intact => format!("audit chain · {}", self.status_with(chars)),
            ChainState::Unchained => "audit chain · unchained".to_string(),
            ChainState::Broken { row, .. } => format!("audit chain · broken at row {row}"),
        }
    }
}

/// Walks the chain of the task file read from `r` (see
/// [`LocalAudit::verify_task`]).
pub fn verify_chain<R: BufRead>(r: R, task: Uuid, noted: Option<&str>) -> Result<ChainReport> {
    use govrun_core::fsutil::sha256_hex;
    let anchor = chain_anchor(task);
    let mut noted_row: Option<usize> = None;
    let mut rows = 0usize;
    let mut head: Option<String> = None;
    let mut torn_tail = false;
    let mut broken: Option<(usize, String)> = None;
    // A row carried `prev`; from then on every row must.
    let mut chained = false;
    // The chain started after row 1 (older rows before it).
    let mut late_start = false;
    each_line(r, |line| {
        let (body, event) = match line {
            Line::TooLong { ended: false } => {
                torn_tail = true;
                return;
            }
            Line::TooLong { ended: true } => {
                rows += 1;
                // Unhashable without holding it: nothing can chain to it.
                head = None;
                if broken.is_none() {
                    broken = Some((rows, "unreadable row".to_string()));
                }
                return;
            }
            Line::Text { body, ended } => match serde_json::from_slice::<Event>(body) {
                Ok(e) => (body, Some(e)),
                Err(_) if !ended => {
                    torn_tail = true;
                    return;
                }
                Err(_) => (body, None),
            },
        };
        rows += 1;
        let hash = sha256_hex(body);
        if noted_row.is_none() && noted.is_some_and(|n| !n.is_empty() && hash.starts_with(n)) {
            noted_row = Some(rows);
        }
        let before = head.replace(hash);
        if broken.is_some() {
            return;
        }
        let Some(event) = event else {
            broken = Some((rows, "unreadable row".to_string()));
            return;
        };
        match event.prev {
            None if chained => broken = Some((rows, "missing prev".to_string())),
            None => {}
            Some(p) => {
                if rows == 1 {
                    if p != anchor {
                        broken = Some((1, "anchor does not match the task id".to_string()));
                    }
                } else if before.as_deref() != Some(p.as_str()) {
                    broken = Some((rows, format!("prev does not match row {}", rows - 1)));
                }
                if !chained && rows > 1 {
                    late_start = true;
                }
                chained = true;
            }
        }
    })?;
    let state = match broken {
        Some((row, why)) => ChainState::Broken { row, why },
        None if rows > 0 && (!chained || late_start) => ChainState::Unchained,
        None => ChainState::Intact,
    };
    Ok(ChainReport {
        rows,
        state,
        head,
        torn_tail,
        noted_row,
    })
}

/// `event` with its large fields cut to size for the audit row: a
/// `ToolCall` command past [`COMMAND_MAX`] bytes ends `[truncated N
/// bytes]`, a `ChangeSet` past [`FILES_MAX`] files ends `[N more files]`
/// (protected when any file it stands for is).
fn capped(event: &Event) -> std::borrow::Cow<'_, Event> {
    use govrun_core::EventKind;
    match &event.kind {
        EventKind::ToolCall {
            command: Some(c), ..
        } if c.len() > COMMAND_MAX => {
            let mut e = event.clone();
            if let EventKind::ToolCall {
                command: Some(c), ..
            } = &mut e.kind
            {
                cut_text(c);
            }
            std::borrow::Cow::Owned(e)
        }
        EventKind::ToolCallStarted {
            summary, subject, ..
        } if summary.len() > COMMAND_MAX || subject.len() > COMMAND_MAX => {
            let mut e = event.clone();
            if let EventKind::ToolCallStarted {
                summary, subject, ..
            } = &mut e.kind
            {
                cut_text(summary);
                cut_text(subject);
            }
            std::borrow::Cow::Owned(e)
        }
        EventKind::ChangeSet { files } if files.len() > FILES_MAX => {
            let mut e = event.clone();
            if let EventKind::ChangeSet { files } = &mut e.kind {
                let rest = files.split_off(FILES_MAX);
                files.push(govrun_core::ChangedFile {
                    path: format!("[{} more files]", rest.len()),
                    added: rest.iter().fold(0u32, |a, f| a.saturating_add(f.added)),
                    removed: rest.iter().fold(0u32, |a, f| a.saturating_add(f.removed)),
                    protected: rest.iter().any(|f| f.protected),
                });
            }
            std::borrow::Cow::Owned(e)
        }
        _ => std::borrow::Cow::Borrowed(event),
    }
}

/// `c` cut to [`COMMAND_MAX`] bytes (on a character boundary) ending
/// `[truncated N bytes]`; shorter text is left as it is.
fn cut_text(c: &mut String) {
    if c.len() <= COMMAND_MAX {
        return;
    }
    let mut cut = COMMAND_MAX;
    while !c.is_char_boundary(cut) {
        cut -= 1;
    }
    let dropped = c.len() - cut;
    c.truncate(cut);
    c.push_str(&format!(" [truncated {dropped} bytes]"));
}

/// Makes `dir` (and missing parents) and sets it owner-only (0700 on
/// unix) through the opened folder, never by path.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        let folder = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(dir)?;
        folder.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A local audit log directory, one JSON-lines file per task.
#[derive(Debug, Clone)]
pub struct LocalAudit {
    dir: PathBuf,
    /// Shared by clones: see [`AuditHealth`].
    health: Arc<AuditHealth>,
}

impl LocalAudit {
    /// Opens the default audit directory: `<data_local_dir>/govrun/audit/`
    /// (see `govrun_core::paths`; `GOVRUN_HOME` overrides the folder).
    pub fn open_default() -> Result<LocalAudit> {
        let dir = LocalAudit::default_dir()
            .ok_or_else(|| Error::Config("could not determine local data directory".to_string()))?;
        LocalAudit::open(dir)
    }

    /// The default audit directory, `<data_local_dir>/govrun/audit/`, or
    /// `None` when there is no local data directory.
    pub fn default_dir() -> Option<PathBuf> {
        govrun_core::paths::data_dir().map(|base| base.join("audit"))
    }

    /// The audit folder at `dir` as it is, without creating or changing
    /// anything (for reports such as `govrun doctor`).
    pub fn existing(dir: impl Into<PathBuf>) -> LocalAudit {
        LocalAudit {
            dir: dir.into(),
            health: Arc::default(),
        }
    }

    /// Whether this session's writes are landing (shared by clones).
    pub fn health(&self) -> Arc<AuditHealth> {
        self.health.clone()
    }

    /// Vets an audit folder the user named (`GOVRUN_AUDIT_DIR`) before
    /// anything opens it: it must be absent (it is then created 0700) or
    /// an existing folder that is owner-only and holds nothing but audit
    /// files (`*.jsonl`, their `*.jsonl.lock` append locks, the exit log
    /// `govrun.log`, a stray write probe).
    /// Anything else is refused with the reason, so a mistyped path never
    /// gets created or chmodded. Nothing is changed here.
    pub fn vet_explicit(dir: &Path) -> std::result::Result<(), String> {
        let meta = match fs::symlink_metadata(dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Absent: the folders above it must not be links either,
                // or the folder would be created wherever they point.
                return match link_on_the_way(dir) {
                    Some(why) => Err(why),
                    None => Ok(()),
                };
            }
            Err(e) => return Err(e.to_string()),
        };
        if meta.file_type().is_symlink() {
            return Err("is a link".to_string());
        }
        if let Some(why) = link_on_the_way(dir) {
            return Err(why);
        }
        if !meta.is_dir() {
            return Err("not a folder".to_string());
        }
        #[cfg(unix)]
        {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(format!("not owner-only (mode {mode:o})"));
            }
        }
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let file = entry.file_type().is_ok_and(|t| t.is_file());
            let ours = name.ends_with(".jsonl")
                || name.ends_with(LOCK_SUFFIX)
                || name == EXIT_LOG
                || name.starts_with(PROBE_PREFIX);
            if !(file && ours) {
                return Err(format!("holds {name}, not an audit file"));
            }
        }
        Ok(())
    }

    /// Proves the directory takes a record before anything runs: a probe
    /// file is created (owner-only), written with [`PROBE_BYTES`] and
    /// removed. A read-only folder, a file where the folder should be, or
    /// a full disk fails here, so no turn runs unrecorded.
    pub fn check_writable(&self) -> std::io::Result<()> {
        if !self.dir.is_dir() {
            return Err(std::io::Error::other("not a folder"));
        }
        let probe = self
            .dir
            .join(format!("{PROBE_PREFIX}{}", std::process::id()));
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
        }
        let wrote = opts.open(&probe).and_then(|mut f| {
            f.write_all(&[b'\n'; PROBE_BYTES])?;
            f.flush()
        });
        let _ = fs::remove_file(&probe);
        wrote
    }

    /// Opens (creating if needed) an audit directory at the given path.
    /// The directory is locked down to the current user (mode 0700 on unix);
    /// audit files carry sensitive tool output, so nothing here should be
    /// group- or world-readable.
    ///
    /// The folder is resolved once, here, and its real path pinned: a data
    /// folder moved elsewhere and linked back works, and a link swapped in
    /// later cannot redirect the session. (A folder the user names with
    /// `GOVRUN_AUDIT_DIR` is vetted first and may not go through a link;
    /// see [`LocalAudit::vet_explicit`].)
    pub fn open(dir: impl Into<PathBuf>) -> Result<LocalAudit> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        let dir = fs::canonicalize(&dir)?;
        make_private_dir(&dir)?;
        Ok(LocalAudit {
            dir,
            health: Arc::default(),
        })
    }

    fn task_path(&self, task_id: Uuid) -> PathBuf {
        self.dir.join(format!("{task_id}.jsonl"))
    }

    /// The audit directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The path of a task's audit file (it may not exist yet).
    pub fn task_file(&self, task_id: Uuid) -> PathBuf {
        self.task_path(task_id)
    }

    /// Appends one event as a single JSON line to that task's audit file.
    /// The line is serialized and newline-terminated up front and written
    /// with a single `write_all`, which keeps a well-behaved reader from
    /// seeing a half-written line in the common case, though it is not a
    /// hard cross-process guarantee. If a previous append was itself torn
    /// by a crash (the file doesn't end on a newline), that partial tail
    /// is truncated off before this line is written, so the file never
    /// accumulates garbage between valid lines.
    pub fn append(&self, event: &Event) -> Result<()> {
        // One append at a time in this process: two threads (the agent's
        // loop and the screen's) seeking to the end together would write
        // at the same offset, and one row would be lost.
        static APPEND: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = APPEND.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.task_path(event.task_id);

        // One append at a time across processes too: the torn-tail repair
        // below reads the length and then shortens the file, and another
        // process appending in between would have its complete row cut off.
        // The lock is an OS lock on a sibling `<task>.jsonl.lock`, never on
        // the audit file itself: on Windows a file lock is mandatory and
        // would make readers of the audit file fail while it is held.
        // The folder was deleted under a running session: made again
        // (owner-only) rather than failing every row until a restart.
        if matches!(fs::symlink_metadata(&self.dir), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            make_private_dir(&self.dir)?;
        }
        let _held = lock_task(&lock_path(&path))?;

        // Append mode: on POSIX every write lands at the end as one unit, so
        // two processes appending the same file cannot overwrite each other.
        // The in-process lock above covers threads; this covers processes.
        let mut open_opts = OpenOptions::new();
        open_opts.create(true).read(true).append(true);
        #[cfg(unix)]
        {
            // Only applies when the file is newly created; an existing file
            // keeps whatever mode it already had, so re-assert it below.
            open_opts.mode(0o600);
        }
        let mut file = open_opts.open(&path)?;
        #[cfg(unix)]
        {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }

        // Only the last byte says whether a previous append was torn; reading
        // the whole file on every event would cost megabytes on a long task.
        let len = file.metadata()?.len();
        let mut last = [0u8; 1];
        if len > 0 {
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
        }
        if len > 0 && last[0] != b'\n' {
            // The tail after the last newline: find that newline in a bounded
            // window from the end, scanning back further only if the window
            // holds none.
            let row_start = last_line_start(&mut file, len)?;
            // A complete row whose newline never landed is kept and given
            // its newline; only a fragment that is not an event is cut.
            let complete = len - row_start <= LINE_MAX as u64 && {
                let mut frag = Vec::with_capacity((len - row_start) as usize);
                file.seek(SeekFrom::Start(row_start))?;
                (&mut file).take(len - row_start).read_to_end(&mut frag)?;
                serde_json::from_slice::<Event>(&frag).is_ok()
            };
            if complete {
                file.write_all(b"\n")?;
            } else {
                // Truncation needs a write handle (append-only cannot shorten
                // a file on Windows); the rare repair opens one just for this.
                OpenOptions::new()
                    .write(true)
                    .open(&path)?
                    .set_len(row_start)?;
            }
        }
        // The chain: this row names the hash of the last complete row as
        // it is in the file (after the repair, so a torn fragment never
        // enters it), or the task id when there is none. Cap first, so
        // the next row hashes exactly these bytes.
        let len = file.metadata()?.len();
        let prev = match last_row(&mut file, len)? {
            Some(row) => govrun_core::fsutil::sha256_hex(&row),
            None => chain_anchor(event.task_id),
        };
        let mut row = capped(event).into_owned();
        row.prev = Some(prev);
        file.seek(SeekFrom::End(0))?;

        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        file.write_all(&line)?;
        Ok(())
    }

    /// The ids of every task with an audit file in this directory, in no
    /// particular order. Files not named `<uuid>.jsonl` are skipped.
    pub fn list_tasks(&self) -> Result<Vec<Uuid>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// Reads only the first event of a task's audit file, without loading
    /// the rest. `Ok(None)` when the file is missing or empty; an error when
    /// the first line is unreadable, longer than [`FIRST_LINE_MAX`] bytes,
    /// or not a valid event.
    pub fn first_event(&self, task_id: Uuid) -> Result<Option<Event>> {
        let path = self.task_path(task_id);
        let file = match fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::Io(e)),
        };
        let mut line = Vec::new();
        BufReader::new(file)
            .take(FIRST_LINE_MAX)
            .read_until(b'\n', &mut line)?;
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&line)?))
    }

    /// Walks a task file's hash chain without taking the append lock:
    /// every row's `prev` must be the hash of the row before it (the
    /// first row's, of the task id). A file that does not exist is a
    /// `NotFound` I/O error.
    pub fn verify_task(&self, task: Uuid) -> Result<ChainReport> {
        self.verify_task_noted(task, None)
    }

    /// [`LocalAudit::verify_task`], also finding the row whose hash a
    /// noted head (from [`parse_noted_head`]) names: a head noted while
    /// the task ran still names its row after the task grew.
    pub fn verify_task_noted(&self, task: Uuid, noted: Option<&str>) -> Result<ChainReport> {
        let file = fs::File::open(self.task_path(task))?;
        verify_chain(BufReader::with_capacity(READ_BUF, file), task, noted)
    }

    /// Reads back all events recorded for a task, in append order. A line
    /// that is not an event is skipped (see [`LocalAudit::read_task_counted`]
    /// for how many), so one damaged row never costs the rest.
    pub fn read_task(&self, task_id: Uuid) -> Result<Vec<Event>> {
        Ok(self.read_task_counted(task_id)?.events)
    }

    /// [`LocalAudit::read_task`] with the lines it could not read counted.
    ///
    /// The file is streamed one line at a time ([`read_events`]), as raw
    /// bytes (a torn fragment that cuts a multi-byte character in half is
    /// not an I/O error), so a long task's log is never held whole.
    pub fn read_task_counted(&self, task_id: Uuid) -> Result<TaskRead> {
        let path = self.task_path(task_id);
        let file = match fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(TaskRead::default()),
            Err(e) => return Err(Error::Io(e)),
        };
        read_events(BufReader::with_capacity(READ_BUF, file))
    }
}

/// Where the last line of an open file of `len` bytes starts: just after
/// its last newline, or 0. Reads backwards in windows that start at
/// [`TAIL_FIRST_WINDOW`] and double up to [`TAIL_READ_MAX`], so a normal
/// row costs one small read.
fn last_line_start(file: &mut fs::File, len: u64) -> std::io::Result<u64> {
    let mut end = len;
    let mut size = TAIL_FIRST_WINDOW;
    while end > 0 {
        let window = end.min(size);
        size = (size * 2).min(TAIL_READ_MAX);
        let start = end - window;
        file.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::with_capacity(window as usize);
        (&mut *file).take(window).read_to_end(&mut buf)?;
        if let Some(pos) = buf.iter().rposition(|&b| b == b'\n') {
            return Ok(start + pos as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// The first window [`last_line_start`] reads back from the end.
const TAIL_FIRST_WINDOW: u64 = 8 * 1024;

/// The bytes of the last complete, non-blank row of an open file of
/// `len` bytes that ends on a newline (or is empty), without its newline;
/// `None` when there is none. At most `LINE_MAX + 1` bytes are read: a
/// longer row (which the verifier reports as unreadable, breaking the
/// chain there) is chained to by the hash of those bytes, never held whole.
fn last_row(file: &mut fs::File, len: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut end = len;
    while end > 0 {
        // `end - 1` is the row's newline.
        let start = last_line_start(file, end - 1)?;
        let full = end - 1 - start;
        let take = full.min(LINE_MAX as u64 + 1);
        let mut row = Vec::with_capacity(take as usize);
        file.seek(SeekFrom::Start(start))?;
        (&mut *file).take(take).read_to_end(&mut row)?;
        if take < full || !row.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(Some(row));
        }
        end = start;
    }
    Ok(None)
}

/// Why `dir` is refused when a folder on its way is a link: every
/// component that exists is checked, not just the last, so an audit folder
/// is never created or used behind a link someone else can swap. A link
/// owned by root (the system's own, such as macOS `/var` and `/tmp`) is
/// allowed; `..` is refused outright.
fn link_on_the_way(dir: &Path) -> Option<String> {
    let abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(dir)
    };
    let mut p = PathBuf::new();
    for c in abs.components() {
        if c == std::path::Component::ParentDir {
            return Some("names `..`: give the folder's own path".to_string());
        }
        p.push(c);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() && !system_link(&m) => {
                return Some(format!("goes through a link ({})", p.display()));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    None
}

#[cfg(unix)]
fn system_link(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.uid() == 0
}

#[cfg(not(unix))]
fn system_link(_: &fs::Metadata) -> bool {
    false
}

/// The suffix of the sibling file an append locks (`<task>.jsonl.lock`).
const LOCK_SUFFIX: &str = ".jsonl.lock";

/// The lock file beside a task's audit file.
fn lock_path(audit_file: &Path) -> PathBuf {
    let mut name = audit_file.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// How long an append waits for another process's lock before giving up.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(12);

/// The held append lock: an exclusive OS lock ([`oslock`]) on the task's
/// lock file, released when this drops (and by the OS if the process
/// dies).
struct TaskLock(fs::File);

impl Drop for TaskLock {
    fn drop(&mut self) {
        oslock::unlock(&self.0);
    }
}

/// Opens the task's lock file (created owner-only, never deleted: deleting
/// it would let a waiter lock a file a newcomer no longer sees) and takes
/// an exclusive lock on it, waiting up to [`LOCK_WAIT`].
fn lock_task(path: &Path) -> Result<TaskLock> {
    let file = open_lock_file(path)?;
    let began = std::time::Instant::now();
    let mut pause = std::time::Duration::from_millis(1);
    loop {
        if oslock::try_lock(&file)? {
            return Ok(TaskLock(file));
        }
        if began.elapsed() > LOCK_WAIT {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("audit file is locked: {}", path.display()),
            )
            .into());
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(std::time::Duration::from_millis(20));
    }
}

/// Opens (or creates, owner-only) a lock file, never through a link.
fn open_lock_file(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        // Never follow a link planted at the lock path.
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// An exclusive OS lock on a lock file ([`try_lock_file`]), held until it
/// drops; the OS releases it if the process dies.
#[derive(Debug)]
pub struct FileLock(fs::File);

impl FileLock {
    /// The locked file, for its holder to write in (on Windows the first
    /// byte is the locked range: others read past it).
    pub fn file(&self) -> &fs::File {
        &self.0
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        oslock::unlock(&self.0);
    }
}

/// Takes an exclusive lock on the file at `path` (created owner-only if
/// missing, never through a link, left on disk) without waiting:
/// `Ok(None)` when another handle, in this process or another, holds it.
pub fn try_lock_file(path: &Path) -> std::io::Result<Option<FileLock>> {
    let file = open_lock_file(path)?;
    if oslock::try_lock(&file)? {
        Ok(Some(FileLock(file)))
    } else {
        Ok(None)
    }
}

/// The most bytes one [`tail_task`] call reads.
pub const TAIL_READ_MAX: u64 = 1024 * 1024;

/// What one [`tail_task`] call read.
#[derive(Debug)]
pub struct Tail {
    /// The complete events read, in order.
    pub events: Vec<Event>,
    /// The offset to pass next time.
    pub offset: u64,
    /// The file was shorter than the offset passed in (truncated or
    /// replaced), so it was read again from the start: whatever the caller
    /// built from earlier reads is stale.
    pub rewound: bool,
    /// Lines skipped: longer than [`LINE_MAX`], or complete but not an
    /// event.
    pub skipped: usize,
}

/// Reads the events appended to the audit file at `path` since byte
/// `offset`, for tailing a task that is still running. Returns the events
/// and the offset to pass next time.
///
/// Only newline-terminated lines are consumed: a final fragment without a
/// newline may be a write still in progress (or a torn write that the next
/// append truncates), so it is left for the next call. A complete line
/// that does not parse is skipped rather than failing the whole tail. A
/// missing file reads as empty; a file shorter than `offset` (truncated
/// under us) is read again from the start.
pub fn read_task_from(path: &Path, offset: u64) -> Result<(Vec<Event>, u64)> {
    let t = tail_task(path, offset)?;
    Ok((t.events, t.offset))
}

/// [`read_task_from`] with the rewind reported, reading [`TAIL_READ_MAX`]
/// bytes per call, more when one row is longer than that: a row up to
/// [`LINE_MAX`] bytes is read whole, a longer line is skipped and counted
/// in [`Tail::skipped`]. Only a regular file is read (a symlink or
/// anything else reads as empty).
pub fn tail_task(path: &Path, offset: u64) -> Result<Tail> {
    let empty = |offset| Tail {
        events: Vec::new(),
        offset,
        rewound: false,
        skipped: 0,
    };
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Ok(empty(offset)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty(offset)),
        Err(e) => return Err(Error::Io(e)),
    }
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty(offset)),
        Err(e) => return Err(Error::Io(e)),
    };
    let len = file.metadata()?.len();
    let rewound = len < offset;
    let start = if rewound { 0 } else { offset };
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    (&mut file).take(TAIL_READ_MAX).read_to_end(&mut bytes)?;

    let mut skipped = 0;
    let end = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(end) => end,
        None if (bytes.len() as u64) < TAIL_READ_MAX => {
            // A fragment still being written: left for the next call.
            return Ok(Tail {
                events: Vec::new(),
                offset: start,
                rewound,
                skipped,
            });
        }
        None => {
            // One row longer than the window: read on to its newline, up to
            // the line cap.
            let more = (LINE_MAX as u64 + 1).saturating_sub(bytes.len() as u64);
            let mut rest = Vec::new();
            (&mut file).take(more).read_to_end(&mut rest)?;
            match rest.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    bytes.extend_from_slice(&rest[..=i]);
                    bytes.len() - 1
                }
                None if bytes.len() + rest.len() > LINE_MAX => {
                    // Past the cap: skip up to its newline (or as far as
                    // the file goes; the rest is skipped next time as a
                    // line that is not an event).
                    let mut at = start + (bytes.len() + rest.len()) as u64;
                    let mut buf = vec![0u8; READ_BUF];
                    loop {
                        let n = file.read(&mut buf)?;
                        if n == 0 {
                            return Ok(Tail {
                                events: Vec::new(),
                                offset: at,
                                rewound,
                                skipped,
                            });
                        }
                        if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
                            return Ok(Tail {
                                events: Vec::new(),
                                offset: at + i as u64 + 1,
                                rewound,
                                skipped: 1,
                            });
                        }
                        at += n as u64;
                    }
                }
                // Still being written.
                None => {
                    return Ok(Tail {
                        events: Vec::new(),
                        offset: start,
                        rewound,
                        skipped,
                    });
                }
            }
        }
    };
    let mut events = Vec::new();
    for chunk in bytes[..end].split(|&b| b == b'\n') {
        if chunk.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        match serde_json::from_slice(chunk) {
            Ok(e) => events.push(e),
            Err(_) => skipped += 1,
        }
    }
    Ok(Tail {
        events,
        offset: start + end as u64 + 1,
        rewound,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use govrun_core::{EngineId, EventKind};
    use tempfile::tempdir;

    fn event(task_id: Uuid, cwd: &str) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "claude".to_string(),
                cwd: cwd.to_string(),
                pid: None,
                enforced: None,
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
        }
    }

    #[test]
    fn appends_from_many_threads_lose_no_row() {
        let dir = tempdir().expect("tempdir");
        let audit = std::sync::Arc::new(LocalAudit::open(dir.path()).expect("open"));
        let task_id = Uuid::new_v4();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let a = audit.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        a.append(&event(task_id, &format!("/t{t}/{i}")))
                            .expect("append");
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(audit.read_task(task_id).expect("read").len(), 400);
        let chain = audit.verify_task(task_id).expect("verify");
        assert_eq!(chain.state, ChainState::Intact);
        assert_eq!(chain.rows, 400);
    }

    #[test]
    fn appends_and_reads_back_in_order() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();

        let e1 = event(task_id, "/one");
        let e2 = event(task_id, "/two");
        let e3 = event(task_id, "/three");

        audit.append(&e1).expect("append 1");
        audit.append(&e2).expect("append 2");
        audit.append(&e3).expect("append 3");

        let events = audit.read_task(task_id).expect("read");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].id, e1.id);
        assert_eq!(events[1].id, e2.id);
        assert_eq!(events[2].id, e3.id);
    }

    #[test]
    fn an_old_observed_file_without_verdict_rows_still_reads() {
        // Written before observed calls carried an explicit verdict: a
        // start and a finish, no `verdict` line.
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task = Uuid::new_v4();
        let old = format!(
            concat!(
                r#"{{"id":"{a}","task_id":"{t}","at":"2026-01-01T00:00:00Z","kind":{{"type":"tool_call_started","tool":"bash","summary":"ls"}}}}"#,
                "\n",
                r#"{{"id":"{b}","task_id":"{t}","at":"2026-01-01T00:00:01Z","kind":{{"type":"tool_call","tool":"bash","command":"ls","paths":[],"exit_code":0,"bytes_returned":3}}}}"#,
                "\n"
            ),
            a = Uuid::new_v4(),
            b = Uuid::new_v4(),
            t = task
        );
        fs::write(audit.task_file(task), old).expect("write");
        let events = audit.read_task(task).expect("read");
        assert_eq!(events.len(), 2);
        let calls = govrun_core::calls(&events);
        assert_eq!((calls.len(), calls[0].word), (1, "none"));

        // A new line with the explicit verdict appends and folds in.
        let recorded = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: task,
            at: Utc::now(),
            kind: EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "pwd".into(),
                subject: String::new(),
            },
        };
        audit.append(&recorded).expect("append");
        audit
            .append(&Event {
                prev: None,
                id: Uuid::new_v4(),
                task_id: task,
                at: Utc::now(),
                kind: EventKind::Verdict {
                    tool: "bash".into(),
                    verdict: govrun_core::VerdictKind::Allow,
                    rule: Some(govrun_core::RECORDED_RULE.into()),
                    reason: None,
                },
            })
            .expect("append");
        let words: Vec<&str> = govrun_core::calls(&audit.read_task(task).expect("read"))
            .iter()
            .map(|c| c.word)
            .collect();
        assert_eq!(words, ["none", "recorded"]);
    }

    #[test]
    fn read_task_from_tails_new_lines_and_leaves_a_torn_tail() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let first = event(Uuid::new_v4(), "/a");
        let task = first.task_id;
        audit.append(&first).expect("append");
        let path = audit.task_file(task);
        let (evs, off) = read_task_from(&path, 0).expect("read");
        assert_eq!(evs.len(), 1);

        let two = [event(task, "/b"), event(task, "/c")];
        for e in &two {
            audit.append(e).expect("append");
        }
        let (evs, off2) = read_task_from(&path, off).expect("read");
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].id, two[0].id);
        assert_eq!(evs[1].id, two[1].id);
        assert!(off2 > off);

        // A torn last line stays for the next poll.
        let line = serde_json::to_vec(&event(task, "/d")).expect("json");
        let (head, tail) = line.split_at(line.len() / 2);
        let mut f = OpenOptions::new().append(true).open(&path).expect("open");
        f.write_all(head).expect("write");
        let (evs, off3) = read_task_from(&path, off2).expect("read");
        assert!(evs.is_empty());
        assert_eq!(off3, off2);
        f.write_all(tail).expect("write");
        f.write_all(b"\n").expect("write");
        let (evs, off4) = read_task_from(&path, off3).expect("read");
        assert_eq!(evs.len(), 1);
        assert!(off4 > off3);

        let (evs, _) = read_task_from(&dir.path().join("missing.jsonl"), 0).expect("read");
        assert!(evs.is_empty());
    }

    #[test]
    fn tail_task_reports_rewind_and_skips_non_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let e = event(Uuid::new_v4(), "/a");
        audit.append(&e).expect("append");
        let path = audit.task_file(e.task_id);
        let t = tail_task(&path, 0).expect("tail");
        assert!(!t.rewound);
        let t = tail_task(&path, t.offset + 100).expect("tail");
        assert!(t.rewound);
        assert_eq!(t.events.len(), 1);
        #[cfg(unix)]
        {
            let link = dir.path().join("link.jsonl");
            std::os::unix::fs::symlink(&path, &link).expect("symlink");
            assert!(tail_task(&link, 0).expect("tail").events.is_empty());
        }
    }

    #[test]
    fn list_tasks_finds_task_files_only() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        audit.append(&event(a, "/a")).expect("append a");
        audit.append(&event(b, "/b")).expect("append b");
        fs::write(dir.path().join("notes.txt"), "x").expect("write");
        fs::write(dir.path().join("bad.jsonl"), "x").expect("write");
        let mut ids = audit.list_tasks().expect("list");
        ids.sort();
        let mut want = vec![a, b];
        want.sort();
        assert_eq!(ids, want);
    }

    #[test]
    fn first_event_reads_only_the_first_line() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        assert!(audit.first_event(task_id).expect("missing").is_none());
        let e1 = event(task_id, "/one");
        audit.append(&e1).expect("append");
        audit.append(&event(task_id, "/two")).expect("append");
        let first = audit.first_event(task_id).expect("read").expect("some");
        assert_eq!(first.id, e1.id);
        let bad = Uuid::new_v4();
        fs::write(dir.path().join(format!("{bad}.jsonl")), "{broken\n").expect("write");
        assert!(audit.first_event(bad).is_err());
    }

    #[test]
    fn read_task_with_no_events_is_empty() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let events = audit.read_task(Uuid::new_v4()).expect("read");
        assert!(events.is_empty());
    }

    #[test]
    fn torn_final_line_is_dropped_not_errored() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();

        let e1 = event(task_id, "/one");
        let e2 = event(task_id, "/two");
        audit.append(&e1).expect("append 1");
        audit.append(&e2).expect("append 2");

        // Simulate a crash mid-append: a partial JSON fragment with no
        // trailing newline, appended directly to the file.
        let path = dir.path().join(format!("{task_id}.jsonl"));
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for corruption");
        file.write_all(b"{\"id\":\"not-quite-json")
            .expect("write partial line");

        let events = audit
            .read_task(task_id)
            .expect("read should not error on a torn final line");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, e1.id);
        assert_eq!(events[1].id, e2.id);
    }

    #[test]
    fn torn_multibyte_final_fragment_is_dropped_not_errored() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();

        let e1 = event(task_id, "/one");
        audit.append(&e1).expect("append 1");

        // Two of the three bytes of a euro sign (U+20AC), with no trailing
        // newline: an invalid, torn multi-byte UTF-8 fragment. A UTF-8
        // validating line reader would hard-error on this; the byte-based
        // reader just fails to parse it as JSON and, since it's last,
        // treats it as a torn write.
        let path = dir.path().join(format!("{task_id}.jsonl"));
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for corruption");
        file.write_all(&[0xE2, 0x82])
            .expect("write torn multibyte fragment");

        let events = audit
            .read_task(task_id)
            .expect("read should not error on a torn multibyte fragment");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, e1.id);
    }

    /// A raw JSON line for `e` with its `type` replaced by `ty`.
    fn line_of_type(e: &Event, ty: &str) -> String {
        let mut v = serde_json::to_value(e).expect("value");
        v["kind"]["type"] = serde_json::Value::String(ty.to_string());
        v["kind"]["future_field"] = serde_json::Value::from(7);
        serde_json::to_string(&v).expect("json")
    }

    #[test]
    fn a_complete_last_row_without_its_newline_is_kept_by_the_next_append() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let (e1, e2) = (event(task_id, "/one"), event(task_id, "/two"));
        audit.append(&e1).expect("append 1");
        audit.append(&e2).expect("append 2");
        // The second row is complete but its newline never landed.
        let path = audit.task_file(task_id);
        let raw = fs::read(&path).expect("raw");
        fs::write(&path, &raw[..raw.len() - 1]).expect("strip newline");
        assert_eq!(audit.read_task(task_id).expect("read").len(), 2);

        let e3 = event(task_id, "/three");
        audit.append(&e3).expect("append 3");
        let ids: Vec<Uuid> = audit
            .read_task(task_id)
            .expect("read")
            .iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, [e1.id, e2.id, e3.id]);
        let text = fs::read_to_string(&path).expect("text");
        assert_eq!(text.lines().count(), 3);
        assert!(text.ends_with('\n'));
        for l in text.lines() {
            serde_json::from_str::<Event>(l).expect("each row is well-formed");
        }
    }

    #[test]
    fn a_garbage_middle_line_is_skipped_and_counted() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let e1 = event(task_id, "/one");
        audit.append(&e1).expect("append 1");
        let path = audit.task_file(task_id);
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        writeln!(file, "not json at all").expect("write bad line");
        writeln!(file, "{{\"also\": \"not an event\"}}").expect("write bad line");
        let e2 = event(task_id, "/two");
        audit.append(&e2).expect("append 2");

        let events = audit
            .read_task(task_id)
            .expect("bad lines never fail the read");
        assert_eq!(events.len(), 2);
        let read = audit.read_task_counted(task_id).expect("read");
        assert_eq!(read.events.len(), 2);
        assert_eq!(read.unreadable, 2);
        assert_eq!(read.unknown, 0);
        assert_eq!(read.note().as_deref(), Some("2 unreadable rows"));
    }

    #[test]
    fn a_row_of_a_future_type_reads_as_a_counted_unknown_row() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let (e1, e3) = (event(task_id, "/one"), event(task_id, "/three"));
        audit.append(&e1).expect("append 1");
        let path = audit.task_file(task_id);
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        writeln!(
            file,
            "{}",
            line_of_type(&event(task_id, "/two"), "teleported")
        )
        .expect("write");
        audit.append(&e3).expect("append 3");

        let read = audit
            .read_task_counted(task_id)
            .expect("a newer row never fails the read");
        assert_eq!(read.events.len(), 3);
        assert!(matches!(read.events[1].kind, EventKind::Unknown));
        assert_eq!(read.unknown, 1);
        assert_eq!(read.unreadable, 0);
        assert_eq!(read.note().as_deref(), Some("1 row of a newer kind"));
    }

    /// A reader that fails the test when asked for more than `max` bytes
    /// at once, and counts what it hands out.
    struct Bounded<R> {
        inner: R,
        max: usize,
        biggest: usize,
    }

    impl<R: Read> Read for Bounded<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.biggest = self.biggest.max(buf.len());
            assert!(
                buf.len() <= self.max,
                "asked for {} bytes at once",
                buf.len()
            );
            self.inner.read(buf)
        }
    }

    #[test]
    fn five_megabytes_of_rows_are_read_line_by_line() {
        let task_id = Uuid::new_v4();
        let mut raw = Vec::new();
        let mut n = 0;
        while raw.len() < 5 * 1024 * 1024 {
            raw.extend(serde_json::to_vec(&event(task_id, &"x".repeat(900))).expect("json"));
            raw.push(b'\n');
            n += 1;
        }
        let mut src = Bounded {
            inner: std::io::Cursor::new(raw),
            max: READ_BUF,
            biggest: 0,
        };
        let read = read_events(BufReader::with_capacity(READ_BUF, &mut src)).expect("read");
        assert_eq!(read.events.len(), n);
        assert_eq!(read.unreadable, 0);
        assert!(src.biggest <= READ_BUF);
    }

    #[test]
    fn a_huge_line_is_skipped_without_holding_it() {
        let task_id = Uuid::new_v4();
        let mut raw = vec![b'x'; LINE_MAX + 10];
        raw.push(b'\n');
        raw.extend(serde_json::to_vec(&event(task_id, "/after")).expect("json"));
        raw.push(b'\n');
        let read = read_events(BufReader::new(std::io::Cursor::new(raw))).expect("read");
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.unreadable, 1);
    }

    #[test]
    fn large_fields_are_capped_when_written() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let call = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("y".repeat(100 * 1024)),
                paths: Vec::new(),
                exit_code: Some(0),
                bytes_returned: 0,
                error: None,
            },
        };
        audit.append(&call).expect("append");
        let files = (0..1500)
            .map(|i| govrun_core::ChangedFile {
                path: format!("f{i}.txt"),
                added: 1,
                removed: 0,
                protected: i == 1400,
            })
            .collect();
        let change = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::ChangeSet { files },
        };
        audit.append(&change).expect("append");
        let events = audit.read_task(task_id).expect("read");
        let EventKind::ToolCall {
            command: Some(c), ..
        } = &events[0].kind
        else {
            panic!("tool call");
        };
        assert!(c.len() < 64 * 1024 + 64);
        assert!(c.ends_with(&format!("[truncated {} bytes]", 100 * 1024 - COMMAND_MAX)));
        let EventKind::ChangeSet { files } = &events[1].kind else {
            panic!("change set");
        };
        assert_eq!(files.len(), FILES_MAX + 1);
        assert_eq!(files[FILES_MAX].path, "[500 more files]");
        assert!(
            files[FILES_MAX].protected,
            "a protected file past the cut is still flagged"
        );
    }

    #[test]
    fn a_started_rows_subject_and_summary_are_capped() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let started = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind: EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "s".repeat(80 * 1024),
                subject: "j".repeat(70 * 1024),
            },
        };
        audit.append(&started).expect("append");
        let events = audit.read_task(task_id).expect("read");
        let EventKind::ToolCallStarted {
            summary, subject, ..
        } = &events[0].kind
        else {
            panic!("started row");
        };
        assert!(summary.ends_with(&format!("[truncated {} bytes]", 80 * 1024 - COMMAND_MAX)));
        assert!(subject.ends_with(&format!("[truncated {} bytes]", 70 * 1024 - COMMAND_MAX)));
    }

    #[cfg(unix)]
    #[test]
    fn append_makes_the_folder_again_when_it_was_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("audit");
        let audit = LocalAudit::open(&path).expect("open");
        fs::remove_dir_all(&path).expect("rm");
        let e = event(Uuid::new_v4(), "/again");
        audit.append(&e).expect("the folder comes back");
        assert_eq!(audit.read_task(e.task_id).expect("read").len(), 1);
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_default_folder_is_opened_at_its_target() {
        let dir = tempdir().expect("tempdir");
        let real = dir.path().join("moved-data");
        fs::create_dir(&real).expect("mkdir");
        let link = dir.path().join("audit");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let audit = LocalAudit::open(&link).expect("a linked default folder opens");
        assert_eq!(audit.dir(), real.canonicalize().expect("canon"));
        let e = event(Uuid::new_v4(), "/linked");
        audit.append(&e).expect("append");
        assert!(real.join(format!("{}.jsonl", e.task_id)).exists());
    }

    #[test]
    fn tail_reads_a_row_longer_than_its_window() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let big = event(task_id, &"z".repeat(2 * 1024 * 1024));
        let ids = [event(task_id, "/a"), big, event(task_id, "/c")];
        for e in &ids {
            audit.append(e).expect("append");
        }
        let path = audit.task_file(task_id);
        let (mut got, mut off) = (Vec::new(), 0);
        for _ in 0..10 {
            let t = tail_task(&path, off).expect("tail");
            got.extend(t.events.iter().map(|e| e.id));
            off = t.offset;
        }
        assert_eq!(got, ids.iter().map(|e| e.id).collect::<Vec<_>>());
    }

    #[test]
    fn tail_skips_a_line_past_the_line_cap_and_counts_it() {
        let dir = tempdir().expect("tempdir");
        let task_id = Uuid::new_v4();
        let path = dir.path().join(format!("{task_id}.jsonl"));
        let mut raw = vec![b'q'; LINE_MAX + 100];
        raw.push(b'\n');
        let after = event(task_id, "/after");
        raw.extend(serde_json::to_vec(&after).expect("json"));
        raw.push(b'\n');
        fs::write(&path, &raw).expect("write");
        let (mut got, mut skipped, mut off) = (Vec::new(), 0, 0);
        for _ in 0..40 {
            let t = tail_task(&path, off).expect("tail");
            got.extend(t.events.iter().map(|e| e.id));
            skipped += t.skipped;
            off = t.offset;
        }
        assert_eq!(got, [after.id]);
        assert_eq!(skipped, 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_explicit_folder_through_a_link_anywhere_is_refused() {
        let dir = tempdir().expect("tempdir");
        let real = dir.path().join("real");
        fs::create_dir(&real).expect("mkdir");
        let link = dir.path().join("via");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let why = LocalAudit::vet_explicit(&link.join("audit")).expect_err("refused");
        assert!(why.contains("link"), "{why}");
        // The same folder named without the link is fine.
        assert_eq!(LocalAudit::vet_explicit(&real.join("audit")), Ok(()));
    }

    #[test]
    fn corrupt_non_final_line_is_skipped_not_an_error() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();

        let e1 = event(task_id, "/one");
        audit.append(&e1).expect("append 1");

        // A corrupt line that is NOT the final line: a well-formed line
        // follows it, so this can't be a torn write and must be an error.
        let path = dir.path().join(format!("{task_id}.jsonl"));
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for corruption");
        writeln!(file, "not json at all").expect("write bad line");

        let e2 = event(task_id, "/two");
        audit.append(&e2).expect("append 3");

        let events = audit.read_task(task_id).expect("read");
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].id, e2.id);
    }

    #[test]
    fn append_recovers_from_a_torn_previous_write() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();

        let e1 = event(task_id, "/one");
        audit.append(&e1).expect("append 1");

        // Simulate a crash mid-append: a partial fragment with no trailing
        // newline appended directly to the file.
        let path = dir.path().join(format!("{task_id}.jsonl"));
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for corruption");
        file.write_all(b"{\"id\":\"not-quite-json")
            .expect("write partial line");
        drop(file);

        let e2 = event(task_id, "/two");
        audit
            .append(&e2)
            .expect("append after a torn write should truncate and recover");

        let events = audit.read_task(task_id).expect("read");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, e1.id);
        assert_eq!(events[1].id, e2.id);

        let contents = fs::read_to_string(&path).expect("read raw contents");
        assert!(!contents.contains("not-quite-json"));
        let chain = audit.verify_task(task_id).expect("verify");
        assert_eq!(chain.state, ChainState::Intact);
        assert_eq!(chain.rows, 2);
    }

    #[test]
    fn append_repairs_a_torn_tail_after_a_large_valid_prefix() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task_id = Uuid::new_v4();
        let path = dir.path().join(format!("{task_id}.jsonl"));

        // A valid prefix larger than the tail window, written directly.
        let long = "x".repeat(16 * 1024);
        let mut prefix = Vec::new();
        let mut ids = Vec::new();
        // Chained the way the writer chains, so the repair is checked
        // against an intact chain.
        let mut prev = chain_anchor(task_id);
        while (prefix.len() as u64) <= TAIL_READ_MAX + 4096 {
            let mut e = event(task_id, &format!("/{}/{long}", ids.len()));
            e.prev = Some(prev);
            ids.push(e.id);
            let row = serde_json::to_vec(&e).expect("serialize");
            prev = govrun_core::fsutil::sha256_hex(&row);
            prefix.extend(row);
            prefix.push(b'\n');
        }
        prefix.extend_from_slice(b"{\"id\":\"torn-tail");
        fs::write(&path, &prefix).expect("write prefix");

        let last = event(task_id, "/last");
        audit.append(&last).expect("append repairs the tail");

        let events = audit.read_task(task_id).expect("read");
        assert_eq!(events.len(), ids.len() + 1);
        for (e, id) in events.iter().zip(&ids) {
            assert_eq!(e.id, *id);
        }
        assert_eq!(events.last().map(|e| e.id), Some(last.id));
        let raw = fs::read(&path).expect("raw");
        assert!(!raw.windows(9).any(|w| w == b"torn-tail"));
        let chain = audit.verify_task(task_id).expect("verify");
        assert_eq!(chain.state, ChainState::Intact);
        assert_eq!(chain.rows, ids.len() + 1);
        assert!(!chain.torn_tail);
    }

    #[cfg(unix)]
    #[test]
    fn dir_and_file_permissions_are_locked_down() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let audit_dir = dir.path().join("audit");
        let audit = LocalAudit::open(&audit_dir).expect("open");
        let task_id = Uuid::new_v4();
        audit.append(&event(task_id, "/one")).expect("append");

        let dir_mode = fs::metadata(&audit_dir)
            .expect("dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);

        let file_path = audit_dir.join(format!("{task_id}.jsonl"));
        let file_mode = fs::metadata(&file_path)
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    /// Child mode of [`two_processes_appending_lose_no_row`]: set in the
    /// environment of the re-executed test binary.
    const CHILD_DIR: &str = "GOVRUN_AUDIT_TEST_CHILD_DIR";
    const CHILD_TASK: &str = "GOVRUN_AUDIT_TEST_CHILD_TASK";
    const CHILD_ROWS: usize = 200;

    #[test]
    fn two_processes_appending_lose_no_row() {
        if let (Ok(dir), Ok(task)) = (std::env::var(CHILD_DIR), std::env::var(CHILD_TASK)) {
            let audit = LocalAudit::existing(dir);
            let task = Uuid::parse_str(&task).expect("task id");
            for i in 0..CHILD_ROWS {
                audit
                    .append(&event(task, &format!("/row/{}/{i}", std::process::id())))
                    .expect("append");
            }
            return;
        }
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path().join("audit")).expect("open");
        let task = Uuid::new_v4();
        let exe = std::env::current_exe().expect("exe");
        let spawn = || {
            std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "tests::two_processes_appending_lose_no_row",
                    "--test-threads=1",
                ])
                .env(CHILD_DIR, audit.dir())
                .env(CHILD_TASK, task.to_string())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("spawn child")
        };
        let (mut a, mut b) = (spawn(), spawn());
        assert!(a.wait().expect("wait a").success());
        assert!(b.wait().expect("wait b").success());

        let text = fs::read_to_string(audit.task_file(task)).expect("read");
        assert!(text.ends_with('\n'), "the file ends on a whole row");
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), 2 * CHILD_ROWS);
        for row in &rows {
            serde_json::from_str::<serde_json::Value>(row).expect("every row is whole JSON");
        }
        assert_eq!(audit.read_task(task).expect("events").len(), 2 * CHILD_ROWS);
        let chain = audit.verify_task(task).expect("verify");
        assert_eq!(chain.state, ChainState::Intact);
        assert_eq!(chain.rows, 2 * CHILD_ROWS);
        // The lock file stays, and the folder still passes the vetting a
        // user-named audit folder gets.
        assert!(lock_path(&audit.task_file(task)).is_file());
        LocalAudit::vet_explicit(audit.dir()).expect("vetted");
        assert_eq!(audit.list_tasks().expect("list"), vec![task]);
    }

    const CHILD_LOCK: &str = "GOVRUN_AUDIT_TEST_CHILD_LOCK";

    #[test]
    fn a_lock_left_behind_by_a_dead_process_does_not_block() {
        if let Ok(lock) = std::env::var(CHILD_LOCK) {
            // Take the lock and exit without unlocking.
            let held = lock_task(Path::new(&lock)).expect("child lock");
            std::mem::forget(held);
            std::process::exit(0);
        }
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path().join("audit")).expect("open");
        let task = Uuid::new_v4();
        let status = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "tests::a_lock_left_behind_by_a_dead_process_does_not_block",
            ])
            .env(CHILD_LOCK, lock_path(&audit.task_file(task)))
            .stdout(std::process::Stdio::null())
            .status()
            .expect("child");
        assert!(status.success());
        let began = std::time::Instant::now();
        audit.append(&event(task, "/x")).expect("append");
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(audit.read_task(task).expect("events").len(), 1);
    }

    #[test]
    fn a_held_lock_blocks_a_second_appender() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path().join("audit")).expect("open");
        let task = Uuid::new_v4();
        audit.append(&event(task, "/first")).expect("first");
        let held = lock_task(&lock_path(&audit.task_file(task))).expect("hold");
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (audit, done) = (LocalAudit::existing(audit.dir()), done.clone());
            std::thread::spawn(move || {
                // A second handle in this process: the OS lock is per open
                // file, so it waits like another process would.
                audit.append(&event(task, "/second")).expect("second");
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
        while std::time::Instant::now() < until {
            assert!(
                !done.load(std::sync::atomic::Ordering::SeqCst),
                "not blocked"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(held);
        writer.join().expect("writer");
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(audit.read_task(task).expect("events").len(), 2);
    }

    #[test]
    fn a_lock_file_is_not_a_task() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path().join("audit")).expect("open");
        let task = Uuid::new_v4();
        audit.append(&event(task, "/x")).expect("append");
        assert!(lock_path(&audit.task_file(task)).is_file());
        assert_eq!(audit.list_tasks().expect("list"), vec![task]);
    }

    #[test]
    fn the_write_check_passes_and_leaves_nothing_behind() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path().join("audit")).expect("open");
        audit.check_writable().expect("writable");
        assert_eq!(fs::read_dir(audit.dir()).expect("list").count(), 0);
    }

    #[test]
    fn the_write_check_fails_when_the_folder_is_a_file() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("audit");
        let audit = LocalAudit::open(&path).expect("open");
        fs::remove_dir(&path).expect("rmdir");
        fs::write(&path, "not a directory\n").expect("write");
        let err = audit.check_writable().unwrap_err();
        assert_eq!(err.to_string(), "not a folder");
        // Opening it fails too: the caller names the path either way.
        assert!(LocalAudit::open(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_write_check_fails_on_a_read_only_folder() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path().join("audit")).expect("open");
        fs::set_permissions(audit.dir(), fs::Permissions::from_mode(0o500)).expect("chmod");
        // Root writes anywhere; the check is about the folder's mode.
        let root = fs::write(audit.dir().join("x"), "").is_ok();
        let res = audit.check_writable();
        fs::set_permissions(audit.dir(), fs::Permissions::from_mode(0o700)).expect("chmod");
        if !root {
            assert!(res.is_err());
        }
    }

    #[test]
    fn an_explicit_folder_is_vetted_before_it_is_opened() {
        let dir = tempdir().expect("tempdir");
        // Absent: fine, it will be created.
        let path = dir.path().join("audit");
        assert_eq!(LocalAudit::vet_explicit(&path), Ok(()));
        // An audit folder with audit files: fine.
        let audit = LocalAudit::open(&path).expect("open");
        audit
            .append(&event(Uuid::new_v4(), "/one"))
            .expect("append");
        fs::write(path.join(EXIT_LOG), "").expect("log");
        assert_eq!(LocalAudit::vet_explicit(&path), Ok(()));
        // Something else in it: refused, and nothing is changed.
        fs::write(path.join("notes.txt"), "x").expect("write");
        assert_eq!(
            LocalAudit::vet_explicit(&path),
            Err("holds notes.txt, not an audit file".to_string())
        );
        fs::remove_file(path.join("notes.txt")).expect("rm");
        // A file where the folder should be.
        let file = dir.path().join("file");
        fs::write(&file, "x").expect("write");
        assert_eq!(
            LocalAudit::vet_explicit(&file),
            Err("not a folder".to_string())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
            assert_eq!(
                LocalAudit::vet_explicit(&path),
                Err("not owner-only (mode 755)".to_string())
            );
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "vetting never chmods");
        }
    }

    // ---- the hash chain ----

    /// The rows of a task file, each without its newline.
    fn raw_rows(audit: &LocalAudit, task: Uuid) -> Vec<Vec<u8>> {
        let raw = fs::read(audit.task_file(task)).expect("raw");
        raw.split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    }

    fn write_rows(audit: &LocalAudit, task: Uuid, rows: &[Vec<u8>]) {
        let mut out = Vec::new();
        for r in rows {
            out.extend_from_slice(r);
            out.push(b'\n');
        }
        fs::write(audit.task_file(task), out).expect("write rows");
    }

    fn five_rows() -> (tempfile::TempDir, LocalAudit, Uuid) {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task = Uuid::new_v4();
        for i in 0..5 {
            audit
                .append(&event(task, &format!("/row/{i}")))
                .expect("append");
        }
        (dir, audit, task)
    }

    fn broken(row: usize, why: &str) -> ChainState {
        ChainState::Broken {
            row,
            why: why.to_string(),
        }
    }

    #[test]
    fn appended_rows_form_an_intact_chain_anchored_to_the_task() {
        let (_d, audit, task) = five_rows();
        let rows = raw_rows(&audit, task);
        let first: Event = serde_json::from_slice(&rows[0]).expect("row 1");
        assert_eq!(first.prev.as_deref(), Some(chain_anchor(task).as_str()));
        let second: Event = serde_json::from_slice(&rows[1]).expect("row 2");
        assert_eq!(
            second.prev.as_deref(),
            Some(govrun_core::fsutil::sha256_hex(&rows[0]).as_str())
        );
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, ChainState::Intact);
        assert_eq!(r.rows, 5);
        assert!(!r.torn_tail);
        assert_eq!(
            r.head.as_deref(),
            Some(govrun_core::fsutil::sha256_hex(&rows[4]).as_str())
        );
        // Readers other than the verifier see the same events as before.
        assert_eq!(audit.read_task(task).expect("read").len(), 5);
    }

    #[test]
    fn an_edited_row_breaks_the_chain_at_the_next_row() {
        let (_d, audit, task) = five_rows();
        let mut rows = raw_rows(&audit, task);
        let at = rows[2].windows(5).position(|w| w == b"/row/").expect("cwd") + 5;
        rows[2][at] = b'9';
        write_rows(&audit, task, &rows);
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, broken(4, "prev does not match row 3"));
        assert_eq!(r.rows, 5);
    }

    #[test]
    fn a_removed_row_breaks_the_chain_where_it_was() {
        let (_d, audit, task) = five_rows();
        let mut rows = raw_rows(&audit, task);
        rows.remove(2);
        write_rows(&audit, task, &rows);
        let r = audit.verify_task(task).expect("verify");
        assert!(
            matches!(r.state, ChainState::Broken { row: 3, .. }),
            "{:?}",
            r.state
        );
        // Removing the first row breaks the anchor.
        let (_d2, audit2, task2) = five_rows();
        let mut rows = raw_rows(&audit2, task2);
        rows.remove(0);
        write_rows(&audit2, task2, &rows);
        let r = audit2.verify_task(task2).expect("verify");
        assert_eq!(r.state, broken(1, "anchor does not match the task id"));
    }

    #[test]
    fn a_row_with_a_wrong_or_no_prev_breaks_the_chain() {
        let (_d, audit, task) = five_rows();
        let mut rows = raw_rows(&audit, task);
        let mut forged = event(task, "/forged");
        forged.prev = Some("0".repeat(64));
        rows.push(serde_json::to_vec(&forged).expect("json"));
        write_rows(&audit, task, &rows);
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, broken(6, "prev does not match row 5"));

        let (_d2, audit2, task2) = five_rows();
        let mut rows = raw_rows(&audit2, task2);
        rows.push(serde_json::to_vec(&event(task2, "/bare")).expect("json"));
        write_rows(&audit2, task2, &rows);
        let r = audit2.verify_task(task2).expect("verify");
        assert_eq!(r.state, broken(6, "missing prev"));
    }

    #[test]
    fn an_unreadable_row_breaks_the_chain_and_a_newer_kind_does_not() {
        let (_d, audit, task) = five_rows();
        let mut rows = raw_rows(&audit, task);
        rows.insert(2, b"not an event".to_vec());
        write_rows(&audit, task, &rows);
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, broken(3, "unreadable row"));
        assert_eq!(r.rows, 6);

        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task = Uuid::new_v4();
        audit.append(&event(task, "/one")).expect("append");
        let mut rows = raw_rows(&audit, task);
        let mut newer = event(task, "/newer");
        newer.prev = Some(govrun_core::fsutil::sha256_hex(&rows[0]));
        rows.push(line_of_type(&newer, "from_the_future").into_bytes());
        write_rows(&audit, task, &rows);
        audit.append(&event(task, "/three")).expect("append");
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, ChainState::Intact);
        assert_eq!(r.rows, 3);
    }

    #[test]
    fn a_file_without_any_prev_is_unchained() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        let task = Uuid::new_v4();
        let rows: Vec<Vec<u8>> = (0..3)
            .map(|i| serde_json::to_vec(&event(task, &format!("/old/{i}"))).expect("json"))
            .collect();
        write_rows(&audit, task, &rows);
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, ChainState::Unchained);
        assert_eq!(r.rows, 3);
        assert_eq!(
            r.head.as_deref(),
            Some(govrun_core::fsutil::sha256_hex(&rows[2]).as_str())
        );
        // A newer GovRun appending to it chains onward from the last row,
        // but the rows before it were never chained: still not intact.
        audit.append(&event(task, "/new")).expect("append");
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, ChainState::Unchained);
        assert_eq!(r.rows, 4);
    }

    #[test]
    fn a_file_moved_under_another_task_breaks_at_the_anchor() {
        let (_d, audit, task) = five_rows();
        let other = Uuid::new_v4();
        fs::copy(audit.task_file(task), audit.task_file(other)).expect("copy");
        let r = audit.verify_task(other).expect("verify");
        assert_eq!(r.state, broken(1, "anchor does not match the task id"));
    }

    #[test]
    fn a_torn_trailing_fragment_is_reported_not_a_break() {
        let (_d, audit, task) = five_rows();
        let mut f = OpenOptions::new()
            .append(true)
            .open(audit.task_file(task))
            .expect("open");
        f.write_all(b"{\"id\":\"torn").expect("torn");
        drop(f);
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, ChainState::Intact);
        assert_eq!(r.rows, 5);
        assert!(r.torn_tail);
    }

    #[test]
    fn verifying_a_missing_task_is_a_not_found_error() {
        let dir = tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("open");
        match audit.verify_task(Uuid::new_v4()) {
            Err(Error::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_chain_lines_name_the_state() {
        let head = Some("ab".repeat(32));
        let r = |state| ChainReport {
            rows: 5,
            state,
            head: head.clone(),
            torn_tail: false,
            noted_row: None,
        };
        let full = "ab".repeat(32);
        let half = "ab".repeat(16);
        assert_eq!(
            r(ChainState::Intact).status(),
            format!("intact · head {full}")
        );
        assert_eq!(
            r(ChainState::Unchained).status(),
            "unchained (written before the audit chain)"
        );
        assert_eq!(
            r(broken(4, "prev does not match row 3")).status(),
            "broken at row 4: prev does not match row 3"
        );
        assert_eq!(
            r(ChainState::Intact).chain_line(HEAD_RECEIPT),
            format!("audit chain · intact · head {half}")
        );
        assert_eq!(
            r(ChainState::Intact).chain_line(HEAD_FULL),
            format!("audit chain · intact · head {full}")
        );
        assert_eq!(
            r(broken(4, "missing prev")).chain_line(HEAD_RECEIPT),
            "audit chain · broken at row 4"
        );
        assert_eq!(
            r(ChainState::Unchained).chain_line(HEAD_RECEIPT),
            "audit chain · unchained"
        );
    }

    #[test]
    fn a_noted_head_names_its_row_after_the_task_grew() {
        let (_d, audit, task) = five_rows();
        let rows = raw_rows(&audit, task);
        let noted = govrun_core::fsutil::sha256_hex(&rows[2]);
        audit.append(&event(task, "/later")).expect("append");
        let r = audit
            .verify_task_noted(task, Some(&noted[..HEAD_RECEIPT]))
            .expect("verify");
        assert_eq!(r.state, ChainState::Intact);
        assert_eq!(r.noted_row, Some(3));
        let r = audit
            .verify_task_noted(task, Some(&"0".repeat(64)))
            .expect("verify");
        assert_eq!(r.noted_row, None);
        assert_eq!(parse_noted_head(&noted.to_uppercase()), Ok(noted.clone()));
        assert!(parse_noted_head(&noted[..31]).is_err());
        assert!(parse_noted_head(&"g".repeat(40)).is_err());
        assert!(parse_noted_head(&"a".repeat(65)).is_err());
    }

    #[test]
    fn the_last_row_is_found_with_a_small_first_read_and_capped() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("rows");
        // Short rows after a long one: found in the first window.
        let mut raw = vec![b'y'; 3 * TAIL_FIRST_WINDOW as usize];
        raw.extend_from_slice(b"\nshort\n");
        fs::write(&path, &raw).expect("write");
        let mut f = fs::File::open(&path).expect("open");
        let len = raw.len() as u64;
        assert_eq!(last_row(&mut f, len).expect("row"), Some(b"short".to_vec()));
        // A row longer than every window is still found whole up to the cap.
        let mut raw = b"first\n".to_vec();
        raw.extend(vec![b'z'; LINE_MAX + 100]);
        raw.push(b'\n');
        fs::write(&path, &raw).expect("write");
        let mut f = fs::File::open(&path).expect("open");
        let row = last_row(&mut f, raw.len() as u64)
            .expect("row")
            .expect("some");
        assert_eq!(row.len(), LINE_MAX + 1, "read at most LINE_MAX + 1 bytes");
        assert_eq!(
            last_line_start(&mut f, raw.len() as u64 - 1).expect("start"),
            6
        );
    }

    #[test]
    fn a_planted_overlong_row_breaks_the_chain_and_appends_still_land() {
        let (_d, audit, task) = five_rows();
        let mut f = OpenOptions::new()
            .append(true)
            .open(audit.task_file(task))
            .expect("open");
        let mut big = vec![b'x'; LINE_MAX + 10];
        big.push(b'\n');
        f.write_all(&big).expect("plant");
        drop(f);
        audit.append(&event(task, "/after")).expect("append lands");
        let r = audit.verify_task(task).expect("verify");
        assert_eq!(r.state, broken(6, "unreadable row"));
        assert_eq!(r.rows, 7);
        assert_eq!(audit.read_task(task).expect("read").len(), 6);
    }
}
