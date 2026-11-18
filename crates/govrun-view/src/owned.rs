//! Tasks this view launched: the PTY, a reader feeding the vt100 screen, a
//! writer thread feeding the engine's input, and a waiter recording the
//! exit.

use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::Utc;
use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind, FinishReason};
use govrun_engines::Launch;
use portable_pty::{ChildKiller, MasterPty, PtySize};
use uuid::Uuid;

/// Locks a mutex, taking the data even if another thread panicked with it.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Input chunks queued for one engine before keystrokes are dropped.
const INPUT_QUEUE: usize = 256;
/// Each stop step waits this long for the engine to exit before escalating.
const STOP_STEP: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_millis(50);

/// Tasks whose `TaskFinished` is not recorded yet, so every exit path can
/// close their audit record exactly once.
static PENDING: Mutex<Vec<(LocalAudit, Uuid)>> = Mutex::new(Vec::new());

fn register_pending(audit: LocalAudit, id: Uuid) {
    lock(&PENDING).push((audit, id));
}

/// Claims the right to record `id`'s finish. False when another path (a
/// signal, the quit timeout) already recorded it.
fn take_pending(id: Uuid) -> bool {
    let mut p = lock(&PENDING);
    match p.iter().position(|(_, i)| *i == id) {
        Some(pos) => {
            p.remove(pos);
            true
        }
        None => false,
    }
}

/// Tasks whose waiter claimed the finish and is writing it now: an abrupt
/// exit waits for them, so the process never dies between the claim and
/// the row (which left a record with no finish, read as `orphaned`).
static FINISHING: Mutex<Vec<(LocalAudit, Uuid)>> = Mutex::new(Vec::new());
/// Tasks an abrupt exit (a signal, a console close) ended: their waiter,
/// if it is still writing, records `interrupted` whatever the code.
static ABRUPT: Mutex<Vec<Uuid>> = Mutex::new(Vec::new());
/// How long an abrupt exit waits for finishes being written.
const ABRUPT_WAIT: Duration = Duration::from_secs(2);

/// The engines this view started and has not reaped: each is the leader
/// of its own session and process group (portable-pty calls setsid), so
/// no tile outlives the view by being forgotten.
static LIVE: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// How long [`stop_live`] gives the tiles after their TERM.
pub const LIVE_GRACE: Duration = Duration::from_secs(3);

/// The pids of the engines still running.
pub fn live_pids() -> Vec<u32> {
    lock(&LIVE).clone()
}

/// The view is ending (a hang-up, a TERM, Ctrl-C from outside, its
/// terminal gone): every engine it started still running gets TERM on its
/// group, up to `grace` to end, then KILL. Only engines this view started
/// are signalled. Windows: each is terminated (its console goes with the
/// view anyway).
pub fn stop_live(grace: Duration) {
    let pids = live_pids();
    if pids.is_empty() {
        return;
    }
    #[cfg(unix)]
    {
        let groups: Vec<libc::pid_t> = pids
            .iter()
            .filter_map(|p| libc::pid_t::try_from(*p).ok())
            .filter(|p| *p > 1)
            .collect();
        // SAFETY: killpg only sends a signal, to the group an engine this
        // view started leads (its pid; it is not reaped while in LIVE).
        let send = |sig| {
            for &g in &groups {
                unsafe {
                    libc::killpg(g, sig);
                }
            }
        };
        send(libc::SIGTERM);
        let until = Instant::now() + grace;
        while !live_pids().is_empty() && Instant::now() < until {
            std::thread::sleep(STOP_POLL);
        }
        if !live_pids().is_empty() {
            send(libc::SIGKILL);
            let reap = Instant::now() + Duration::from_millis(500);
            while !live_pids().is_empty() && Instant::now() < reap {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = grace;
        for k in lock(&KILLERS).iter_mut() {
            let _ = k.1.kill();
        }
    }
}

/// Windows: a killer per engine in [`LIVE`], for [`stop_live`].
#[cfg(windows)]
static KILLERS: Mutex<Vec<(u32, Box<dyn ChildKiller + Send + Sync>)>> = Mutex::new(Vec::new());

fn register_live(pid: Option<u32>, _killer: Box<dyn ChildKiller + Send + Sync>) {
    let Some(pid) = pid else {
        return;
    };
    lock(&LIVE).push(pid);
    #[cfg(windows)]
    lock(&KILLERS).push((pid, _killer));
}

fn forget_live(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    lock(&LIVE).retain(|p| *p != pid);
    #[cfg(windows)]
    lock(&KILLERS).retain(|(p, _)| *p != pid);
}

/// [`take_pending`] for the waiter: the claim and the in-flight mark are
/// one step under the pending lock, so an abrupt exit always sees `id` in
/// one list or the other.
/// Returns the guard that clears the in-flight mark when dropped, even if
/// writing the finish panicked.
fn claim_pending(id: Uuid) -> Option<Finishing> {
    let mut p = lock(&PENDING);
    let pos = p.iter().position(|(_, i)| *i == id)?;
    let (audit, _) = p.remove(pos);
    lock(&FINISHING).push((audit, id));
    Some(Finishing(id))
}

/// A finish being written for a task: dropping it clears the mark.
struct Finishing(Uuid);

impl Drop for Finishing {
    fn drop(&mut self) {
        lock(&FINISHING).retain(|(_, i)| *i != self.0);
    }
}

/// True while task `id`'s finish is being written and is not on disk yet:
/// the local row is what an abrupt exit waits for, not the app flush
/// that follows it.
fn finish_unwritten(id: Uuid) -> bool {
    let audit = lock(&FINISHING)
        .iter()
        .find(|(_, i)| *i == id)
        .map(|(a, _)| a.clone());
    audit.is_some_and(|a| FinishReason::of(&a.read_task(id).unwrap_or_default()).is_none())
}

/// True when an abrupt exit ended task `id`: its finish is `interrupted`,
/// whether or not a turn ran and whatever code the engine exited with.
pub fn ended_abruptly(id: Uuid) -> bool {
    lock(&ABRUPT).contains(&id)
}

/// The abrupt exit's close (SIGTERM, SIGHUP, a console close): every task
/// still running is recorded `interrupted` once, and a finish a waiter is
/// writing at that moment is waited for (and reads `interrupted` too).
pub fn finalize_abrupt() {
    finalize_abrupt_where(|_| true, ABRUPT_WAIT);
}

/// The first step of an abrupt exit, before anything else (even the exit
/// log): every task still running or being finished is marked, so a
/// waiter that writes its finish from here on records `interrupted`.
pub fn mark_abrupt() {
    mark_abrupt_where(&|_| true);
}

fn mark_abrupt_where(pick: &dyn Fn(Uuid) -> bool) {
    let pending_now = lock(&PENDING);
    let finishing: Vec<Uuid> = lock(&FINISHING)
        .iter()
        .map(|(_, id)| *id)
        .filter(|id| pick(*id))
        .collect();
    let pending: Vec<Uuid> = pending_now
        .iter()
        .map(|(_, id)| *id)
        .filter(|id| pick(*id))
        .collect();
    lock(&ABRUPT).extend(finishing.into_iter().chain(pending));
}

fn finalize_abrupt_where(pick: impl Fn(Uuid) -> bool, wait: Duration) {
    mark_abrupt_where(&pick);
    finalize_where(&pick, FinishReason::Interrupted);
    let deadline = Instant::now() + wait;
    let unwritten = || {
        let ids: Vec<Uuid> = lock(&FINISHING)
            .iter()
            .map(|(_, id)| *id)
            .filter(|id| pick(*id))
            .collect();
        ids.into_iter().any(finish_unwritten)
    };
    while unwritten() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Drops `id` from the tasks whose finish this view records: a setup
/// launch (the harness's card in the tile) records its own task if the
/// card leads to one and nothing when the card is left, so no exit path
/// of the view (quit, a signal, the quit wait running out) writes a
/// finish row for it. Such a row alone would list an agent named `-`
/// with engine `-` in `govrun agents`.
pub fn forget_pending(id: Uuid) {
    take_pending(id);
}

/// The tasks whose finish is not recorded yet.
pub fn pending_ids() -> Vec<Uuid> {
    lock(&PENDING).iter().map(|(_, id)| *id).collect()
}

/// Appends `TaskFinished` ([`HANGUP_EXIT`]) to the local audit for every
/// launched task whose finish is not recorded. Local writes only, no app
/// flush: this runs on the way out (quit timeout, SIGTERM, console close).
pub fn finalize_pending() {
    finalize_where(&|_| true, FinishReason::Interrupted);
}

/// The exit code recorded for a task the view stopped or left before it
/// exited: 128 + SIGHUP, what the engine exits with once its PTY hangs
/// up or the stop's first signal lands (see [`stopped_exit`]), so every
/// `task_finished` carries a code and the tile's `EXIT` reads the same.
pub const HANGUP_EXIT: i32 = 129;

/// Records, synchronously in the local audit, that the user stopped task
/// `id` (`x`, or quitting with it running), unless its finish is
/// already recorded. The waiter then leaves the record alone.
pub fn record_stopped(id: Uuid) {
    finalize_where(&|i| i == id, FinishReason::StoppedByYou);
}

fn finalize_where(pick: &dyn Fn(Uuid) -> bool, reason: FinishReason) {
    let pending: Vec<(LocalAudit, Uuid)> = {
        let mut all = lock(&PENDING);
        let (take, keep) = std::mem::take(&mut *all)
            .into_iter()
            .partition(|(_, id)| pick(*id));
        *all = keep;
        take
    };
    for (audit, id) in pending {
        // The finish row's `cost_usd` is the task's spend so far (the sum
        // of its `model_call` rows), as every screen and `govrun agents`
        // show it.
        let cost_usd = audit
            .read_task(id)
            .map(|events| model_call_spend(&events))
            .unwrap_or(0.0);
        let _ = audit.append(&Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: id,
            at: Utc::now(),
            kind: EventKind::TaskFinished {
                cost_usd,
                files_changed: 0,
                flags: 0,
                exit_code: Some(HANGUP_EXIT),
                reason: Some(reason),
                error: None,
            },
        });
    }
}

/// A task's spend in dollars: the sum of its `model_call` and `decision`
/// rows' `cost_usd` (finite, positive ones), the figure
/// `task_finished.cost_usd` carries.
pub fn model_call_spend(events: &[Event]) -> f64 {
    events
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::ModelCall { cost_usd, .. } | EventKind::Decision { cost_usd, .. }
                if cost_usd.is_finite() && cost_usd > 0.0 =>
            {
                Some(cost_usd)
            }
            _ => None,
        })
        // An empty f64 sum is -0.0; `+ 0.0` writes a plain 0.0.
        .sum::<f64>()
        + 0.0
}

/// The exit code recorded for a task. A task that exits after govrun
/// sent it a stop signal is recorded as interrupted (128 + SIGHUP), even
/// when the engine traps the signal and exits 0, so it never reads as
/// completed.
pub fn stopped_exit(code: i32, stopped: bool) -> i32 {
    if stopped && code < HANGUP_EXIT {
        HANGUP_EXIT
    } else {
        code
    }
}

/// Where stopping a task stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopState {
    Running,
    /// Stop signals are being sent.
    Stopping,
    /// The engine outlived every stop step.
    Failed,
}

/// The PTY of a task this view launched.
pub struct OwnedPty {
    master: Box<dyn MasterPty + Send>,
    input: SyncSender<Vec<u8>>,
    killer: Option<Box<dyn ChildKiller + Send + Sync>>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pid: Option<u32>,
    exit: Arc<Mutex<Option<i32>>>,
    last_output: Arc<Mutex<Instant>>,
    failed: Arc<AtomicBool>,
    stop: Arc<Mutex<StopState>>,
    waiter: Option<JoinHandle<()>>,
    size: (u16, u16),
}

fn pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// A terminal query a program can wait on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    /// `CSI 6 n`, cursor position.
    Cursor,
    /// `CSI 5 n`, device status.
    Status,
    /// `CSI c` / `CSI 0 c`, primary device attributes.
    Attributes,
}

const QUERIES: [(&[u8], Query); 4] = [
    (b"\x1b[6n", Query::Cursor),
    (b"\x1b[5n", Query::Status),
    (b"\x1b[c", Query::Attributes),
    (b"\x1b[0c", Query::Attributes),
];
/// Bytes kept from the previous read so a query split across reads is seen.
const TAIL: usize = 3;

/// The queries that end inside `chunk`, as (end offset in `chunk`, query),
/// in order. `tail` is the end of the previous read; a query lying wholly
/// inside it was already seen.
pub fn scan_queries(tail: &[u8], chunk: &[u8]) -> Vec<(usize, Query)> {
    let data: Vec<u8> = tail.iter().chain(chunk).copied().collect();
    let mut found = Vec::new();
    for (pat, q) in QUERIES {
        let mut i = 0;
        while let Some(pos) = data[i..].windows(pat.len()).position(|w| w == pat) {
            let end = i + pos + pat.len();
            if end > tail.len() {
                found.push((end - tail.len(), q));
            }
            i += pos + 1;
        }
    }
    found.sort_by_key(|(end, _)| *end);
    found
}

/// The new tail after a read: the last [`TAIL`] bytes seen.
fn next_tail(tail: &[u8], chunk: &[u8]) -> Vec<u8> {
    let data: Vec<u8> = tail.iter().chain(chunk).copied().collect();
    data[data.len().saturating_sub(TAIL)..].to_vec()
}

/// Rows of scrollback each engine screen keeps, for the wheel.
pub const SCROLLBACK_ROWS: usize = 1000;

/// Keeps the scrolled-back view at most one screen up: vt100 moves the
/// view with new output while scrolled, and an offset past the screen's
/// height breaks its row arithmetic.
pub fn clamp_scrollback(parser: &mut vt100::Parser) {
    let rows = usize::from(parser.screen().size().0);
    if parser.screen().scrollback() > rows {
        parser.set_scrollback(rows);
    }
}

/// Feeds one read into the screen, processing it up to each query before
/// answering it so a cursor report carries the position at the query.
/// Returns the replies: at most one cursor report per read (the last
/// position), one status and one attributes reply.
pub fn process_chunk(parser: &mut vt100::Parser, tail: &[u8], chunk: &[u8]) -> Vec<u8> {
    let mut done = 0;
    let (mut cursor, mut status, mut attrs) = (None, false, false);
    for (end, q) in scan_queries(tail, chunk) {
        if end > done {
            parser.process(&chunk[done..end]);
            clamp_scrollback(parser);
            done = end;
        }
        match q {
            Query::Cursor => cursor = Some(parser.screen().cursor_position()),
            Query::Status => status = true,
            Query::Attributes => attrs = true,
        }
    }
    parser.process(&chunk[done..]);
    clamp_scrollback(parser);
    let mut out = Vec::new();
    if let Some((row, col)) = cursor {
        out.extend(format!("\x1b[{};{}R", row + 1, col + 1).into_bytes());
    }
    if status {
        out.extend(b"\x1b[0n");
    }
    if attrs {
        out.extend(b"\x1b[?1;2c");
    }
    out
}

/// Writes queued input to the engine; a slow engine blocks only this thread.
fn writer_loop(mut writer: Box<dyn Write + Send>, rx: Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
            break;
        }
    }
}

/// A task's screen as its waiter sees it on exit: the reader may still be
/// draining the engine's last output.
pub struct ExitScreen {
    parser: Arc<Mutex<vt100::Parser>>,
    reader_done: Arc<AtomicBool>,
}

impl ExitScreen {
    /// The screen's text once the reader has read the engine's last output
    /// (it reached the end of the PTY), waiting at most `limit`.
    pub fn final_contents(&self, limit: Duration) -> String {
        let deadline = Instant::now() + limit;
        while !self.reader_done.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        lock(&self.parser).screen().contents()
    }
}

impl OwnedPty {
    /// Spawns `launch` in a `rows` x `cols` PTY for task `id`. The reader
    /// thread feeds the returned screen and sets `dirty`; the waiter thread
    /// records the exit code, sets `dirty`, then calls `on_exit` with the
    /// code unless the finish was already recorded on another exit path.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        id: Uuid,
        audit: LocalAudit,
        launch: &Launch,
        cwd: &Path,
        rows: u16,
        cols: u16,
        dirty: Arc<AtomicBool>,
        on_exit: impl FnOnce(i32) + Send + 'static,
    ) -> Result<(OwnedPty, Arc<Mutex<vt100::Parser>>), String> {
        Self::spawn_reading(id, audit, launch, cwd, rows, cols, dirty, move |code, _| {
            on_exit(code)
        })
    }

    /// [`OwnedPty::spawn`] whose `on_exit` also gets the task's screen
    /// ([`ExitScreen`]), to read what the engine printed on its way out.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_reading(
        id: Uuid,
        audit: LocalAudit,
        launch: &Launch,
        cwd: &Path,
        rows: u16,
        cols: u16,
        dirty: Arc<AtomicBool>,
        on_exit: impl FnOnce(i32, &ExitScreen) + Send + 'static,
    ) -> Result<(OwnedPty, Arc<Mutex<vt100::Parser>>), String> {
        let size = pty_size(rows, cols);
        let (master, mut child) =
            govrun_engines::spawn_in_pty(launch, cwd, size).map_err(|e| e.to_string())?;
        let killer = child.clone_killer();
        let pid = child.process_id();
        let fail = |e: &dyn std::fmt::Display,
                    child: &mut Box<dyn portable_pty::Child + Send + Sync>| {
            let _ = child.kill();
            let _ = child.wait();
            e.to_string()
        };
        let mut reader = match master.try_clone_reader() {
            Ok(r) => r,
            Err(e) => return Err(fail(&e, &mut child)),
        };
        let writer = match master.take_writer() {
            Ok(w) => w,
            Err(e) => return Err(fail(&e, &mut child)),
        };
        register_pending(audit, id);
        register_live(pid, child.clone_killer());
        let (input, input_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(INPUT_QUEUE);
        std::thread::spawn(move || writer_loop(writer, input_rx));

        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            size.rows,
            size.cols,
            SCROLLBACK_ROWS,
        )));
        let last_output = Arc::new(Mutex::new(Instant::now()));
        let exit = Arc::new(Mutex::new(None));
        let failed = Arc::new(AtomicBool::new(false));
        let reader_done = Arc::new(AtomicBool::new(false));

        {
            let reader_done = reader_done.clone();
            let parser = parser.clone();
            let input = input.clone();
            let last_output = last_output.clone();
            let dirty = dirty.clone();
            let failed = failed.clone();
            std::thread::spawn(move || {
                let body = AssertUnwindSafe(|| {
                    let mut buf = [0u8; 8192];
                    let mut tail = Vec::new();
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let chunk = &buf[..n];
                                let reply = process_chunk(&mut lock(&parser), &tail, chunk);
                                tail = next_tail(&tail, chunk);
                                if !reply.is_empty() {
                                    // Dropped if the engine is not reading.
                                    let _ = input.try_send(reply);
                                }
                                *lock(&last_output) = Instant::now();
                                dirty.store(true, Ordering::Release);
                            }
                        }
                    }
                });
                if catch_unwind(body).is_err() {
                    failed.store(true, Ordering::Release);
                }
                reader_done.store(true, Ordering::Release);
                dirty.store(true, Ordering::Release);
            });
        }

        let stop = Arc::new(Mutex::new(StopState::Running));
        let waiter = {
            let exit = exit.clone();
            let failed = failed.clone();
            let stop = stop.clone();
            let exit_screen = ExitScreen {
                parser: parser.clone(),
                reader_done,
            };
            std::thread::spawn(move || {
                let body = AssertUnwindSafe(|| {
                    let code = match child.wait() {
                        Ok(status) => govrun_engines::exit_code(&status),
                        Err(_) => 1,
                    };
                    forget_live(pid);
                    let code = stopped_exit(code, *lock(&stop) != StopState::Running);
                    *lock(&exit) = Some(code);
                    dirty.store(true, Ordering::Release);
                    if let Some(_finishing) = claim_pending(id) {
                        on_exit(code, &exit_screen);
                    }
                });
                if catch_unwind(body).is_err() {
                    failed.store(true, Ordering::Release);
                }
                dirty.store(true, Ordering::Release);
            })
        };

        Ok((
            OwnedPty {
                master,
                input,
                killer: Some(killer),
                pid,
                exit,
                last_output,
                failed,
                stop,
                waiter: Some(waiter),
                size: (size.rows, size.cols),
            },
            parser,
        ))
    }

    /// Queues input for the task without blocking. False when the queue is
    /// full because the engine is not reading its input; the bytes are
    /// dropped.
    pub fn write(&self, bytes: &[u8]) -> bool {
        !matches!(
            self.input.try_send(bytes.to_vec()),
            Err(TrySendError::Full(_))
        )
    }

    /// Resizes the PTY and the screen when the pane size changed.
    pub fn resize(&mut self, rows: u16, cols: u16, screen: &Mutex<vt100::Parser>) {
        let size = pty_size(rows, cols);
        if (size.rows, size.cols) == self.size {
            return;
        }
        self.size = (size.rows, size.cols);
        let mut parser = lock(screen);
        parser.set_scrollback(0);
        parser.set_size(size.rows, size.cols);
        drop(parser);
        let _ = self.master.resize(size);
    }

    /// Stops the task in the background. On unix the engine's whole process
    /// group gets SIGHUP, then SIGTERM after [`STOP_STEP`], then SIGKILL
    /// after another; on Windows the process is terminated. The state reads
    /// [`StopState::Failed`] if the engine outlives all of it.
    pub fn stop(&mut self) {
        if self.exit_code().is_some() || *lock(&self.stop) != StopState::Running {
            return;
        }
        *lock(&self.stop) = StopState::Stopping;
        let exit = self.exit.clone();
        let stop = self.stop.clone();
        let exited = move |within: Duration| {
            let deadline = Instant::now() + within;
            while Instant::now() < deadline {
                if lock(&exit).is_some() {
                    return true;
                }
                std::thread::sleep(STOP_POLL);
            }
            lock(&exit).is_some()
        };
        #[cfg(unix)]
        if let Some(pid) = self.pid.and_then(|p| libc::pid_t::try_from(p).ok()) {
            std::thread::spawn(move || {
                for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGKILL] {
                    // SAFETY: killpg only sends a signal. The engine is a
                    // session leader (portable-pty calls setsid), so its
                    // process group id is its pid.
                    unsafe {
                        libc::killpg(pid, sig);
                    }
                    if exited(STOP_STEP) {
                        return;
                    }
                }
                *lock(&stop) = StopState::Failed;
            });
            return;
        }
        let killer = self.killer.take();
        std::thread::spawn(move || {
            if let Some(mut k) = killer {
                let _ = k.kill();
            }
            if !exited(STOP_STEP * 3) {
                *lock(&stop) = StopState::Failed;
            }
        });
    }

    /// Where stopping stands.
    pub fn stop_state(&self) -> StopState {
        *lock(&self.stop)
    }

    /// The exit code, once the child exited.
    pub fn exit_code(&self) -> Option<i32> {
        *lock(&self.exit)
    }

    /// True when the reader or waiter thread panicked.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// How long since the task last wrote output.
    pub fn quiet_for(&self) -> Duration {
        lock(&self.last_output).elapsed()
    }

    /// True once the waiter finished (or there is none).
    pub fn finish_recorded(&self) -> bool {
        self.waiter.as_ref().is_none_or(|w| w.is_finished())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_records_stopped_by_you_once() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let id = Uuid::new_v4();
        register_pending(audit.clone(), id);
        record_stopped(id);
        assert!(!take_pending(id), "the waiter leaves the record alone");
        record_stopped(id);
        let evs = audit.read_task(id).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(FinishReason::of(&evs), Some(FinishReason::StoppedByYou));
        assert!(matches!(
            evs[0].kind,
            EventKind::TaskFinished {
                exit_code: Some(HANGUP_EXIT),
                ..
            }
        ));
    }

    #[test]
    fn the_finish_row_carries_the_sum_of_the_model_calls() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let id = Uuid::new_v4();
        for cost in [0.00042, 0.00074, f64::NAN, -1.0] {
            audit
                .append(&Event {
                    prev: None,
                    id: Uuid::new_v4(),
                    task_id: id,
                    at: Utc::now(),
                    kind: EventKind::ModelCall {
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        provider: "p".into(),
                        route: None,
                        model: "m".into(),
                        input_tokens: 1,
                        output_tokens: 1,
                        cost_usd: cost,
                        latency_ms: 1,
                        context_files: vec![],
                    },
                })
                .unwrap();
        }
        register_pending(audit.clone(), id);
        record_stopped(id);
        let evs = audit.read_task(id).unwrap();
        let finished = evs
            .iter()
            .rev()
            .find_map(|e| match e.kind {
                EventKind::TaskFinished { cost_usd, .. } => Some(cost_usd),
                _ => None,
            })
            .expect("finish row");
        assert!((finished - 0.00116).abs() < 1e-9, "{finished}");
        assert_eq!(model_call_spend(&evs), finished);
        // The same text the exit line and `govrun agents` print.
        assert_eq!(govrun_core::money::usd_text_f64(finished), "$0.0012");
    }

    #[test]
    fn a_stopped_task_never_records_a_clean_exit() {
        assert_eq!(stopped_exit(0, true), 129);
        assert_eq!(stopped_exit(1, true), 129);
        assert_eq!(stopped_exit(143, true), 143);
        assert_eq!(stopped_exit(0, false), 0);
        assert_eq!(stopped_exit(2, false), 2);
    }

    #[test]
    fn queries_are_answered_at_their_cursor_position() {
        let mut p = vt100::Parser::new(10, 40, 0);
        let reply = process_chunk(&mut p, &[], b"ab\x1b[6ncd");
        assert_eq!(reply, b"\x1b[1;3R");
        let mut p = vt100::Parser::new(10, 40, 0);
        assert_eq!(process_chunk(&mut p, &[], b"\x1b[c"), b"\x1b[?1;2c");
        assert!(process_chunk(&mut p, &[], b"\x1b[2J\x1b[H plain").is_empty());
    }

    #[test]
    fn cursor_reports_are_coalesced_per_read() {
        let mut p = vt100::Parser::new(10, 40, 0);
        let reply = process_chunk(&mut p, &[], b"\x1b[6nxy\x1b[6n");
        assert_eq!(reply, b"\x1b[1;3R");
    }

    #[test]
    fn a_query_split_across_reads_is_seen_once() {
        let first = b"hello\x1b[";
        let second = b"6nrest";
        assert!(scan_queries(&[], first).is_empty());
        let tail = next_tail(&[], first);
        assert_eq!(scan_queries(&tail, second), vec![(2, Query::Cursor)]);
        // A query already seen in the tail is not reported again.
        let tail = next_tail(&[], b"\x1b[c");
        assert!(scan_queries(&tail, b"zz").is_empty());
    }

    #[test]
    fn the_abrupt_mark_lands_before_any_row_for_running_and_finishing_tasks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        register_pending(audit.clone(), a);
        register_pending(audit.clone(), b);
        // b's waiter has claimed its finish and not written it yet.
        let claimed = claim_pending(b).expect("claimed");
        assert!(!ended_abruptly(a) && !ended_abruptly(b));
        mark_abrupt_where(&|id| id == a || id == b);
        // Both read `interrupted` from now on, before any row is written.
        assert!(ended_abruptly(a) && ended_abruptly(b));
        assert!(audit.read_task(a).expect("read").is_empty());
        assert!(audit.read_task(b).expect("read").is_empty());
        drop(claimed);
        finalize_where(&|id| id == a, FinishReason::Interrupted);
    }

    #[test]
    fn an_abrupt_exit_waits_for_the_local_row_only_and_a_panic_clears_the_mark() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        // The row is on disk; the app flush after it is still running.
        let c = Uuid::new_v4();
        register_pending(audit.clone(), c);
        let flushing = claim_pending(c).expect("claimed");
        let _ = audit.append(&Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: c,
            at: Utc::now(),
            kind: EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: Some(0),
                reason: Some(FinishReason::Completed),
                error: None,
            },
        });
        let started = Instant::now();
        finalize_abrupt_where(|id| id == c, Duration::from_secs(5));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "no wait for the flush"
        );
        drop(flushing);
        // A panic while writing the finish still clears the mark.
        let d = Uuid::new_v4();
        register_pending(audit.clone(), d);
        let r = std::panic::catch_unwind(|| {
            let _finishing = claim_pending(d).expect("claimed");
            panic!("writing the finish");
        });
        assert!(r.is_err());
        assert!(!lock(&FINISHING).iter().any(|(_, i)| *i == d));
    }

    #[test]
    fn a_decision_call_is_spend_beside_the_model_calls() {
        let row = |kind| Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::nil(),
            at: Utc::now(),
            kind,
        };
        let evs = [
            row(EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "anthropic".into(),
                model: "claude-haiku-4-5".into(),
                input_tokens: 10,
                output_tokens: 1,
                cost_usd: 0.5,
                latency_ms: 1,
                context_files: vec![],
                route: None,
            }),
            row(EventKind::Decision {
                model: "jev-latest".into(),
                route: "typesafe systemone".into(),
                question_ids: vec![],
                answers: vec![],
                input_tokens: 10,
                output_tokens: 0,
                cost_usd: 0.25,
                cost_unknown: false,
                latency_ms: 1,
                purpose: "decision test".into(),
            }),
        ];
        assert!((model_call_spend(&evs) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn an_interrupted_run_with_no_priced_call_records_a_plain_zero() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let id = Uuid::new_v4();
        assert!(model_call_spend(&[]).is_sign_positive());
        register_pending(audit.clone(), id);
        finalize_where(&|i| i == id, FinishReason::Interrupted);
        let text = std::fs::read_to_string(audit.task_file(id)).expect("row");
        assert!(text.contains("\"cost_usd\":0.0"), "{text}");
        assert!(!text.contains("-0.0"), "{text}");
    }

    #[test]
    fn finalize_records_only_unfinished_tasks_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        register_pending(audit.clone(), a);
        register_pending(audit.clone(), b);
        assert!(take_pending(a));
        finalize_where(&|id| id == a || id == b, FinishReason::Interrupted);
        assert!(!take_pending(b));
        assert!(audit.read_task(a).expect("read").is_empty());
        let evs = audit.read_task(b).expect("read");
        assert_eq!(evs.len(), 1);
        assert!(matches!(
            evs[0].kind,
            EventKind::TaskFinished {
                exit_code: Some(HANGUP_EXIT),
                reason: Some(FinishReason::Interrupted),
                ..
            }
        ));
    }
}

#[cfg(all(test, unix))]
mod pty_tests {
    use super::*;
    use govrun_core::Visibility;

    fn sh(script: &str) -> Launch {
        Launch {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            visibility: Visibility::Process,
            notices: Vec::new(),
        }
    }

    /// Waits up to 10 s for the shell's `ready` line: its traps are set.
    fn wait_ready(screen: &Arc<Mutex<vt100::Parser>>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !lock(screen).screen().contents().contains("ready") {
            assert!(Instant::now() < deadline, "the shell never got ready");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn echo_reaches_the_screen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let dirty = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let (pty, screen) = OwnedPty::spawn(
            Uuid::new_v4(),
            audit,
            &sh("echo hi"),
            &std::env::temp_dir(),
            10,
            40,
            dirty,
            move |c| {
                let _ = tx.send(c);
            },
        )
        .expect("spawn");
        let code = rx.recv_timeout(Duration::from_secs(10)).expect("exit");
        assert_eq!(code, 0);
        assert_eq!(pty.exit_code(), Some(0));
        // The reader may still be draining the last chunk.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !lock(&screen).screen().contents().contains("hi") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(lock(&screen).screen().contents().contains("hi"));
    }

    #[test]
    fn an_abrupt_exit_records_interrupted_once_with_or_without_a_turn() {
        // The finish the view's waiter writes, as `App::launch` does.
        let spawn = |audit: &LocalAudit, id: Uuid, release: Option<Receiver<()>>| {
            let writer = audit.clone();
            OwnedPty::spawn(
                id,
                audit.clone(),
                &sh("trap 'exit 0' TERM; echo ready; while :; do sleep 0.05; done"),
                &std::env::temp_dir(),
                10,
                40,
                Arc::new(AtomicBool::new(false)),
                move |code| {
                    if let Some(rx) = release {
                        let _ = rx.recv_timeout(Duration::from_secs(5));
                    }
                    let reason = if ended_abruptly(id) {
                        FinishReason::Interrupted
                    } else {
                        FinishReason::from_exit_code(Some(code))
                    };
                    let _ = writer.append(&Event {
                        prev: None,
                        id: Uuid::new_v4(),
                        task_id: id,
                        at: Utc::now(),
                        kind: EventKind::TaskFinished {
                            cost_usd: 0.0,
                            files_changed: 0,
                            flags: 0,
                            exit_code: Some(code),
                            reason: Some(reason),
                            error: None,
                        },
                    });
                },
            )
            .expect("spawn")
        };
        let finishes = |audit: &LocalAudit, id: Uuid| -> Vec<Option<FinishReason>> {
            audit
                .read_task(id)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|e| match e.kind {
                    EventKind::TaskFinished { reason, .. } => Some(reason),
                    _ => None,
                })
                .collect()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");

        // Only the view is killed: the running task is closed at once.
        let a = Uuid::new_v4();
        let (mut pa, sa) = spawn(&audit, a, None);
        wait_ready(&sa);
        finalize_abrupt_where(|id| id == a, Duration::from_secs(5));
        assert_eq!(finishes(&audit, a), [Some(FinishReason::Interrupted)]);
        pa.stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pa.finish_recorded() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            finishes(&audit, a),
            [Some(FinishReason::Interrupted)],
            "once"
        );

        // The harness is killed too and exits 0 first (no turn ran): its
        // waiter is writing the finish when the view's signal lands. The
        // abrupt exit waits for it, and it reads `interrupted`.
        let b = Uuid::new_v4();
        let (tx, rx) = std::sync::mpsc::channel();
        let (pb, sb) = spawn(&audit, b, Some(rx));
        wait_ready(&sb);
        let pid = libc::pid_t::try_from(pb.pid.expect("pid")).expect("pid");
        // SAFETY: kill only sends a signal, to the child this test spawned.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !lock(&FINISHING).iter().any(|(_, i)| *i == b) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            lock(&FINISHING).iter().any(|(_, i)| *i == b),
            "the waiter claimed it"
        );
        let abrupt = std::thread::spawn(move || {
            finalize_abrupt_where(|id| id == b, Duration::from_secs(10))
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!abrupt.is_finished(), "the abrupt exit waits for the row");
        tx.send(()).expect("release");
        abrupt.join().expect("join");
        assert_eq!(finishes(&audit, b), [Some(FinishReason::Interrupted)]);
    }

    #[test]
    fn stop_signals_the_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let dirty = Arc::new(AtomicBool::new(false));
        // The shell ignores SIGHUP, so the stop has to escalate to SIGTERM.
        let (mut pty, screen) = OwnedPty::spawn(
            Uuid::new_v4(),
            audit,
            &sh("trap '' HUP; echo ready; sleep 30 & wait"),
            &std::env::temp_dir(),
            10,
            40,
            dirty,
            |_| {},
        )
        .expect("spawn");
        wait_ready(&screen);
        pty.stop();
        assert_eq!(pty.stop_state(), StopState::Stopping);
        let deadline = Instant::now() + Duration::from_secs(30);
        while pty.exit_code().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(pty.exit_code(), Some(128 + libc::SIGTERM));
        assert_ne!(pty.stop_state(), StopState::Failed);
    }
}
