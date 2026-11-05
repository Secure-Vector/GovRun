//! Closing the terminal ends the session. A hang-up (the window closed,
//! the launcher that ran this tile went) or a TERM ends the session the
//! clean way in the harness's loop: jobs and children stopped, the log and
//! audit flushed, the receipt written, the lock and the socket removed,
//! exit 0. [`EndWatch`] makes sure of it within [`END_LIMIT`] even when
//! the loop is stuck (a write to a terminal nobody reads): past
//! [`FORCE_AT`] it removes the lock and the socket itself, stops the jobs
//! and the session's children, and ends the process with 0. SIGINT is
//! not watched: Ctrl-C keeps stopping the turn.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_tools::tools::job::Jobs;

/// The most a hang-up or a TERM takes to end the session.
pub const END_LIMIT: Duration = Duration::from_secs(3);
/// When the watch stops waiting for the clean end and ends it itself.
pub const FORCE_AT: Duration = Duration::from_millis(2400);
/// The exit-log words of an end the watch forced (the clean end was not
/// done by [`FORCE_AT`]).
pub const FORCED_LINE: &str = "session end forced by the end watch";
/// The jobs' grace on a signalled end (against five on `/quit`).
pub const JOB_GRACE: Duration = Duration::from_millis(700);
/// How long the agent's worker gets to hand back on a signalled end.
pub const WORKER_LIMIT: Duration = Duration::from_millis(1000);

#[derive(Default)]
struct Shared {
    /// Screens attached besides the harness's own terminal: a hang-up
    /// then only loses the local terminal.
    others: AtomicUsize,
    /// The clean end finished; the process is on its way out.
    done: AtomicBool,
    /// The clean end began (Windows: the console is closing).
    ending: AtomicBool,
    /// The session's socket and the file identity it had when set.
    socket: Mutex<Option<(PathBuf, Option<FileId>)>>,
    jobs: Mutex<Option<Jobs>>,
    /// The exit log a forced end leaves its line in.
    log: Option<PathBuf>,
}

/// Watches for the hang-up and the TERM that end the session (see the
/// module doc).
#[derive(Clone)]
pub struct EndWatch(Arc<Shared>);

impl EndWatch {
    /// Starts watching, with the session's jobs; a forced end appends a
    /// line to `log` (the audit folder's exit log).
    pub fn arm(jobs: Jobs, log: Option<PathBuf>) -> EndWatch {
        // The exit log is there from the start, so a forced end's line has
        // a known home and its absence reads as a clean end.
        if let Some(p) = &log {
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p);
        }
        let shared = Arc::new(Shared {
            log,
            ..Shared::default()
        });
        *lock(&shared.jobs) = Some(jobs);
        let w = EndWatch(shared);
        #[cfg(unix)]
        w.watch_signals();
        #[cfg(windows)]
        w.watch_console();
        w
    }

    /// The screens attached besides the local terminal, as the loop saw
    /// them last.
    pub fn set_others(&self, n: usize) {
        self.0.others.store(n, Ordering::Relaxed);
    }

    /// The session's socket now (`None`: none).
    pub fn set_socket(&self, path: Option<PathBuf>) {
        let mut s = lock(&self.0.socket);
        if s.as_ref().map(|(p, _)| p) != path.as_ref() {
            *s = path.map(|p| {
                let id = file_id(&p);
                (p, id)
            });
        }
    }

    /// Removes the session's socket, only while the path is still the
    /// file it was when set (never a newer session's socket there now).
    /// Never waits on the loop.
    fn remove_socket(&self) {
        if let Ok(s) = self.0.socket.try_lock()
            && let Some((p, Some(id))) = s.as_ref()
            && file_id(p).as_ref() == Some(id)
        {
            let _ = std::fs::remove_file(p);
        }
    }

    /// True once the console began to close (Windows): the loop ends the
    /// session.
    pub fn ending(&self) -> bool {
        self.0.ending.load(Ordering::Acquire)
    }

    /// The clean end is done: the watch lets the process exit on its own.
    pub fn finished(&self) {
        self.0.done.store(true, Ordering::Release);
    }

    #[cfg(unix)]
    fn watch_signals(&self) {
        let hup = Arc::new(AtomicBool::new(false));
        let term = Arc::new(AtomicBool::new(false));
        let _ = signal_hook::flag::register(signal_hook::consts::SIGHUP, hup.clone());
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, term.clone());
        let me = self.clone();
        let _ = std::thread::Builder::new()
            .name("govrun-end-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(50));
                    if me.0.done.load(Ordering::Acquire) {
                        return;
                    }
                    let hung_up = hup.swap(false, Ordering::AcqRel)
                        && me.0.others.load(Ordering::Relaxed) == 0;
                    if hung_up || term.load(Ordering::Acquire) {
                        break;
                    }
                }
                me.0.ending.store(true, Ordering::Release);
                if !me.wait_done(FORCE_AT) {
                    me.force();
                    // SAFETY: _exit ends the process at once; nothing runs
                    // after it.
                    unsafe { libc::_exit(0) };
                }
            });
    }

    #[cfg(windows)]
    fn watch_console(&self) {
        let me = self.clone();
        govrun_engines::console_close::on_close(Box::new(move || {
            me.0.ending.store(true, Ordering::Release);
            if !me.wait_done(FORCE_AT) {
                me.force();
            }
        }));
    }

    /// Waits up to `limit` for [`EndWatch::finished`].
    fn wait_done(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            if self.0.done.load(Ordering::Acquire) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.0.done.load(Ordering::Acquire)
    }

    /// The exit-log line of a forced end.
    fn log_forced(&self) {
        if let Some(p) = &self.0.log
            && let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
        {
            use std::io::Write as _;
            let _ = writeln!(
                f,
                "{} harness: {FORCED_LINE}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
            );
        }
    }

    /// The end the loop could not finish in time, from this thread: the
    /// lock files and the socket go first (they are what a resume needs),
    /// then the jobs and the children are stopped, on a helper thread
    /// given what is left of [`END_LIMIT`].
    fn force(&self) {
        govrun_agent::session::release_held_locks();
        self.log_forced();
        self.remove_socket();
        let jobs = self.0.jobs.try_lock().ok().and_then(|j| j.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("govrun-end-force".into())
            .spawn(move || {
                if let Some(j) = jobs {
                    j.stop_all_within(Duration::from_millis(200));
                }
                govrun_core::children::end_all(Duration::from_millis(100));
                let _ = tx.send(());
            });
        let _ = rx.recv_timeout(END_LIMIT.saturating_sub(FORCE_AT) - Duration::from_millis(100));
    }
}

/// A file's device and inode (unix); none elsewhere.
type FileId = (u64, u64);

fn file_id(p: &std::path::Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(p)
            .ok()
            .map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        None
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the terminal's input says within a wait ([`wait_tty`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tty {
    /// Input is waiting.
    Ready,
    /// Nothing within the wait.
    Idle,
    /// The terminal hung up (its window closed): nothing more is written
    /// to it.
    HungUp,
}

/// Waits up to `limit` on the terminal's input (standard input when it is
/// a terminal). `None` when that cannot be told here (Windows, or input
/// that is not a terminal): the caller waits as before. A hung-up
/// terminal is seen at once, where a read of it would spin.
pub fn wait_tty(limit: Duration) -> Option<Tty> {
    #[cfg(unix)]
    {
        // SAFETY: isatty only inspects the descriptor.
        if unsafe { libc::isatty(0) } != 1 {
            return None;
        }
        let mut p = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = libc::c_int::try_from(limit.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: one pollfd, valid for the call.
        let n = unsafe { libc::poll(&mut p, 1, ms) };
        if n < 0 {
            return Some(Tty::Idle);
        }
        classify(p.revents)
    }
    #[cfg(not(unix))]
    {
        let _ = limit;
        None
    }
}

/// What poll's `revents` on the terminal say: POLLNVAL (no such
/// descriptor) cannot tell anything, it is never a hang-up.
#[cfg(unix)]
fn classify(revents: libc::c_short) -> Option<Tty> {
    if revents & libc::POLLNVAL != 0 {
        return None;
    }
    if revents & (libc::POLLHUP | libc::POLLERR) != 0 {
        return Some(Tty::HungUp);
    }
    Some(if revents & libc::POLLIN != 0 {
        Tty::Ready
    } else {
        Tty::Idle
    })
}

/// False once the terminal hung up (unix); true when it cannot be told.
pub fn tty_open() -> bool {
    wait_tty(Duration::ZERO) != Some(Tty::HungUp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare() -> EndWatch {
        EndWatch(Arc::new(Shared::default()))
    }

    #[cfg(unix)]
    #[test]
    fn poll_bits_read_as_the_terminal_state() {
        assert_eq!(classify(libc::POLLNVAL), None);
        assert_eq!(classify(libc::POLLNVAL | libc::POLLHUP), None);
        assert_eq!(classify(libc::POLLHUP | libc::POLLIN), Some(Tty::HungUp));
        assert_eq!(classify(libc::POLLERR), Some(Tty::HungUp));
        assert_eq!(classify(libc::POLLIN), Some(Tty::Ready));
        assert_eq!(classify(0), Some(Tty::Idle));
    }

    #[cfg(unix)]
    #[test]
    fn a_forced_end_never_removes_a_newer_socket_at_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.sock");
        std::fs::write(&p, "old").unwrap();
        let w = bare();
        w.set_socket(Some(p.clone()));
        // Another session's socket now at the path: a new file moved in.
        let newer = dir.path().join("newer");
        std::fs::write(&newer, "new").unwrap();
        std::fs::rename(&newer, &p).unwrap();
        w.remove_socket();
        assert!(p.exists(), "the newer socket stays");
        // Its own file goes.
        w.set_socket(None);
        w.set_socket(Some(p.clone()));
        w.remove_socket();
        assert!(!p.exists());
    }

    #[test]
    fn a_cleared_socket_is_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.sock");
        std::fs::write(&p, "x").unwrap();
        let w = bare();
        w.set_socket(Some(p.clone()));
        w.set_socket(None);
        w.remove_socket();
        assert!(p.exists());
    }

    #[test]
    fn a_forced_end_leaves_its_line_in_the_exit_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join(govrun_audit::EXIT_LOG);
        let w = EndWatch(Arc::new(Shared {
            log: Some(log.clone()),
            ..Shared::default()
        }));
        w.log_forced();
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains(FORCED_LINE), "{text}");
    }
}
