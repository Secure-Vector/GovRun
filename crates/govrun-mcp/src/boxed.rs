//! A boxed child process: cleared environment plus an allowlist (values
//! from the user's environment, never written anywhere), its own process
//! group, the workspace as its folder. Dropping a [`Boxed`] kills the
//! whole group.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use govrun_core::ext::{BASE_ENV, expand_home, valid_env_name};

/// What to start.
pub struct BoxSpec<'a> {
    /// The program and its arguments (a leading `~/` is expanded).
    pub argv: &'a [String],
    /// Extra variable names passed from the parent's environment.
    pub env: &'a [String],
    /// The working folder: the workspace.
    pub cwd: &'a Path,
}

/// The command for `spec`, with piped stdin and stdout, and stderr piped
/// or dropped.
pub fn command(spec: &BoxSpec<'_>, stderr: bool) -> std::io::Result<Command> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Some((program, args)) = spec.argv.split_first() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "no command",
        ));
    };
    let mut cmd = Command::new(expand_home(program, home.as_deref()));
    cmd.args(args.iter().map(|a| expand_home(a, home.as_deref())));
    cmd.current_dir(spec.cwd)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    for name in BASE_ENV
        .iter()
        .map(|s| s.to_string())
        .chain(spec.env.iter().filter(|n| valid_env_name(n)).cloned())
    {
        if let Some(v) = std::env::var_os(&name) {
            cmd.env(&name, v);
        }
    }
    cmd.env(govrun_core::ext::SESSION_MARKER, "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group, so a kill reaches every descendant.
        cmd.process_group(0);
    }
    Ok(cmd)
}

/// A started child; dropping it kills its process group.
pub struct Boxed {
    pub child: Child,
    done: bool,
}

impl Boxed {
    pub fn spawn(spec: &BoxSpec<'_>, stderr: bool) -> std::io::Result<Boxed> {
        let mut cmd = command(spec, stderr)?;
        let child = {
            let _spawning = govrun_core::spawnlock::spawning();
            cmd.spawn()?
        };
        // Tracked until reaped: a session ended by a hang-up ends it too.
        govrun_core::children::track(child.id());
        Ok(Boxed { child, done: false })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Kills the child and everything it started, then reaps it.
    pub fn kill(&mut self) {
        if self.done {
            return;
        }
        #[cfg(unix)]
        if let Ok(pgid) = i32::try_from(self.child.id()) {
            // SAFETY: kill(2) with a negative pid signals the process group
            // the child leads (started with process_group(0)); the leader
            // is not reaped yet, so the id is still ours.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        govrun_core::children::untrack(self.child.id());
        self.done = true;
    }

    /// The exit code once the child ended, waiting at most `timeout`
    /// (or until `stop` is set). `None` on timeout or stop (the child
    /// still runs). When it ended, whatever it left in its process group
    /// is killed before the leader is reaped, so the group id is still
    /// its own.
    pub fn wait_for(
        &mut self,
        timeout: Duration,
        stop: Option<&AtomicBool>,
    ) -> Option<Option<i32>> {
        let until = Instant::now() + timeout;
        loop {
            #[cfg(unix)]
            let ended = exited_unreaped(self.child.id());
            #[cfg(not(unix))]
            let ended = false;
            if ended {
                self.kill_group();
            }
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    govrun_core::children::untrack(self.child.id());
                    self.done = true;
                    return Some(status.code());
                }
                Ok(None)
                    if Instant::now() < until
                        && !stop.is_some_and(|s| s.load(Ordering::Relaxed)) =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(None) => return None,
                Err(_) => {
                    govrun_core::children::untrack(self.child.id());
                    self.done = true;
                    return Some(None);
                }
            }
        }
    }

    /// Signals the child's whole process group (the leader not reaped).
    fn kill_group(&self) {
        #[cfg(unix)]
        if let Ok(pgid) = i32::try_from(self.child.id()) {
            // SAFETY: kill(2) on the group the unreaped child leads.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

/// True when child `pid` has exited and is not reaped yet (waitid with
/// WNOWAIT leaves it for `try_wait`).
#[cfg(unix)]
fn exited_unreaped(pid: u32) -> bool {
    let pid = libc::id_t::from(pid);
    // SAFETY: a zeroed siginfo_t is a valid out-parameter for waitid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid on our own child, not reaping it (WNOWAIT).
    let r = unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    #[cfg(target_os = "linux")]
    // SAFETY: filled in by waitid above.
    let who = unsafe { info.si_pid() };
    #[cfg(not(target_os = "linux"))]
    let who = info.si_pid;
    r == 0 && who != 0
}

impl Drop for Boxed {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What a run to completion gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    /// `None` when it was killed (timeout) or ended by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub elapsed: Duration,
}

/// The most of stdout or stderr kept from a run.
const RUN_CAP: usize = 64 * 1024;

/// Runs `spec` with `input` on stdin, to completion or `timeout`. Output
/// past 64 KiB per stream is dropped. Errors only when it cannot start.
pub fn run_once(spec: &BoxSpec<'_>, input: &[u8], timeout: Duration) -> std::io::Result<RunResult> {
    run_until(spec, input, timeout, None)
}

/// How long the pipes are read after the child ended: a descendant that
/// left the group (`setsid`) and keeps them open is not waited for.
const PIPE_GRACE: Duration = Duration::from_millis(300);

/// [`run_once`], stopped early (killed, reported as a timeout) when
/// `stop` is set. The process group is killed whatever the outcome, and
/// the output read until [`PIPE_GRACE`] after the end.
pub fn run_until(
    spec: &BoxSpec<'_>,
    input: &[u8],
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> std::io::Result<RunResult> {
    let started = Instant::now();
    let mut b = Boxed::spawn(spec, true)?;
    let stdin = b.child.stdin.take();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(mut s) = stdin {
            // A hook that never reads stdin closes the pipe: fine.
            let _ = s.write_all(&input);
        }
    });
    let out = reader(b.child.stdout.take());
    let err = reader(b.child.stderr.take());
    let code = b.wait_for(timeout, stop);
    let timed_out = code.is_none();
    // Whatever happened, nothing it started stays behind.
    b.kill();
    let grace = Instant::now() + PIPE_GRACE;
    let stdout = out
        .recv_timeout(grace.saturating_duration_since(Instant::now()))
        .unwrap_or_default();
    let stderr = err
        .recv_timeout(grace.saturating_duration_since(Instant::now()))
        .unwrap_or_default();
    drop(writer);
    Ok(RunResult {
        code: code.flatten(),
        stdout,
        stderr,
        timed_out,
        elapsed: started.elapsed(),
    })
}

fn reader<R: Read + Send + 'static>(src: Option<R>) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Some(mut src) = src else {
            let _ = tx.send(String::new());
            return;
        };
        let mut kept = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match src.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = RUN_CAP.saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&kept).into_owned());
    });
    rx
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), script.into()]
    }

    #[test]
    fn the_environment_is_cleared_except_the_allowlist() {
        // SAFETY: test-only; no other test reads these names.
        unsafe {
            std::env::set_var("GOVRUN_MCP_TEST_SECRET", "s3cret");
            std::env::set_var("GOVRUN_MCP_TEST_LISTED", "listed");
        }
        let dir = tempfile::tempdir().unwrap();
        let argv = sh("env; pwd");
        let env = vec!["GOVRUN_MCP_TEST_LISTED".to_string()];
        let spec = BoxSpec {
            argv: &argv,
            env: &env,
            cwd: dir.path(),
        };
        let r = run_once(&spec, b"", Duration::from_secs(5)).unwrap();
        assert_eq!(r.code, Some(0));
        assert!(!r.stdout.contains("s3cret"), "{}", r.stdout);
        assert!(r.stdout.contains("GOVRUN_MCP_TEST_LISTED=listed"));
        assert!(r.stdout.contains("PATH="));
        assert!(r.stdout.contains("GOVRUN_IN_SESSION=1"));
        let cwd = dir.path().canonicalize().unwrap();
        assert!(
            r.stdout.contains(&cwd.display().to_string()),
            "{}",
            r.stdout
        );
    }

    #[test]
    fn a_hanging_child_and_its_descendants_are_killed_at_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let argv = sh("sleep 30 & echo $!; wait");
        let spec = BoxSpec {
            argv: &argv,
            env: &[],
            cwd: dir.path(),
        };
        // 2 s: time for a loaded host to start the shell and print the
        // pid, still far short of the grandchild's 30 s.
        let r = run_once(&spec, b"", Duration::from_secs(2)).unwrap();
        assert!(r.timed_out);
        assert_eq!(r.code, None);
        let pid: i32 = r.stdout.trim().parse().unwrap();
        // The kill lands at once; its reaping by init may lag: up to 10 s.
        let end = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks existence.
        while unsafe { libc::kill(pid, 0) == 0 } && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: signal 0 only checks existence.
        let alive = unsafe { libc::kill(pid, 0) == 0 };
        assert!(!alive, "the grandchild outlived the timeout");
    }

    #[test]
    fn a_child_that_exits_leaving_a_sleeper_returns_at_once() {
        let dir = tempfile::tempdir().unwrap();
        for script in ["sleep 999 & exit 0", "setsid sleep 999 & exit 0"] {
            let argv = sh(script);
            let spec = BoxSpec {
                argv: &argv,
                env: &[],
                cwd: dir.path(),
            };
            // Well short of both the 60 s timeout and the sleeper.
            let t = Instant::now();
            let r = run_once(&spec, b"", Duration::from_secs(60)).unwrap();
            assert!(
                t.elapsed() < Duration::from_secs(20),
                "{script}: {:?}",
                t.elapsed()
            );
            assert!(!r.timed_out);
        }
    }

    #[test]
    fn a_stop_ends_a_running_child() {
        let dir = tempfile::tempdir().unwrap();
        let argv = sh("sleep 300");
        let spec = BoxSpec {
            argv: &argv,
            env: &[],
            cwd: dir.path(),
        };
        let stop = AtomicBool::new(true);
        // The stop, not the 600 s timeout or the child's end: within 10 s.
        let t = Instant::now();
        let r = run_until(&spec, b"", Duration::from_secs(600), Some(&stop)).unwrap();
        assert!(r.timed_out && t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn stdin_reaches_the_child_and_the_exit_code_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let argv = sh("cat; echo why >&2; exit 2");
        let spec = BoxSpec {
            argv: &argv,
            env: &[],
            cwd: dir.path(),
        };
        let r = run_once(&spec, b"{\"a\":1}", Duration::from_secs(5)).unwrap();
        assert_eq!(r.code, Some(2));
        assert_eq!(r.stdout, "{\"a\":1}");
        assert_eq!(r.stderr.trim(), "why");
    }
}
