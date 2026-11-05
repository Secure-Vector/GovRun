//! The session log: `.govrun/sessions/<session_id>.jsonl`, append-only, one
//! JSON object per line. Tool results are never logged, only one-line
//! summaries; write and edit inputs are logged as path and byte count (the
//! content is on disk and in the spill), other inputs as the model wrote
//! them.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use govrun_context::{EntryKind, Layer, Ledger, SpillHandle, SpillStore, StructuredSummary};
use govrun_provider::{Block, Cost, Effort, Usage, valid_tool_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use govrun_sense::{IssueLedger, IssueRecord};

use crate::StopCause;
use crate::render::canonical;

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SessionLine {
    Start {
        model: String,
        window: u32,
        cwd: String,
        ts: String,
        /// The reasoning effort from this line on; absent when unset and
        /// in older logs. A `/effort` change writes a new model line.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
        /// Set when `/effort off` cleared a level, so a resume keeps it off
        /// instead of falling back to the configured level. Absent (false)
        /// in older logs and whenever a level is set.
        #[serde(default, skip_serializing_if = "is_false")]
        effort_off: bool,
        /// Who serves the model (`anthropic`, `bedrock`, `ollama`,
        /// `openai`, or a catalog vendor such as `deepseek`), so a resume
        /// starts on the same provider. Absent in older logs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    User {
        turn: u32,
        text: String,
    },
    Assistant {
        turn: u32,
        blocks: Vec<Block>,
    },
    Tool {
        turn: u32,
        call_id: String,
        tool: String,
        /// The input as written, except for write and edit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Value>,
        /// Write and edit: `<path> (N bytes)`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_summary: Option<String>,
        summary: String,
        verdict: String,
        bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spill: Option<SpillHandle>,
        /// Our estimate of the result as it entered the ledger (after cap
        /// and spill, scaled by the calibration factor). Absent in older
        /// logs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_in: Option<u32>,
        /// Our estimate of the call's input. Absent in older logs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_out: Option<u32>,
    },
    /// A corrective note the loop gave the model.
    Note {
        turn: u32,
        text: String,
    },
    Compaction {
        turn: u32,
        report: Value,
        /// The summary after the compaction, so a resume restores it
        /// instead of replaying the folded turns.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<StructuredSummary>,
        /// The fold's cutoff turn, so a resume folds the same entries.
        /// Absent in older logs (the recent-turns cutoff then).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff: Option<u32>,
        /// The fold kept the first user message verbatim. Absent (false)
        /// in older logs.
        #[serde(default, skip_serializing_if = "is_false")]
        keep_first: bool,
    },
    /// The priced cost of one model call in micro-dollars, written when it
    /// is charged, so a resume after a crash still counts the spend of a
    /// turn that never reached its end line. Absent in older logs.
    Spend {
        turn: u32,
        micro_usd: u64,
    },
    /// An issue ledger change: a sensor rule's count for one file and the
    /// rule's fires, promotion and pause.
    Issue {
        turn: u32,
        issue: IssueRecord,
    },
    /// The estimate ratio after a model call (provider count over ours),
    /// so a resumed session starts from it.
    Calibration {
        turn: u32,
        ratio: f64,
    },
    /// A context strategy the harness applied (select, write, compress,
    /// isolate): its transcript line and the tokens it saved. Read by
    /// `/learn` to tune the thresholds per repository.
    Strategy {
        turn: u32,
        strategy: String,
        line: String,
        saved: u64,
    },
    /// One sensor run after an edit: its findings, whether it failed to
    /// run or to be read (`not-run`, `unparsed`, a timeout), its duration
    /// and the rules it reported. `doctor` and `/gc` read these.
    Sensor {
        turn: u32,
        sensor: String,
        findings: u32,
        failed: bool,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<String>,
    },
    End {
        turn: u32,
        stop: StopCause,
        usage: Usage,
        cost: Cost,
    },
    /// `/rewind`: the conversation went back to before turn `to_turn`. A
    /// replay drops every entry of that turn and later that came before
    /// this line; the lines after it (turn `to_turn` again) stay. The log
    /// itself is never rewritten.
    Rewind {
        to_turn: u32,
        ts: String,
    },
}

/// Tools whose content input is not logged.
pub fn content_tool(tool: &str) -> bool {
    matches!(tool, "write" | "edit" | "patch")
}

/// A patch input as it may be logged: its paths and byte count.
fn patch_logged(input: &Value) -> (Vec<String>, usize) {
    let edits = input.get("edits").and_then(Value::as_array);
    let paths = edits
        .map(|a| {
            a.iter()
                .filter_map(|e| e.get("path").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let bytes = edits.map_or(0, |a| {
        a.iter()
            .flat_map(|e| ["new", "content"].map(|k| e.get(k).and_then(Value::as_str)))
            .flatten()
            .map(str::len)
            .sum()
    });
    (paths, bytes)
}

/// `<path> (N bytes)` for a write or edit input.
pub fn content_input_summary(tool: &str, input: &Value) -> String {
    if tool == "patch" {
        let (paths, bytes) = patch_logged(input);
        return format!("patch {} ({bytes} bytes)", paths.join(", "));
    }
    let path = input.get("path").and_then(Value::as_str).unwrap_or("?");
    let field = if tool == "write" { "content" } else { "new" };
    let bytes = input.get(field).and_then(Value::as_str).map_or(0, str::len);
    format!("{path} ({bytes} bytes)")
}

/// The input as it may be logged: write and edit keep the path and the
/// byte count only.
pub fn loggable_input(tool: &str, input: &Value) -> Value {
    if !content_tool(tool) {
        return input.clone();
    }
    if tool == "patch" {
        let (paths, bytes) = patch_logged(input);
        return json!({ "paths": paths, "bytes": bytes });
    }
    let path = input.get("path").cloned().unwrap_or(Value::Null);
    let field = if tool == "write" { "content" } else { "new" };
    let bytes = input.get(field).and_then(Value::as_str).map_or(0, str::len);
    json!({ "path": path, "bytes": bytes })
}

/// The assistant blocks as they may be logged.
pub fn loggable_blocks(blocks: &[Block]) -> Vec<Block> {
    blocks
        .iter()
        .map(|b| match b {
            Block::ToolUse { id, name, input } => Block::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: loggable_input(name, input),
            },
            other => other.clone(),
        })
        .collect()
}

/// The open log file. Clones share the file.
#[derive(Debug, Clone)]
pub struct SessionLog {
    path: PathBuf,
    file: Arc<Mutex<File>>,
    /// The writer's hold on the log ([`SessionLog::open_exclusive`]).
    lock: Option<Arc<SessionLock>>,
}

/// One writer per session log: an exclusive OS lock on the sibling
/// `<log>.lock` file, held while any [`SessionLog`] of this process has
/// the log open for its session, and released by the OS if the process
/// dies. A second writer is refused, in another process or in this one;
/// only [`SessionLog::open_shared`] (a rebuild of the live session, or a
/// note appended to it) shares the hold this process already has.
///
/// The lock file names its holder (see [`Holder`]). The OS lock alone
/// decides who holds the session: a held lock is never taken. When the
/// lock is free but names a holder that is gone (its pid dead, or reused
/// by a process that started later, on this host), that holder ended
/// without letting go: [`SessionLog::take_reclaimed`] names its pid, for
/// the audit's `lock reclaimed · holder <pid> gone`. The file goes when
/// the hold ends.
#[derive(Debug)]
pub struct SessionLock {
    held: govrun_audit::FileLock,
    path: PathBuf,
    /// The gone holder's pid (0: none), taken once by the first reader.
    reclaimed: std::sync::atomic::AtomicU32,
}

impl SessionLock {
    /// Removes the lock file while it is still held (unix: only when the
    /// path is still this lock's file), so no later opener finds it.
    fn remove_file(&self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ours = self.held.file().metadata().ok().map(|m| (m.dev(), m.ino()));
            let there = fs::symlink_metadata(&self.path)
                .ok()
                .map(|m| (m.dev(), m.ino()));
            if ours.is_none() || ours != there {
                return;
            }
        }
        // Windows: the held handle lets the file be deleted; the name goes
        // once the handle closes.
        #[cfg(not(unix))]
        let _ = self.held.file();
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        self.remove_file();
    }
}

/// Who holds a session lock: its pid, when that process started, as
/// [`process_start`] reads it (0 where it cannot be read), and the host
/// it runs on. Written after the lock file's first byte, the byte the
/// lock covers on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    pub start: u64,
    /// The holder's host name (empty: unknown, read as this host).
    pub host: String,
}

impl Holder {
    /// This process.
    pub fn me() -> Holder {
        let pid = std::process::id();
        Holder {
            pid,
            start: process_start(pid).unwrap_or(0),
            host: host_name(),
        }
    }

    fn text(&self) -> String {
        format!("\n{} {} {}\n", self.pid, self.start, self.host)
    }

    /// The holder a lock file's text names; `None` when it names none.
    pub fn parse(text: &str) -> Option<Holder> {
        let mut it = text.get(1..)?.split_whitespace();
        let pid = it.next()?.parse().ok()?;
        let start = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let host = it.next().unwrap_or_default().to_string();
        Some(Holder { pid, start, host })
    }

    /// True when the holder no longer runs: its pid is dead, or now
    /// belongs to a process that started at another time (the pid was
    /// reused, by anything but the holder). A holder on another host (a
    /// shared folder) is never read as gone: its pid means nothing here.
    pub fn gone(&self) -> bool {
        if !self.host.is_empty() && self.host != host_name() {
            return false;
        }
        if !process_alive(self.pid) {
            return true;
        }
        self.start != 0 && process_start(self.pid).is_some_and(|now| now != self.start)
    }
}

/// This machine's host name, without whitespace; empty when unknown.
pub fn host_name() -> String {
    #[cfg(unix)]
    let name = {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most `buf.len()` bytes into it.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            String::from_utf8_lossy(&buf[..end]).into_owned()
        } else {
            String::new()
        }
    };
    #[cfg(not(unix))]
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    name.split_whitespace().collect::<Vec<_>>().join("_")
}

/// The holder the lock file at `path` names, read past its first byte.
fn read_holder(path: &Path) -> Option<Holder> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = opts.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    // The first byte is skipped: on Windows it is the locked range.
    file.seek(SeekFrom::Start(1)).ok()?;
    let mut text = String::new();
    file.take(128).read_to_string(&mut text).ok()?;
    Holder::parse(&format!("\n{text}"))
}

/// Names `who` as the holder in the lock file `held` locks.
fn write_holder(held: &govrun_audit::FileLock, who: &Holder) -> io::Result<()> {
    let mut f = held.file();
    f.set_len(0)?;
    f.seek(SeekFrom::Start(0))?;
    f.write_all(who.text().as_bytes())?;
    f.flush()
}

/// True while process `pid` exists (a zombie counts). Unknown platforms
/// say yes: the lock is then never taken from a holder that may run.
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(p) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if p <= 0 {
            return false;
        }
        // SAFETY: kill(2) with signal 0 only checks the pid; nothing is
        // sent.
        let rc = unsafe { libc::kill(p, 0) };
        rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// When process `pid` started, in a unit fixed per platform (macOS:
/// microseconds since the epoch; Linux: clock ticks since boot); `None`
/// where it cannot be read.
pub fn process_start(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let p = libc::c_int::try_from(pid).ok()?;
        // SAFETY: a zeroed proc_bsdinfo is a valid out-buffer; the call
        // writes at most its size.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: the buffer and its size match; no other memory is
        // touched.
        let n = unsafe {
            libc::proc_pidinfo(
                p,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        (n == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name may hold spaces: the fields start after its `)`.
        let rest = stat.rsplit_once(')')?.1;
        rest.split_whitespace().nth(19)?.parse().ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// How long an open waits for this process's own last holder to let go
/// before it reads the lock as another process's.
const LOCK_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

type HeldTable = Mutex<std::collections::HashMap<PathBuf, std::sync::Weak<SessionLock>>>;

/// The session locks this process holds, by log path.
static HELD: std::sync::OnceLock<HeldTable> = std::sync::OnceLock::new();

/// Removes the lock file of every session this process holds: the
/// process is about to end (a hang-up or a TERM that the session could
/// not end cleanly in time). The OS releases the locks themselves. Never
/// waits: a table held elsewhere is skipped.
pub fn release_held_locks() {
    let Some(held) = HELD.get() else {
        return;
    };
    let Ok(map) = held.try_lock() else {
        return;
    };
    for l in map.values().filter_map(std::sync::Weak::upgrade) {
        l.remove_file();
    }
}

fn lock_session(path: &Path, share: bool) -> io::Result<Arc<SessionLock>> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    let lock_path = PathBuf::from(name);
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let held = HELD.get_or_init(Default::default);
    let id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let me = Holder::me();
    let began = std::time::Instant::now();
    loop {
        {
            let mut map = held
                .lock()
                .map_err(|_| io::Error::other("session lock table poisoned"))?;
            if let Some(l) = map.get(&key).and_then(std::sync::Weak::upgrade) {
                if share {
                    return Ok(l);
                }
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("session {id} is already open in this govrun"),
                ));
            }
            if let Some(f) = govrun_audit::try_lock_file(&lock_path)? {
                // A lock file another opener removed after this one opened
                // it locks nothing: taken again on the file now there.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let ours = f.file().metadata()?;
                    let there = fs::symlink_metadata(&lock_path).ok();
                    if there.is_none_or(|m| (m.dev(), m.ino()) != (ours.dev(), ours.ino())) {
                        drop(f);
                        continue;
                    }
                }
                // A holder named in a free lock ended without letting go
                // (killed, or its machine stopped): said once, as a reclaim.
                let reclaimed = read_holder(&lock_path)
                    .filter(|prev| prev.pid != me.pid && prev.gone())
                    .map(|prev| prev.pid);
                write_holder(&f, &me)?;
                let l = Arc::new(SessionLock {
                    held: f,
                    path: lock_path.clone(),
                    reclaimed: reclaimed.unwrap_or(0).into(),
                });
                map.retain(|_, w| w.strong_count() > 0);
                map.insert(key.clone(), Arc::downgrade(&l));
                return Ok(l);
            }
        }
        // This process's last holder may be dropping it right now;
        // otherwise another process has the session open.
        // A held lock is never taken: the OS lock is per open file and
        // never inherited by a child, so it is held by a live process.
        if began.elapsed() > LOCK_SETTLE {
            let named = read_holder(&lock_path)
                .map(|h| format!(" (pid {})", h.pid))
                .unwrap_or_default();
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("session {id} is already open in another govrun{named}"),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

impl SessionLog {
    /// Opens (or creates) the log for appending. A torn last line (a crash
    /// mid-write) is closed with a newline first, so the next line starts
    /// clean and every complete line stays readable.
    pub fn open(path: &Path) -> io::Result<SessionLog> {
        if let Some(dir) = path.parent() {
            // The sessions folder is created owner-only (0700 on unix).
            let mut b = fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                b.mode(0o700);
            }
            b.create(dir)?;
        }
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).append(true);
        // The last component must not be a link: refused at open time, so
        // a link planted after the caller's own check still fails.
        // A new log is created owner-only (0600), like the audit log: it
        // holds the conversation.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_OPEN_REPARSE_POINT: open the link itself, not its
            // target, so the check below sees it.
            opts.custom_flags(0x0020_0000);
        }
        let mut file = opts.open(path)?;
        // A log left group- or world-readable by an older build is
        // tightened to 0600 when it is opened again.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = file.metadata()?.permissions().mode();
            if mode & 0o077 != 0 && file.metadata()?.is_file() {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other(format!(
                    "session log {} is a link; refusing it",
                    path.display()
                )));
            }
        }
        let len = file.metadata()?.len();
        if len > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::Start(len - 1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        Ok(SessionLog {
            path: path.to_path_buf(),
            file: Arc::new(Mutex::new(file)),
            lock: None,
        })
    }

    /// [`SessionLog::open`] for the session's own writer: refused with
    /// "session X is already open in another govrun" while another process
    /// holds the log ([`SessionLock`]); the hold lasts as long as this log
    /// or a clone of it.
    pub fn open_exclusive(path: &Path) -> io::Result<SessionLog> {
        let mut log = Self::open(path)?;
        log.lock = Some(lock_session(path, false)?);
        Ok(log)
    }

    /// [`SessionLog::open_exclusive`] that shares the hold when this
    /// process already has the log open: for the native rebuild of the
    /// live session (`/mode`, which resumes it while the old agent still
    /// holds it) and a note appended to a live session (`/learn`). Another
    /// process holding it is still refused.
    pub fn open_shared(path: &Path) -> io::Result<SessionLog> {
        let mut log = Self::open(path)?;
        log.lock = Some(lock_session(path, true)?);
        Ok(log)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The pid of a gone holder this log's lock was taken from, if it
    /// was (see [`SessionLock`]): said once, to the first caller, so a
    /// rebuild that shares the hold does not say it again.
    pub fn take_reclaimed(&self) -> Option<u32> {
        let l = self.lock.as_ref()?;
        let pid = l.reclaimed.swap(0, std::sync::atomic::Ordering::AcqRel);
        (pid != 0).then_some(pid)
    }

    /// Appends one line, on the calling thread.
    pub fn append(&self, line: &SessionLine) -> io::Result<()> {
        let mut text = serde_json::to_string(line).map_err(io::Error::other)?;
        text.push('\n');
        let mut f = self
            .file
            .lock()
            .map_err(|_| io::Error::other("session log lock poisoned"))?;
        f.write_all(text.as_bytes())?;
        f.flush()
    }

    /// Appends one line off the async runtime's thread.
    pub async fn append_async(&self, line: SessionLine) -> io::Result<()> {
        let log = self.clone();
        tokio::task::spawn_blocking(move || log.append(&line))
            .await
            .map_err(io::Error::other)?
    }

    /// Every well-formed line of a log; torn lines are skipped. Every
    /// session-log read in the crate goes through here: the path must be a
    /// regular file and not a link (a planted link to `/dev/zero` or a FIFO
    /// is refused, without blocking), and the read is capped at
    /// [`READ_MAX_BYTES`] in total and [`LINE_MAX_BYTES`] per line.
    pub fn read(path: &Path) -> io::Result<Vec<SessionLine>> {
        read_capped(path, READ_MAX_BYTES, LINE_MAX_BYTES)
    }

    /// This log's lines so far.
    pub fn lines(&self) -> io::Result<Vec<SessionLine>> {
        Self::read(&self.path)
    }
}

/// The most a session-log read takes in total: 64 MiB.
pub const READ_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The longest line a session-log read accepts: 1 MiB.
pub const LINE_MAX_BYTES: usize = 1024 * 1024;

fn mib(n: u64) -> String {
    if n >= 1024 * 1024 && n % (1024 * 1024) == 0 {
        format!("{} MiB", n / (1024 * 1024))
    } else {
        format!("{n} bytes")
    }
}

/// Opens a session log for reading: the last component must not be a
/// link, and the handle must be a regular file.
fn open_for_read(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK: opening a FIFO for reading would otherwise wait for
        // a writer. It changes nothing for a regular file.
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open the link itself.
        opts.custom_flags(0x0020_0000);
    }
    let opened = opts.open(path);
    #[cfg(unix)]
    let opened = opened.map_err(|e| {
        if e.raw_os_error() == Some(libc::ELOOP) {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("session log {} is a link; refusing it", path.display()),
            )
        } else {
            e
        }
    });
    let file = opened?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("session log {} is a link; refusing it", path.display()),
            ));
        }
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "session log {} is not a regular file; refusing it",
                path.display()
            ),
        ));
    }
    Ok(file)
}

/// [`SessionLog::read`] with explicit caps.
fn read_capped(path: &Path, max_total: u64, max_line: usize) -> io::Result<Vec<SessionLine>> {
    let file = open_for_read(path)?;
    let too_big = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "session log {} exceeds the {} read cap",
                path.display(),
                mib(max_total)
            ),
        )
    };
    if file.metadata()?.len() > max_total {
        return Err(too_big());
    }
    // The size check above is advisory (the file may grow); the take()
    // is the real bound.
    let mut reader = BufReader::new(file.take(max_total.saturating_add(1)));
    let mut out = Vec::new();
    let mut total: u64 = 0;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // One byte past the cap plus the newline tells an over-long line
        // from one exactly at the cap.
        let n = (&mut reader)
            .take(max_line as u64 + 2)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > max_total {
            return Err(too_big());
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
        }
        if buf.len() > max_line {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "session log {} has a line over the {} line cap",
                    path.display(),
                    mib(max_line as u64)
                ),
            ));
        }
        let line =
            std::str::from_utf8(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if let Ok(l) = serde_json::from_str::<SessionLine>(line) {
            out.push(l);
        }
    }
    Ok(out)
}

/// What a replay restored besides the ledger.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Replayed {
    /// Turns started in the log.
    pub turns: u32,
    /// Session spend in micro-dollars.
    pub cost: u64,
}

/// The session-log line of an applied compaction plan: the result and its
/// note, and, only when the plan folded, the summary with the fold's
/// cutoff, so a resume folds the same entries into the same summary. A
/// plan that only demoted or spilled carries no summary, and a resume
/// restores nothing from it.
pub fn compaction_line(
    turn: u32,
    r: &govrun_context::CompactResult,
    auto: bool,
    summary: Option<&StructuredSummary>,
) -> SessionLine {
    let folded = r.folded.as_ref().map(|t| [*t.start(), *t.end()]);
    SessionLine::Compaction {
        turn,
        report: json!({
            "before": r.before,
            "after": r.after,
            "tokens_in": r.before,
            "stubs": r.stubs,
            "spilled": r.spilled,
            "folded": folded,
            "focused": r.focused,
            "auto": auto,
            "note": r.note(auto),
        }),
        summary: r.folded.as_ref().and(summary.cloned()),
        cutoff: r.cutoff,
        keep_first: r.kept_first,
    }
}

/// True when a logged compaction folded entries: it has a cutoff, or its
/// report says it folded (older lines: a turn range, or a count above 0).
fn line_folded(report: &Value, cutoff: Option<u32>) -> bool {
    if cutoff.is_some() {
        return true;
    }
    match report.get("folded") {
        None | Some(Value::Null) => false,
        Some(Value::Number(n)) => n.as_u64().is_some_and(|n| n > 0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(_) => true,
    }
}

/// The name a call goes back to the provider under when the model's name
/// is not one providers accept (`^[a-zA-Z0-9_-]{1,64}$`).
pub const INVALID_TOOL: &str = "invalid_tool";

/// What [`normalize_calls`] changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Normalized {
    /// `(id as sent, id recorded)` for every replaced id, in call order.
    pub ids: Vec<(String, String)>,
    /// `(id recorded, name as sent)` for every call renamed to
    /// [`INVALID_TOOL`].
    pub names: Vec<(String, String)>,
}

/// Makes the tool calls of one response safe to record and send back:
/// an id that is empty, not of the providers' pattern, repeated within the
/// response or already `taken` (in the ledger) is replaced by `fresh()`;
/// a name not of the pattern becomes [`INVALID_TOOL`]. A later request
/// then never carries an id or name a provider rejects, and every call
/// pairs with its own result.
pub fn normalize_calls(
    blocks: &mut [Block],
    taken: impl Fn(&str) -> bool,
    mut fresh: impl FnMut() -> String,
) -> Normalized {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = Normalized::default();
    for b in blocks.iter_mut() {
        let Block::ToolUse { id, name, .. } = b else {
            continue;
        };
        if !valid_tool_id(id) || seen.contains(id.as_str()) || taken(id) {
            let mut new = fresh();
            while !valid_tool_id(&new) || seen.contains(&new) || taken(&new) {
                new = fresh();
            }
            let old = std::mem::replace(id, new.clone());
            out.ids.push((old, new));
        }
        seen.insert(id.clone());
        if !valid_tool_id(name) {
            let old = std::mem::replace(name, INVALID_TOOL.to_string());
            out.names.push((id.clone(), old));
        }
    }
    out
}

/// The result a renamed call gets instead of a run.
pub fn unknown_tool_text(name: &str) -> String {
    let shown: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    format!(
        "unknown tool `{shown}`: tool names are letters, digits, `_` and `-`; call one of the tools you were given"
    )
}

/// True when `ledger` holds a call with this id.
pub fn has_call(ledger: &Ledger, id: &str) -> bool {
    ledger
        .entries()
        .iter()
        .any(|e| matches!(&e.kind, EntryKind::ToolCall { call_id, .. } if call_id == id))
}

/// Rebuilds the conversation into `ledger`. Tool results come back as stubs
/// when their spill still exists, else as their summary line (write and
/// edit as `wrote <path> (N bytes)`); a compaction line folds what it
/// folded then and restores its summary.
pub fn replay(lines: &[SessionLine], ledger: &mut Ledger, spill: &dyn SpillStore) -> Replayed {
    let mut r = Replayed::default();
    // Ids a replayed response's calls were given in place of the logged
    // ones (an old log's bad or repeated ids), for their results.
    let mut renamed: std::collections::HashMap<String, String> = Default::default();
    let mut fresh_ids: u32 = 0;
    // Spend logged since the last end line.
    let mut pending: u64 = 0;
    for line in lines {
        match line {
            SessionLine::User { turn, text } => {
                while ledger.current_turn() < *turn {
                    ledger.begin_turn();
                }
                ledger.push(Layer::RecentWindow, EntryKind::UserTurn, text.clone(), None);
                r.turns = r.turns.max(*turn);
            }
            SessionLine::Assistant { blocks, turn } => {
                // An old log's bad or repeated ids and names heal as the
                // loop would record them now.
                let mut blocks = blocks.clone();
                let fixed = normalize_calls(
                    &mut blocks,
                    |id| has_call(ledger, id),
                    || {
                        fresh_ids += 1;
                        format!("call_replay_{turn}_{fresh_ids}")
                    },
                );
                for b in &blocks {
                    if let Block::ToolUse { id, .. } = b {
                        renamed.remove(id);
                    }
                }
                for (old, new) in fixed.ids {
                    renamed.insert(old, new);
                }
                // As the loop records a response: the text in one entry
                // (the response boundary), then the calls in order.
                let text: Vec<&str> = blocks
                    .iter()
                    .filter_map(|b| match b {
                        Block::Text(t) if !t.trim().is_empty() => Some(t.as_str()),
                        _ => None,
                    })
                    .collect();
                ledger.push(
                    Layer::RecentWindow,
                    EntryKind::AssistantTurn,
                    text.join("\n"),
                    None,
                );
                for b in &blocks {
                    if let Block::ToolUse { id, name, input } = b {
                        ledger.push(
                            Layer::RecentWindow,
                            EntryKind::ToolCall {
                                tool: name.clone(),
                                call_id: id.clone(),
                            },
                            canonical(input),
                            None,
                        );
                    }
                }
            }
            SessionLine::Tool {
                call_id,
                tool,
                input,
                input_summary,
                summary,
                spill: handle,
                ..
            } => {
                let call_id = renamed.get(call_id).unwrap_or(call_id);
                let invalid = INVALID_TOOL.to_string();
                let tool = if valid_tool_id(tool) { tool } else { &invalid };
                let live = handle
                    .as_ref()
                    .filter(|h| spill.get(h, Some(0..1)).is_some());
                let result = || EntryKind::ToolResult {
                    tool: tool.clone(),
                    call_id: call_id.clone(),
                };
                match (content_tool(tool), live) {
                    (true, _) => {
                        let what = input_summary.clone().unwrap_or_else(|| "?".to_string());
                        let text = format!("wrote {what}");
                        ledger.push(Layer::LiveToolResults, result(), text, None);
                    }
                    (false, Some(h)) => {
                        let args: String = input
                            .as_ref()
                            .map(canonical)
                            .unwrap_or_default()
                            .chars()
                            .take(60)
                            .collect();
                        let line = format!("{tool} · {args} · {} bytes · spill {}", h.bytes, h.key);
                        ledger.push(
                            Layer::LiveToolResults,
                            EntryKind::Stub {
                                call_id: call_id.clone(),
                                handle: h.clone(),
                                bytes: h.bytes,
                            },
                            line,
                            Some(format!("spill {}", h.key)),
                        );
                    }
                    (false, None) => {
                        ledger.push(Layer::LiveToolResults, result(), summary.clone(), None);
                    }
                }
                // Replayed results were all seen by the model.
                ledger.mark_consumed(call_id);
            }
            SessionLine::Note { text, .. } => {
                ledger.push(
                    Layer::RecentWindow,
                    EntryKind::Sensor {
                        tool: "loop".to_string(),
                    },
                    text.clone(),
                    None,
                );
            }
            // A line that folded nothing (an older demote-only `/compact`
            // wrote the previous summary on it) restores nothing.
            SessionLine::Compaction {
                summary: Some(s),
                cutoff,
                keep_first,
                report,
                ..
            } if line_folded(report, *cutoff) => {
                ledger.restore_compaction(s.clone(), *cutoff, *keep_first);
            }
            SessionLine::Spend { micro_usd, .. } => {
                pending = pending.saturating_add(*micro_usd);
            }
            SessionLine::End { turn, cost, .. } => {
                r.turns = r.turns.max(*turn);
                // The end line's figure, or the calls logged since the
                // last one when they add up to more (a summary's call
                // outside the turn); older logs have only the end line.
                r.cost = r.cost.saturating_add(cost.total().max(pending));
                pending = 0;
            }
            // The issue ledger is restored by `issues`; its pinned guides
            // go back into L0 on the first turn after the composed guides,
            // so the prefix keeps its order.
            SessionLine::Issue { .. } => {}
            SessionLine::Calibration { ratio, .. } => {
                ledger.set_calibration(*ratio);
            }
            SessionLine::Strategy { .. } | SessionLine::Sensor { .. } => {}
            // A fold that already took the turn leaves the ledger as it is.
            SessionLine::Rewind { to_turn, .. } => {
                let _ = ledger.rewind_to(*to_turn);
            }
            SessionLine::Start { .. } | SessionLine::Compaction { .. } => {}
        }
    }
    // A turn that never reached its end line (a crash) still spent.
    r.cost = r.cost.saturating_add(pending);
    r
}

/// The effort the log's last model line recorded: `None` when the log
/// says nothing (no model line, or one with neither a level nor the off
/// mark, as in older logs), `Some(None)` when `/effort off` cleared it,
/// `Some(Some(level))` for a level.
pub fn effort(lines: &[SessionLine]) -> Option<Option<Effort>> {
    lines.iter().rev().find_map(|l| match l {
        SessionLine::Start {
            effort, effort_off, ..
        } => Some(match (effort, effort_off) {
            (Some(level), _) => Some(Some(*level)),
            (None, true) => Some(None),
            (None, false) => None,
        }),
        _ => None,
    })?
}

/// The last model line of the log: its model and provider (`None` for
/// an older log that did not record one).
pub fn last_start(lines: &[SessionLine]) -> Option<(String, Option<String>)> {
    lines.iter().rev().find_map(|l| match l {
        SessionLine::Start {
            model, provider, ..
        } => Some((model.clone(), provider.clone())),
        _ => None,
    })
}

/// The provider name a model line records for `m`: the catalog vendor
/// for an OpenAI-compatible provider with its own endpoint, else the
/// wire protocol's name.
pub fn provider_name(m: &govrun_provider::ModelInfo) -> String {
    use govrun_provider::ProviderKind;
    match m.api {
        ProviderKind::Anthropic => "anthropic".to_string(),
        ProviderKind::Bedrock => "bedrock".to_string(),
        ProviderKind::Ollama => "ollama".to_string(),
        ProviderKind::Google => "google".to_string(),
        ProviderKind::Openai if m.compatible_endpoint().is_some() => m.provider.clone(),
        ProviderKind::Openai => "openai".to_string(),
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The issue ledger as the log left it.
pub fn issues(lines: &[SessionLine]) -> IssueLedger {
    IssueLedger::restore(lines.iter().filter_map(|l| match l {
        SessionLine::Issue { issue, .. } => Some(issue),
        _ => None,
    }))
}

#[cfg(test)]
mod read_tests {
    use super::*;

    fn user_line(text: &str) -> String {
        let l = SessionLine::User {
            turn: 1,
            text: text.to_string(),
        };
        serde_json::to_string(&l).unwrap()
    }

    #[test]
    fn normal_log_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let body = format!("{}\n{{torn\n{}\r\n", user_line("one"), user_line("two"));
        fs::write(&path, body).unwrap();
        let lines = SessionLog::read(&path).unwrap();
        assert_eq!(lines.len(), 2);
        // A log opened for append reads through the same bounded path.
        let log = SessionLog::open(&path).unwrap();
        assert_eq!(log.lines().unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_log_is_created_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.jsonl");
        let log = SessionLog::open(&path).unwrap();
        log.append(&SessionLine::User {
            turn: 1,
            text: "hi".into(),
        })
        .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        // A log left 0644 is tightened when it is opened again.
        drop(log);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let _log = SessionLog::open(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        // A new sessions folder is owner-only.
        let nested = dir.path().join("sessions").join("x.jsonl");
        let _n = SessionLog::open(&nested).unwrap();
        let mode = fs::metadata(nested.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "{mode:o}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_log_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.jsonl");
        fs::write(&real, format!("{}\n", user_line("x"))).unwrap();
        let link = dir.path().join("x.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = SessionLog::read(&link).unwrap_err();
        assert!(err.to_string().contains("is a link"), "{err}");
        // The /dev/zero plant: refused before any byte is read.
        let zero = dir.path().join("zero.jsonl");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert!(SessionLog::read(&zero).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn fifo_is_refused_without_blocking() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.jsonl");
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path for the call's duration.
        let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");
        let (tx, rx) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(SessionLog::read(&p).map(|v| v.len()));
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("reading a FIFO blocked");
        let err = res.unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err}");
    }

    #[test]
    fn device_is_refused() {
        #[cfg(unix)]
        let dev = Path::new("/dev/zero");
        #[cfg(windows)]
        let dev = Path::new("NUL");
        assert!(SessionLog::read(dev).is_err());
    }

    #[test]
    fn line_over_cap_errors_naming_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.jsonl");
        let long = "a".repeat(LINE_MAX_BYTES + 1);
        fs::write(&path, format!("{}\n{long}\n", user_line("ok"))).unwrap();
        let err = SessionLog::read(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("1 MiB line cap"), "{err}");
        // Without a trailing newline too.
        fs::write(&path, &long).unwrap();
        assert!(SessionLog::read(&path).is_err());
        // Exactly at the cap is fine.
        fs::write(&path, format!("{}\n", "a".repeat(LINE_MAX_BYTES))).unwrap();
        assert!(SessionLog::read(&path).unwrap().is_empty());
    }

    #[test]
    fn total_over_cap_errors_naming_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let one = user_line("x");
        fs::write(&path, format!("{one}\n").repeat(10)).unwrap();
        let cap = (one.len() as u64 + 1) * 3;
        let err = read_capped(&path, cap, LINE_MAX_BYTES).unwrap_err();
        assert!(
            err.to_string().contains(&format!("{cap} bytes read cap")),
            "{err}"
        );
        assert_eq!(
            read_capped(&path, cap * 4, LINE_MAX_BYTES).unwrap().len(),
            10
        );
    }
}

#[cfg(test)]
mod rewind_tests {
    use super::*;

    fn user(turn: u32, text: &str) -> SessionLine {
        SessionLine::User {
            turn,
            text: text.to_string(),
        }
    }

    fn answer(turn: u32, text: &str) -> SessionLine {
        SessionLine::Assistant {
            turn,
            blocks: vec![Block::Text(text.to_string())],
        }
    }

    #[test]
    fn replay_honours_a_rewind_line() {
        let lines = vec![
            user(1, "first ask"),
            answer(1, "first answer"),
            user(2, "second ask"),
            answer(2, "second answer"),
            user(3, "third ask"),
            answer(3, "third answer"),
            SessionLine::Rewind {
                to_turn: 2,
                ts: "2026-10-30T10:00:00Z".to_string(),
            },
            user(2, "second ask again"),
            answer(2, "second answer again"),
        ];
        let mut ledger = Ledger::new(govrun_context::Budget::default(), govrun_context::Heuristic);
        let spill = govrun_context::MemSpill::default();
        let r = replay(&lines, &mut ledger, &spill);
        let texts: Vec<&str> = ledger.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "first ask",
                "first answer",
                "second ask again",
                "second answer again"
            ]
        );
        assert_eq!(ledger.current_turn(), 2);
        assert!(ledger.entries().iter().skip(2).all(|e| e.turn == 2));
        // The turns run stay counted (they were spent).
        assert_eq!(r.turns, 3);
        // The line reads back as written.
        let text = serde_json::to_string(&lines[6]).unwrap();
        assert!(text.contains(r#""t":"rewind""#), "{text}");
        assert_eq!(
            serde_json::from_str::<SessionLine>(&text).unwrap(),
            lines[6]
        );
    }
}

#[cfg(all(test, unix))]
mod lock_tests {
    use super::*;

    /// A pid that ran and is gone: a child that exited and was reaped.
    fn dead_pid() -> u32 {
        let mut c = std::process::Command::new("true").spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        pid
    }

    fn lock_path(log: &Path) -> PathBuf {
        let mut n = log.as_os_str().to_os_string();
        n.push(".lock");
        PathBuf::from(n)
    }

    fn here(pid: u32, start: u64) -> Holder {
        Holder {
            pid,
            start,
            host: host_name(),
        }
    }

    /// A lock file naming `who`, its OS lock let go (the holder ended
    /// without cleaning up).
    fn leave_named(log: &Path, who: &Holder) {
        let l = govrun_audit::try_lock_file(&lock_path(log))
            .unwrap()
            .unwrap();
        write_holder(&l, who).unwrap();
    }

    #[test]
    fn a_holder_line_reads_back() {
        let h = here(42, 7);
        assert_eq!(Holder::parse(&h.text()), Some(h));
        assert_eq!(Holder::parse(""), None);
        assert_eq!(Holder::parse("\nx"), None);
        assert_eq!(Holder::parse("\n5 6").map(|h| h.host), Some(String::new()));
        assert!(!Holder::me().gone());
    }

    #[test]
    fn a_free_lock_naming_a_dead_holder_is_reclaimed_and_said_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s1.jsonl");
        let pid = dead_pid();
        leave_named(&log, &here(pid, 0));
        let s = SessionLog::open_exclusive(&log).unwrap();
        assert_eq!(s.take_reclaimed(), Some(pid));
        assert_eq!(s.take_reclaimed(), None);
        let text = fs::read_to_string(lock_path(&log)).unwrap();
        assert_eq!(Holder::parse(&text), Some(Holder::me()));
        drop(s);
        assert!(
            !lock_path(&log).exists(),
            "the lock file goes with the hold"
        );
    }

    #[test]
    fn a_held_lock_is_never_taken_even_when_its_line_names_a_dead_pid() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s2.jsonl");
        let pid = dead_pid();
        // Another handle holds the OS lock; the line is stale.
        let held = govrun_audit::try_lock_file(&lock_path(&log))
            .unwrap()
            .unwrap();
        write_holder(&held, &here(pid, 0)).unwrap();
        let e = SessionLog::open_exclusive(&log).unwrap_err();
        assert!(
            e.to_string().contains("is already open in another govrun"),
            "{e}"
        );
        assert!(lock_path(&log).exists(), "the held lock file stays");
        drop(held);
    }

    #[test]
    fn a_holder_on_another_host_is_never_gone() {
        let h = Holder {
            pid: dead_pid(),
            start: 0,
            host: format!("{}-elsewhere", host_name()),
        };
        assert!(!h.gone());
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s5.jsonl");
        leave_named(&log, &h);
        let s = SessionLog::open_exclusive(&log).unwrap();
        assert_eq!(s.take_reclaimed(), None, "no reclaim said for another host");
    }

    #[test]
    fn a_pid_reused_by_a_later_process_is_a_gone_holder() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s4.jsonl");
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let Some(start) = process_start(child.id()) else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };
        // The line says the holder started earlier than the process now at
        // that pid: another process took the pid.
        let who = here(child.id(), start.saturating_sub(1).max(1));
        assert!(who.gone());
        leave_named(&log, &who);
        let s = SessionLog::open_exclusive(&log);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(s.unwrap().take_reclaimed(), Some(who.pid));
    }

    /// Run by the race test in a second process: holds the session lock at
    /// `GOVRUN_LOCK_CHILD` as a holder that has not written its line yet,
    /// says `held`, and keeps it until its input closes.
    #[test]
    #[ignore = "run as a child of the race test"]
    fn lock_holder_child() {
        let Ok(path) = std::env::var("GOVRUN_LOCK_CHILD") else {
            return;
        };
        let held = govrun_audit::try_lock_file(Path::new(&path))
            .unwrap()
            .unwrap();
        println!("held");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        drop(held);
    }

    #[test]
    fn a_second_process_holding_the_lock_before_its_line_keeps_it() {
        use std::io::BufRead as _;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s6.jsonl");
        // A's stale line (A is gone), then B takes the OS lock in another
        // process without writing its own line yet.
        leave_named(&log, &here(dead_pid(), 0));
        let mut b = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::lock_tests::lock_holder_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("GOVRUN_LOCK_CHILD", lock_path(&log))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(b.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("held") {
            line.clear();
            assert!(
                out.read_line(&mut line).unwrap() > 0,
                "the holder never held"
            );
        }
        // C: refused, and B's lock file is left alone.
        let c = SessionLog::open_exclusive(&log);
        let ino = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(p).map(|m| m.ino()).ok()
        };
        let before = ino(&lock_path(&log));
        drop(b.stdin.take());
        let _ = b.wait();
        let e = c.unwrap_err();
        assert!(
            e.to_string().contains("is already open in another govrun"),
            "{e}"
        );
        assert!(before.is_some(), "B's lock file stays");
    }
}
