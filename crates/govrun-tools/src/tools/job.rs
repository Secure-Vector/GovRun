//! `job`: a shell command that keeps running after the call returns (a dev
//! server, a watcher, a long build). Started exactly as `bash` starts a
//! command (same shell, process group, folder, fence and environment) and
//! judged the same; its output goes to a ring of the last 64 KB and to a
//! spill file. Jobs belong to the session: [`Jobs::stop_all`] ends every
//! one, and dropping the last handle kills what is left. A job never
//! outlives GovRun.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;
use tokio::sync::{Notify, mpsc};

use super::bash;
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse, secrets,
};

/// Jobs one session may run at once (`[limits] jobs`).
pub const DEFAULT_JOBS: usize = govrun_core::limits::DEFAULT_JOBS;
/// Output each job keeps in memory: the last 64 KB.
pub const RING_BYTES: usize = 64 * 1024;
/// A spill file is rotated (to `<name>.1`) past this size.
pub const SPILL_MAX: u64 = 8 * 1024 * 1024;
/// How long `stop` waits after TERM before KILL.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// The longest `read` waits for output.
pub const WAIT_MAX_MS: u64 = 30_000;
/// Text held back waiting for a line end before it is redacted anyway.
const PENDING_MAX: usize = 8 * 1024;
/// The most of an open `BEGIN … PRIVATE KEY` block held back waiting for
/// its end; past it the held text is redacted whole.
const PEM_HOLD: usize = 64 * 1024;
/// What an unfinished private key block becomes.
const PEM_REDACTED: &str = "[redacted:private-key]\n";
/// The longest job id a summary carries.
const ID_MAX: usize = 64;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    action: String,
    command: Option<String>,
    cwd: Option<String>,
    name: Option<String>,
    id: Option<String>,
    wait_ms: Option<u64>,
}

/// One job as `list` and `/jobs` show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobInfo {
    pub id: String,
    pub name: String,
    pub command: String,
    pub pid: Option<u32>,
    pub running: bool,
    pub exit_code: Option<i32>,
    /// When it started (wall clock).
    pub started: SystemTime,
    /// How long it has run (or ran).
    pub age: Duration,
    /// Output bytes so far (after redaction).
    pub bytes: u64,
}

impl JobInfo {
    /// `running`, `exited 0` or `stopped`.
    pub fn state(&self) -> String {
        if self.running {
            "running".to_string()
        } else {
            match self.exit_code {
                Some(c) => format!("exited {c}"),
                None => "stopped".to_string(),
            }
        }
    }
}

/// `14:03:07Z`: the time of day `t` falls on, in UTC.
pub fn utc_clock(t: SystemTime) -> String {
    let s = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        % 86_400;
    format!("{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// `812 B`, `2.1 KB`, `3.4 MB`.
pub fn bytes_word(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

/// `45 s`, `3 m`, `2 h`.
pub fn age_word(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} m", s / 60)
    } else {
        format!("{} h", s / 3600)
    }
}

/// What a job's reader and waiter share with the registry.
struct Out {
    ring: VecDeque<u8>,
    /// Bytes ever pushed to the ring.
    total: u64,
    /// `total` at the last `read`.
    read_at: u64,
    /// Raw bytes not yet redacted (waiting for a line end).
    pending: Vec<u8>,
    last_output: Option<Instant>,
    spill: Option<std::fs::File>,
    spill_path: Option<PathBuf>,
    spill_bytes: u64,
    /// The spill file as the model reads it (`.govrun/spill/<session>/job-j1.log`).
    spill_shown: String,
    /// Set once the leader is reaped: its exit code (`None` for a signal).
    exit: Option<Option<i32>>,
}

impl Out {
    /// Redacts and keeps the pending text up to its last line end (all of
    /// it with `all`, or when it grew past [`PENDING_MAX`]). An open
    /// private key block is held back until its end line arrives, so a
    /// key split across reads is never shown in pieces; past [`PEM_HOLD`],
    /// or once the job ended (`end`), the held block is redacted whole.
    fn flush(&mut self, all: bool, end: bool) {
        if self.pending.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.pending).into_owned();
        let last_nl = text.rfind('\n').map_or(0, |i| i + 1);
        let mut cut = if all || end || text.len() > PENDING_MAX {
            text.len()
        } else {
            last_nl
        };
        // A partial last line that may be a key's first line waits.
        if !end && cut > last_nl && text[last_nl..].trim_start().starts_with("-----") {
            cut = last_nl;
        }
        let mut tail_redacted = false;
        if let Some(b) = open_pem(&text) {
            if end || text.len() - b > PEM_HOLD {
                cut = b;
                tail_redacted = true;
            } else {
                cut = cut.min(b);
            }
        }
        let mut out = text[..cut].to_string();
        let rest = if tail_redacted {
            out.push_str(PEM_REDACTED);
            String::new()
        } else {
            text[cut..].to_string()
        };
        self.pending = rest.into_bytes();
        if out.is_empty() {
            return;
        }
        let (text, _) = secrets::redact(&out);
        let bytes = text.as_bytes();
        for &b in bytes {
            if self.ring.len() == RING_BYTES {
                self.ring.pop_front();
            }
            self.ring.push_back(b);
        }
        self.total += bytes.len() as u64;
        self.write_spill(bytes);
    }

    fn write_spill(&mut self, bytes: &[u8]) {
        let Some(path) = self.spill_path.clone() else {
            return;
        };
        if self.spill_bytes + bytes.len() as u64 > SPILL_MAX && self.spill_bytes > 0 {
            // Rotate: the full file becomes `<name>.1` (one kept).
            self.spill = None;
            let mut old = path.clone().into_os_string();
            old.push(".1");
            let _ = std::fs::rename(&path, PathBuf::from(old));
            self.spill = open_spill(&path);
            self.spill_bytes = 0;
        }
        if let Some(f) = self.spill.as_mut()
            && f.write_all(bytes).is_ok()
        {
            self.spill_bytes += bytes.len() as u64;
        }
    }
}

/// The byte where the last `BEGIN … PRIVATE KEY` line of `text` starts
/// when no matching `END … PRIVATE KEY` line follows it.
fn open_pem(text: &str) -> Option<usize> {
    let mut open = None;
    let mut from = 0;
    while let Some(i) = text[from..].find("-----BEGIN ") {
        let at = from + i;
        let line_end = text[at..].find('\n').map_or(text.len(), |e| at + e);
        if text[at..line_end].contains("PRIVATE KEY") {
            let ended = text[line_end..].match_indices("-----END ").any(|(e, _)| {
                let s = line_end + e;
                let le = text[s..].find('\n').map_or(text.len(), |x| s + x);
                text[s..le].contains("PRIVATE KEY")
            });
            open = (!ended).then_some(at);
        }
        from = at + "-----BEGIN ".len();
    }
    open
}

/// A fresh owner-only (0600) spill file at `path`: an old file or link at
/// the name is removed first (a link itself, never what it points to),
/// and the file is created new, so nothing planted is followed.
fn open_spill(path: &Path) -> Option<std::fs::File> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir()) {
        let _ = std::fs::remove_file(path);
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path).ok()
}

struct Job {
    id: String,
    name: String,
    command: String,
    pid: Option<u32>,
    started: SystemTime,
    started_at: Instant,
    /// When it stopped (the leader reaped).
    ended_at: Mutex<Option<Instant>>,
    out: Mutex<Out>,
    /// Wakes a `read` waiting for output or the end.
    news: Notify,
    /// A session-end stop took it (so two stops never both report it).
    claimed: std::sync::atomic::AtomicBool,
    /// When the agent last started or read it: a turn's idle rule counts
    /// only output from jobs it touched.
    touched: Mutex<Instant>,
    /// The leader's start time as `ps` gives it: the session's ledger
    /// names the process by pid and this, never by pid alone.
    start_stamp: Option<String>,
    #[cfg(windows)]
    winjob: Option<super::winjob::Job>,
}

impl Job {
    fn out(&self) -> std::sync::MutexGuard<'_, Out> {
        self.out.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn info(&self) -> JobInfo {
        let out = self.out();
        let ended = *self.ended_at.lock().unwrap_or_else(|e| e.into_inner());
        JobInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            command: self.command.clone(),
            pid: self.pid,
            running: out.exit.is_none() || self.group_left(),
            exit_code: out.exit.flatten(),
            started: self.started,
            age: ended.unwrap_or_else(Instant::now) - self.started_at,
            bytes: out.total + out.pending.len() as u64,
        }
    }

    fn running(&self) -> bool {
        self.out().exit.is_none()
    }

    /// Sends TERM to the group (Windows: ends the job object).
    fn term(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            bash::term_group(pid);
        }
        #[cfg(windows)]
        self.kill();
    }

    /// Kills the whole group.
    fn kill(&self) {
        #[cfg(windows)]
        {
            match &self.winjob {
                Some(j) => j.terminate(),
                None if self.running() => bash::kill_group(self.pid),
                None => {}
            }
        }
        #[cfg(not(windows))]
        bash::kill_group(self.pid);
    }

    /// True while the leader runs or any process of its group is left.
    fn alive(&self) -> bool {
        self.running() || self.group_left()
    }

    /// True while a process of the job's group is left (the leader may
    /// have ended: `cmd &`).
    fn group_left(&self) -> bool {
        #[cfg(unix)]
        {
            self.pid.is_some_and(bash::group_exists)
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn touch(&self) {
        *self.touched.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    /// TERM, then KILL after [`STOP_GRACE`]; waits for the leader to be
    /// reaped (a little past the grace at most). Blocking.
    fn stop_blocking(&self) -> Option<i32> {
        self.stop_blocking_within(STOP_GRACE)
    }

    /// [`Job::stop_blocking`] with `grace` in place of [`STOP_GRACE`].
    fn stop_blocking_within(&self, grace: Duration) -> Option<i32> {
        self.term();
        let until = Instant::now() + grace;
        while self.alive() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        if self.alive() {
            self.kill();
            let reap = Instant::now() + Duration::from_secs(1);
            while self.running() && Instant::now() < reap {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let mut out = self.out();
        out.flush(true, true);
        out.exit.flatten()
    }
}

#[derive(Default)]
struct State {
    jobs: Vec<Arc<Job>>,
    next: u32,
}

/// A job stopped because its session's last handle went.
type DroppedNote = Box<dyn Fn(&JobInfo) + Send + Sync>;

#[derive(Default)]
struct Registry {
    state: Mutex<State>,
    /// Where the session lists its jobs' process groups, for the next
    /// start to stop what a dead session left.
    ledger: Mutex<Option<Ledger>>,
    /// Told of each job the drop stopped (a sub-agent's audit row).
    dropped: Mutex<Option<DroppedNote>>,
}

impl Drop for Registry {
    fn drop(&mut self) {
        // The last handle went without a stop: nothing outlives it.
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        let note = self.dropped.get_mut().unwrap_or_else(|e| e.into_inner());
        for j in &state.jobs {
            if j.alive() && !j.claimed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                j.kill();
                if let Some(n) = note.as_ref() {
                    n(&j.info());
                }
            }
        }
        if let Some(l) = self
            .ledger
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            l.remove();
        }
    }
}

/// The session's ledger: `<dir>/<session>.jobs`, one line per job
/// (`<pid>\t<start>\t<command>`), next to `<session>.lock`, which the
/// session holds locked while it lives.
struct Ledger {
    dir: PathBuf,
    session: String,
    _lock: std::fs::File,
}

impl Ledger {
    fn file(&self) -> PathBuf {
        self.dir.join(format!("{}.jobs", self.session))
    }

    fn write(&self, jobs: &[Arc<Job>]) {
        let mut text = String::new();
        for j in jobs.iter().filter(|j| j.alive()) {
            if let (Some(pid), Some(stamp)) = (j.pid, j.start_stamp.as_deref()) {
                let cmd: String = j
                    .command
                    .replace(['\t', '\n'], " ")
                    .chars()
                    .take(200)
                    .collect();
                text.push_str(&format!("{pid}\t{stamp}\t{} {cmd}\n", j.id));
            }
        }
        let path = self.file();
        if let Some(mut f) = open_spill(&path) {
            let _ = f.write_all(text.as_bytes());
        }
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(self.file());
        let _ = std::fs::remove_file(self.dir.join(format!("{}.lock", self.session)));
    }
}

/// A session id usable as a file name: letters, digits, `-`, `_`.
fn ledger_name(id: &str) -> Option<String> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then(|| id.to_string())
}

/// Opens `<dir>/<name>.lock` and takes its lock without waiting; `None`
/// when another live process holds it.
#[cfg(unix)]
fn take_lock(dir: &Path, name: &str) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let path = dir.join(format!("{name}.lock"));
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .ok()?;
    // SAFETY: flock(2) on a descriptor this function owns; no memory.
    let got = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    got.then_some(f)
}

/// The start time of process `pid` as `ps -o lstart=` prints it; `None`
/// when no such process is left (or `ps` cannot be run).
#[cfg(unix)]
pub fn process_start(pid: u32) -> Option<String> {
    let ps = ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .find(|p| Path::new(p).is_file())?;
    let out = {
        let _spawning = govrun_core::spawnlock::spawning();
        std::process::Command::new(ps)
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?
    };
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

#[cfg(not(unix))]
pub fn process_start(_pid: u32) -> Option<String> {
    None
}

/// A job a dead session left running, stopped by [`sweep_left_over`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOver {
    pub session: String,
    pub pid: u32,
    /// `j1 npm run dev`: the job's id and command as the ledger kept them.
    pub what: String,
}

/// Stops what dead sessions left in `dir`: each `<session>.jobs` whose
/// lock no live process holds, for each line whose process still has the
/// start time written there (a reused pid is never touched): TERM to its
/// group, KILL after [`STOP_GRACE`]. The ledger goes after. Blocking.
#[cfg(unix)]
pub fn sweep_left_over(dir: &Path) -> Vec<LeftOver> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for e in entries.filter_map(Result::ok) {
        let path = e.path();
        let Some(session) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".jobs"))
            .and_then(ledger_name)
        else {
            continue;
        };
        if !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        // A live session holds its lock: its jobs are its own.
        let Some(lock) = take_lock(dir, &session) else {
            continue;
        };
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut live = Vec::new();
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(pid), Some(stamp), what) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let Ok(pid) = pid.trim().parse::<u32>() else {
                continue;
            };
            if pid <= 1 || process_start(pid).as_deref() != Some(stamp) {
                continue;
            }
            bash::term_group(pid);
            live.push(LeftOver {
                session: session.clone(),
                pid,
                what: what.unwrap_or("").to_string(),
            });
        }
        let until = Instant::now() + STOP_GRACE;
        while live.iter().any(|l| bash::group_exists(l.pid)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        for l in &live {
            bash::kill_group(Some(l.pid));
        }
        found.extend(live);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(dir.join(format!("{session}.lock")));
        drop(lock);
    }
    found
}

#[cfg(not(unix))]
pub fn sweep_left_over(_dir: &Path) -> Vec<LeftOver> {
    Vec::new()
}

/// The session's jobs. Clones share them.
#[derive(Clone, Default)]
pub struct Jobs(Arc<Registry>);

impl Jobs {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, id: &str) -> Option<Arc<Job>> {
        let id = id.trim();
        self.state().jobs.iter().find(|j| j.id == id).cloned()
    }

    /// Every job of the session, oldest first.
    pub fn list(&self) -> Vec<JobInfo> {
        let jobs: Vec<Arc<Job>> = self.state().jobs.clone();
        jobs.iter().map(|j| j.info()).collect()
    }

    /// Jobs still running: a leader that runs, or a group with any
    /// process left (`cmd &` keeps its slot).
    pub fn running(&self) -> usize {
        let jobs: Vec<Arc<Job>> = self.state().jobs.clone();
        jobs.iter().filter(|j| j.alive()).count()
    }

    /// True when a running job the agent started or read since
    /// `turn_began` wrote output after `since`: a turn is not idle while
    /// a job it reads from writes. Other jobs' output does not count.
    pub fn active_since(&self, since: Instant, turn_began: Instant) -> bool {
        let jobs: Vec<Arc<Job>> = self.state().jobs.clone();
        jobs.iter().any(|j| {
            let touched = *j.touched.lock().unwrap_or_else(|e| e.into_inner());
            let wrote = j.out().last_output.is_some_and(|t| t > since);
            touched >= turn_began && wrote && j.alive()
        })
    }

    /// Lists this session's jobs in `<dir>/<session>.jobs` from now on,
    /// holding `<session>.lock` while the session lives, so a later start
    /// can stop what this session leaves if it dies ([`sweep_left_over`]).
    pub fn keep_ledger(&self, dir: &Path, session: &str) -> std::io::Result<()> {
        let name = ledger_name(session)
            .ok_or_else(|| std::io::Error::other(format!("{session}: not a session id")))?;
        govrun_context::spill::private_dir(dir)?;
        #[cfg(unix)]
        let lock = take_lock(dir, &name)
            .ok_or_else(|| std::io::Error::other(format!("{name}.lock is held")))?;
        #[cfg(not(unix))]
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{name}.lock")))?;
        let ledger = Ledger {
            dir: dir.to_path_buf(),
            session: name,
            _lock: lock,
        };
        ledger.write(&self.state().jobs.clone());
        *self.0.ledger.lock().unwrap_or_else(|e| e.into_inner()) = Some(ledger);
        Ok(())
    }

    /// Calls `note` for each job the last handle's drop stops (a
    /// sub-agent's session ends): its audit row.
    pub fn on_dropped(&self, note: impl Fn(&JobInfo) + Send + Sync + 'static) {
        *self.0.dropped.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(note));
    }

    fn write_ledger(&self) {
        let jobs = self.state().jobs.clone();
        if let Some(l) = self
            .0
            .ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            l.write(&jobs);
        }
    }

    /// The last `max` bytes of job `id`'s output (redacted); `None` for
    /// an unknown id. Does not move the job's read point.
    pub fn tail(&self, id: &str, max: usize) -> Option<String> {
        let job = self.get(id)?;
        let mut out = job.out();
        out.flush(true, false);
        let skip = out.ring.len().saturating_sub(max);
        let bytes: Vec<u8> = out.ring.iter().skip(skip).copied().collect();
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Stops job `id` (TERM, KILL after [`STOP_GRACE`]). Blocking. `None`
    /// for an unknown id; else the job as it ended.
    pub fn stop(&self, id: &str) -> Option<JobInfo> {
        let job = self.get(id)?;
        job.stop_blocking();
        self.write_ledger();
        Some(job.info())
    }

    /// Stops every running job (the session ends). Blocking: the jobs get
    /// their TERM together and one shared grace. Returns the jobs that were
    /// still running, as they ended.
    pub fn stop_all(&self) -> Vec<JobInfo> {
        self.stop_all_within(STOP_GRACE)
    }

    /// [`Jobs::stop_all`] with `grace` in place of [`STOP_GRACE`]: a
    /// session ended by a hang-up or a TERM has seconds, not ten.
    pub fn stop_all_within(&self, grace: Duration) -> Vec<JobInfo> {
        let jobs: Vec<Arc<Job>> = self.state().jobs.clone();
        let live: Vec<Arc<Job>> = jobs
            .into_iter()
            .filter(|j| j.alive() && !j.claimed.swap(true, std::sync::atomic::Ordering::SeqCst))
            .collect();
        for j in &live {
            j.term();
        }
        let until = Instant::now() + grace;
        while live.iter().any(|j| j.alive()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        for j in &live {
            j.stop_blocking_within(grace);
        }
        self.write_ledger();
        live.iter().map(|j| j.info()).collect()
    }
}

pub struct JobTool {
    limits: Arc<Limits>,
    jobs: Jobs,
}

impl JobTool {
    pub fn new(limits: Arc<Limits>, jobs: Jobs) -> Self {
        Self { limits, jobs }
    }
}

/// `list`'s rows, one TOON object each.
fn rows(list: &[JobInfo]) -> String {
    let mut s = String::new();
    for j in list {
        let at = utc_clock(j.started);
        let mut pairs: Vec<(&str, serde_json::Value)> = vec![
            ("id", j.id.clone().into()),
            ("name", j.name.clone().into()),
            ("pid", j.pid.map_or(serde_json::Value::Null, Into::into)),
            ("running", j.running.into()),
            ("started", at.into()),
            ("bytes", j.bytes.into()),
        ];
        if let Some(c) = j.exit_code {
            pairs.push(("exit_code", c.into()));
        }
        s.push_str(&govrun_toon::inline(&pairs));
        s.push('\n');
    }
    s
}

impl JobTool {
    fn start_intent(&self, input: &Input, fence: &Fence) -> Result<Intent, ToolError> {
        let command = input.command.as_deref().unwrap_or("");
        let cwd = bash::cwd_in(input.cwd.as_deref(), fence, &fence.shell_cwd())?;
        let moved = bash::moved_to(input.cwd.as_deref(), fence);
        let mut intent = bash::shell_intent(
            command,
            fence,
            cwd,
            moved.as_deref(),
            ToolKind::Job,
            "job · start",
        );
        // The command itself names the job in the pane and the audit
        // (`job · start · npm run dev`); its shape stays on the intent.
        let line: String = command
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect();
        intent.summary = format!("job · start · {line}");
        Ok(intent)
    }

    async fn start(&self, input: &Input, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let command = input.command.clone().unwrap_or_default();
        if command.trim().is_empty() {
            return Err(ToolError::BadInput("start takes a command".into()));
        }
        let max = cx.limits.jobs.max(1);
        if self.jobs.running() >= max {
            let list = self.jobs.list();
            return Err(ToolError::Unavailable(format!(
                "{max} jobs already run in this session, the most allowed ([limits] jobs); stop one first\n{}",
                rows(&list).trim_end()
            )));
        }
        // Same folder rule as bash: the intent's when the gate saw one.
        let cwd = match cx.intent.and_then(|i| i.paths.first()) {
            Some(p) if input.cwd.is_none() => p.clone(),
            _ => bash::cwd_in(input.cwd.as_deref(), cx.fence, &cx.fence.shell_cwd())?,
        };
        let moved = bash::moved_to(input.cwd.as_deref(), cx.fence);
        cx.check(moved.as_deref().unwrap_or(&cwd))?;
        if !cwd.is_dir() {
            return Err(ToolError::NotFound(cwd));
        }
        let script = bash::after_move(&command, moved.as_deref());
        let mut cmd = bash::shell_command(&script, &cwd, cx)?;
        let mut child = {
            let _spawning = govrun_core::spawnlock::spawning();
            cmd.spawn()?
        };
        let pid = child.id();
        let id = {
            let mut st = self.jobs.state();
            st.next += 1;
            format!("j{}", st.next)
        };
        // The spill store's session folder (owner-only), else its root;
        // swept with the session's other spills.
        let folder = cx.spill.folder();
        let mut dir = cx.fence.workspace().join(".govrun").join("spill");
        let mut shown = ".govrun/spill".to_string();
        if let Some(f) = folder.as_deref() {
            dir = dir.join(f);
            shown = format!("{shown}/{f}");
        }
        let shown = format!("{shown}/job-{id}.log");
        let spill_path = dir.join(format!("job-{id}.log"));
        let spill = govrun_context::spill::private_dir(&dir)
            .ok()
            .and_then(|_| open_spill(&spill_path));
        let name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|n| n.chars().take(40).collect::<String>())
            .unwrap_or_else(|| {
                command
                    .split_whitespace()
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ")
            });
        let start_stamp = pid.and_then(process_start);
        let job = Arc::new(Job {
            id: id.clone(),
            name: secrets::redact(&name).0,
            command: secrets::redact(&command).0,
            pid,
            started: SystemTime::now(),
            started_at: Instant::now(),
            ended_at: Mutex::new(None),
            out: Mutex::new(Out {
                ring: VecDeque::new(),
                total: 0,
                read_at: 0,
                pending: Vec::new(),
                last_output: None,
                spill_path: spill.as_ref().map(|_| spill_path.clone()),
                spill,
                spill_bytes: 0,
                spill_shown: shown.clone(),
                exit: None,
            }),
            news: Notify::new(),
            claimed: std::sync::atomic::AtomicBool::new(false),
            touched: Mutex::new(Instant::now()),
            start_stamp,
            #[cfg(windows)]
            winjob: child.raw_handle().and_then(super::winjob::Job::for_process),
        });
        self.jobs.state().jobs.push(job.clone());
        self.jobs.write_ledger();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let r1 = bash::reader(child.stdout.take().expect("piped"), false, tx.clone());
        let r2 = bash::reader(child.stderr.take().expect("piped"), true, tx);
        // The pump: output into the ring and the spill file.
        let pump_job = job.clone();
        tokio::spawn(async move {
            while let Some((_, chunk)) = rx.recv().await {
                {
                    let mut out = pump_job.out();
                    out.pending.extend_from_slice(&chunk);
                    out.last_output = Some(Instant::now());
                    out.flush(false, false);
                }
                pump_job.news.notify_waiters();
            }
            let mut out = pump_job.out();
            out.flush(true, true);
            drop(out);
            pump_job.news.notify_waiters();
        });
        // The waiter: reaps the leader and records how it ended. The
        // child is killed on drop with the runtime.
        let wait_job = job.clone();
        tokio::spawn(async move {
            let st = child.wait().await;
            let code = st.ok().and_then(|s| s.code());
            // Let the readers finish what the pipes still hold.
            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                let _ = r1.await;
                let _ = r2.await;
            })
            .await;
            *wait_job.ended_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            {
                let mut out = wait_job.out();
                out.flush(true, true);
                out.exit = Some(code);
            }
            wait_job.news.notify_waiters();
        });

        let at = utc_clock(job.started);
        let pairs: Vec<(&str, serde_json::Value)> = vec![
            ("id", id.clone().into()),
            ("name", job.name.clone().into()),
            ("pid", pid.map_or(serde_json::Value::Null, Into::into)),
            ("started", at.into()),
        ];
        let mut text = govrun_toon::inline(&pairs);
        text.push_str(&format!(
            "\nread it with job read {id}; full output in {shown}\n"
        ));
        let short: String = job.command.chars().take(60).collect();
        let mut out = ToolOutcome::new(text, format!("job start {id} · {short}"));
        out.shape = cx.intent.and_then(|i| i.shape.clone());
        Ok(out)
    }

    async fn read(&self, input: &Input) -> Result<ToolOutcome, ToolError> {
        let id = input
            .id
            .as_deref()
            .ok_or_else(|| ToolError::BadInput("read takes an id".into()))?;
        let job = self.jobs.get(id).ok_or_else(|| {
            ToolError::BadInput(format!("no job {} · job list shows them", clip_id(id)))
        })?;
        job.touch();
        let wait = Duration::from_millis(input.wait_ms.unwrap_or(0).min(WAIT_MAX_MS));
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = job.news.notified();
            {
                let mut out = job.out();
                out.flush(true, false);
                if out.total > out.read_at || out.exit.is_some() || wait.is_zero() {
                    break;
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }
        let (text, new, running, exit, dropped, shown) = {
            let mut out = job.out();
            out.flush(true, false);
            let new = out.total - out.read_at;
            let kept = (new as usize).min(out.ring.len());
            let skip = out.ring.len() - kept;
            let bytes: Vec<u8> = out.ring.iter().skip(skip).copied().collect();
            out.read_at = out.total;
            (
                String::from_utf8_lossy(&bytes).into_owned(),
                new,
                out.exit.is_none(),
                out.exit.flatten(),
                new - kept as u64,
                out.spill_shown.clone(),
            )
        };
        let running = running || job.group_left();
        let (mut text, redactions) = secrets::redact(&text);
        if dropped > 0 {
            text = format!("[… {dropped} bytes not kept here; full output → read {shown}]\n{text}");
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let pairs: Vec<(&str, serde_json::Value)> = vec![
            ("running", running.into()),
            (
                "exit_code",
                exit.map_or(serde_json::Value::Null, Into::into),
            ),
            ("bytes_new", new.into()),
        ];
        text.push_str(&govrun_toon::inline(&pairs));
        let state = if running { "running" } else { "ended" };
        let mut out = ToolOutcome::new(
            text,
            format!("job read {} · {new} bytes new · {state}", job.id),
        );
        out.redactions = redactions;
        Ok(out)
    }

    async fn stop(&self, input: &Input) -> Result<ToolOutcome, ToolError> {
        let id = input
            .id
            .clone()
            .ok_or_else(|| ToolError::BadInput("stop takes an id".into()))?;
        let jobs = self.jobs.clone();
        let stopped_id = id.clone();
        let info = tokio::task::spawn_blocking(move || jobs.stop(&stopped_id))
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e.to_string())))?
            .ok_or_else(|| {
                ToolError::BadInput(format!("no job {} · job list shows them", clip_id(&id)))
            })?;
        let pairs: Vec<(&str, serde_json::Value)> = vec![
            ("id", info.id.clone().into()),
            (
                "exit_code",
                info.exit_code.map_or(serde_json::Value::Null, Into::into),
            ),
            ("bytes", info.bytes.into()),
        ];
        let code = info
            .exit_code
            .map_or_else(|| "signal".to_string(), |c| c.to_string());
        Ok(ToolOutcome::new(
            govrun_toon::inline(&pairs),
            format!("job stop {} → exit {code}", info.id),
        ))
    }
}

#[async_trait]
impl Tool for JobTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::job(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        match input.action.as_str() {
            "start" => self.start_intent(&input, fence),
            a @ ("read" | "stop" | "list") => {
                let id = clip_id(input.id.as_deref().unwrap_or("").trim());
                let summary = if id.is_empty() {
                    format!("job · {a}")
                } else {
                    format!("job · {a} · {id}")
                };
                Ok(Intent {
                    kind: ToolKind::Job,
                    paths: Vec::new(),
                    writes: false,
                    network: None,
                    shape: None,
                    summary,
                })
            }
            other => Err(ToolError::BadInput(format!(
                "unknown action {other} · start, read, stop or list"
            ))),
        }
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        match input.action.as_str() {
            "start" => self.start(&input, cx).await,
            "read" => self.read(&input).await,
            "stop" => self.stop(&input).await,
            "list" => {
                let list = self.jobs.list();
                let text = if list.is_empty() {
                    "no jobs\n".to_string()
                } else {
                    rows(&list)
                };
                Ok(ToolOutcome::new(text, format!("job list · {}", list.len())))
            }
            other => Err(ToolError::BadInput(format!(
                "unknown action {other} · start, read, stop or list"
            ))),
        }
    }
}

/// `id` cut to [`ID_MAX`] characters for a summary or a message.
fn clip_id(id: &str) -> String {
    id.chars().take(ID_MAX).collect()
}
