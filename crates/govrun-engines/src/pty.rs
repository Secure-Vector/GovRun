//! Running a launched harness under a pseudo-terminal (a ConPTY on
//! Windows).

use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use govrun_core::{Error, Result};
use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};

use crate::launch::Launch;

const POLL: Duration = Duration::from_millis(250);
/// How long to keep draining output after the child exits, in case a
/// grandchild still holds the terminal open.
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);
/// How long to wait for the child to exit once its terminal has closed,
/// before killing it.
const EXIT_AFTER_CLOSE: Duration = Duration::from_secs(5);
const WAIT_STEP: Duration = Duration::from_millis(50);

type ChildBox = Box<dyn Child + Send + Sync>;

fn pty_err(e: impl std::fmt::Display) -> Error {
    Error::Io(std::io::Error::other(e.to_string()))
}

/// The current terminal size, or 80x24 when there is no terminal.
fn terminal_size() -> PtySize {
    let (cols, rows) = match crossterm::terminal::size() {
        Ok((c, r)) if c > 0 && r > 0 => (c, r),
        _ => (80, 24),
    };
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Puts the parent terminal in raw mode for its lifetime, and always
/// restores it on drop, including on error paths.
struct RawModeGuard {
    enabled: bool,
    /// The console input mode from before raw mode, restored last.
    #[cfg(windows)]
    console: Option<win_console::Saved>,
}

impl RawModeGuard {
    fn new() -> RawModeGuard {
        if !std::io::stdin().is_terminal() {
            return RawModeGuard {
                enabled: false,
                #[cfg(windows)]
                console: None,
            };
        }
        #[cfg(windows)]
        let console = win_console::save();
        let enabled = crossterm::terminal::enable_raw_mode().is_ok();
        #[cfg(windows)]
        if enabled {
            win_console::enable_vt();
        }
        RawModeGuard {
            enabled,
            #[cfg(windows)]
            console,
        }
    }
}

/// On Windows the ConPTY speaks VT sequences both ways: keys must reach it
/// as VT input and its output must be interpreted, not printed.
#[cfg(windows)]
mod win_console {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use crossterm_winapi::{ConsoleMode, Handle};
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };

    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

    /// The input console mode before govrun changed it.
    pub(super) struct Saved(u32);

    /// Reads the input console mode, before anything changes it.
    pub(super) fn save() -> Option<Saved> {
        let input = ConsoleMode::from(Handle::current_in_handle().ok()?);
        input.mode().ok().map(Saved)
    }

    /// Adds VT input on top of raw mode, and VT output where supported.
    pub(super) fn enable_vt() {
        let _ = crossterm::ansi_support::supports_ansi();
        if let Ok(h) = Handle::current_in_handle() {
            let input = ConsoleMode::from(h);
            if let Ok(mode) = input.mode() {
                let _ = input.set_mode(mode | ENABLE_VIRTUAL_TERMINAL_INPUT);
            }
        }
    }

    fn set_input_mode(mode: u32) {
        if let Ok(h) = Handle::current_in_handle() {
            let _ = ConsoleMode::from(h).set_mode(mode);
        }
    }

    pub(super) fn restore(saved: &Saved) {
        set_input_mode(saved.0);
    }

    static CTRL_MODE: AtomicU32 = AtomicU32::new(0);
    static CTRL_ARMED: AtomicBool = AtomicBool::new(false);

    /// Restores the saved console mode on Ctrl-Break or console close,
    /// then lets the default handler end the process.
    unsafe extern "system" fn on_ctrl(kind: u32) -> windows_sys::core::BOOL {
        if matches!(
            kind,
            CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
        ) && CTRL_ARMED.load(Ordering::SeqCst)
        {
            set_input_mode(CTRL_MODE.load(Ordering::SeqCst));
        }
        0
    }

    /// The Windows counterpart of `SignalRestore`: while installed, a
    /// Ctrl-Break or console close restores the saved mode first.
    pub(super) struct CtrlRestore;

    impl CtrlRestore {
        pub(super) fn install(saved: Option<&Saved>) -> Option<CtrlRestore> {
            let saved = saved?;
            CTRL_MODE.store(saved.0, Ordering::SeqCst);
            CTRL_ARMED.store(true, Ordering::SeqCst);
            // SAFETY: `on_ctrl` is a plain function that only touches
            // atomics and the console mode; it stays valid for the process.
            if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
                CTRL_ARMED.store(false, Ordering::SeqCst);
                return None;
            }
            Some(CtrlRestore)
        }
    }

    impl Drop for CtrlRestore {
        fn drop(&mut self) {
            CTRL_ARMED.store(false, Ordering::SeqCst);
            // SAFETY: removes the handler registered in `install`.
            unsafe {
                SetConsoleCtrlHandler(Some(on_ctrl), 0);
            }
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        // Last, so the console ends exactly as it was before govrun.
        #[cfg(windows)]
        if let Some(saved) = &self.console {
            win_console::restore(saved);
        }
    }
}

/// While raw mode is on, SIGTERM and SIGHUP restore the terminal first and
/// then take their default action, so govrun never leaves a raw terminal.
#[cfg(unix)]
struct SignalRestore {
    handle: signal_hook::iterator::Handle,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl SignalRestore {
    fn install(raw_enabled: bool) -> Option<SignalRestore> {
        use signal_hook::consts::{SIGHUP, SIGTERM};
        if !raw_enabled {
            return None;
        }
        let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGHUP]).ok()?;
        let handle = signals.handle();
        let thread = std::thread::spawn(move || {
            if let Some(sig) = signals.forever().next() {
                let _ = crossterm::terminal::disable_raw_mode();
                let _ = signal_hook::low_level::emulate_default_handler(sig);
            }
        });
        Some(SignalRestore {
            handle,
            thread: Some(thread),
        })
    }
}

#[cfg(unix)]
impl Drop for SignalRestore {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: restoring the default disposition for these two signals
        // is always sound; nothing else in govrun installs handlers for them.
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGHUP, libc::SIG_DFL);
        }
    }
}

/// Maps a signal description (as portable-pty reports it) to its number.
#[cfg(unix)]
fn signal_number(name: &str) -> Option<i32> {
    if let Some(n) = name.strip_prefix("Signal ") {
        return n.trim().parse().ok();
    }
    (1..32).find(|&sig| {
        // SAFETY: strsignal returns a pointer to a NUL-terminated string
        // that stays valid until the next call; it is copied immediately.
        let p = unsafe { libc::strsignal(sig) };
        !p.is_null() && unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy() == name
    })
}

/// The exit code to report: the child's code, 128 + signal number for a
/// signal exit, or 1 when the signal cannot be identified.
#[cfg(unix)]
pub fn exit_code(status: &ExitStatus) -> i32 {
    match status.signal() {
        Some(name) => signal_number(name).map_or(1, |n| 128 + n),
        None => i32::try_from(status.exit_code()).unwrap_or(1),
    }
}

/// The exit code to report: 130 for a Ctrl-C exit (STATUS_CONTROL_C_EXIT),
/// else the child's code as the i32 Windows itself reports (an NTSTATUS
/// crash code such as 0xC0000005 is negative).
#[cfg(not(unix))]
pub fn exit_code(status: &ExitStatus) -> i32 {
    windows_exit_code(status.exit_code())
}

#[cfg(any(not(unix), test))]
fn windows_exit_code(code: u32) -> i32 {
    const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;
    if code == STATUS_CONTROL_C_EXIT {
        return 130;
    }
    code as i32
}

/// Waits for the child with a bound, killing it if it outlives the bound.
fn wait_bounded(child: &mut ChildBox, bound: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + bound;
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(s);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Ok(child.wait()?);
        }
        std::thread::sleep(WAIT_STEP);
    }
}

/// Spawns `launch` in a new PTY of `size` with exactly the launch's
/// environment, and returns the PTY's master side and the child. The
/// caller owns all I/O; the plain launcher attaches it to this terminal and
/// the governed view renders it in a pane.
pub fn spawn_in_pty(
    launch: &Launch,
    cwd: &Path,
    size: PtySize,
) -> Result<(Box<dyn MasterPty + Send>, ChildBox)> {
    let (program, args) = launch
        .argv
        .split_first()
        .ok_or_else(|| Error::Config("empty argv".to_string()))?;

    let pty = native_pty_system();
    let pair = pty.openpty(size).map_err(pty_err)?;

    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    cmd.env_clear();
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }
    cmd.cwd(cwd);

    let child = pair.slave.spawn_command(cmd).map_err(pty_err)?;
    drop(pair.slave);
    Ok((pair.master, child))
}

/// Runs `launch` under a PTY attached to this process's terminal and
/// returns the child's exit code (on unix, 128 + signal number if it was
/// signalled).
pub fn run_launch(launch: &Launch, cwd: &Path) -> Result<i32> {
    let mut stdout = std::io::stdout();
    run_launch_with(launch, cwd, &mut stdout)
}

/// Like `run_launch`, with the child's output written to `sink`.
pub fn run_launch_with(launch: &Launch, cwd: &Path, sink: &mut impl Write) -> Result<i32> {
    let size = terminal_size();
    let (master, mut child) = spawn_in_pty(launch, cwd, size)?;

    let result = attach(&mut child, master.as_ref(), size, sink);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Everything after spawn: pumps I/O until the child exits.
fn attach(
    child: &mut ChildBox,
    master: &dyn MasterPty,
    mut size: PtySize,
    sink: &mut impl Write,
) -> Result<i32> {
    let mut reader = master.try_clone_reader().map_err(pty_err)?;
    let mut writer = master.take_writer().map_err(pty_err)?;

    let raw = RawModeGuard::new();
    #[cfg(unix)]
    let _signals = SignalRestore::install(raw.enabled);
    #[cfg(windows)]
    let _ctrl = if raw.enabled {
        win_console::CtrlRestore::install(raw.console.as_ref())
    } else {
        None
    };

    // Parent stdin -> child. Detached: a blocking stdin read cannot be
    // interrupted, and the thread ends with the process. On stdin EOF the
    // writer is handed back instead of dropped, because dropping it sends an
    // end-of-file keystroke into the child's terminal.
    let (writer_back_tx, writer_back_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if writer.write_all(&buf[..n]).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
            }
        }
        let _ = writer_back_tx.send(writer);
    });

    // Child -> channel; the sink is written on this thread.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut status = None;
    let mut exited_at = None;
    let mut reader_done = false;
    let mut last_resize = Instant::now();

    loop {
        match rx.recv_timeout(POLL) {
            Ok(chunk) => {
                sink.write_all(&chunk)?;
                sink.flush()?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => reader_done = true,
        }

        if last_resize.elapsed() >= POLL {
            last_resize = Instant::now();
            let now = terminal_size();
            if now.rows != size.rows || now.cols != size.cols {
                size = now;
                let _ = master.resize(size);
            }
        }

        if status.is_none() {
            if reader_done {
                status = Some(wait_bounded(child, EXIT_AFTER_CLOSE)?);
            } else if let Some(s) = child.try_wait()? {
                status = Some(s);
                exited_at = Some(Instant::now());
            }
        }

        if let Some(s) = &status
            && (reader_done || exited_at.is_some_and(|t| t.elapsed() >= DRAIN_AFTER_EXIT))
        {
            while let Ok(chunk) = rx.try_recv() {
                sink.write_all(&chunk)?;
            }
            sink.flush()?;
            // The child is gone; closing its terminal input now is harmless.
            drop(writer_back_rx.try_recv());
            drop(raw);
            return Ok(exit_code(s));
        }
    }
}

#[cfg(test)]
mod exit_code_tests {
    use super::windows_exit_code;

    #[test]
    fn windows_exit_codes_map_ctrl_c_and_keep_the_rest() {
        assert_eq!(windows_exit_code(0), 0);
        assert_eq!(windows_exit_code(3), 3);
        assert_eq!(windows_exit_code(0xC000_013A), 130);
        assert_eq!(windows_exit_code(0xC000_0005), 0xC000_0005_u32 as i32);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use govrun_core::Visibility;

    fn sh(script: &str) -> Launch {
        Launch {
            argv: vec!["/bin/sh".to_string(), "-c".to_string(), script.to_string()],
            env: vec![("PATH".to_string(), "/usr/bin:/bin".to_string())],
            visibility: Visibility::Process,
            notices: Vec::new(),
        }
    }

    #[test]
    fn runs_a_child_and_returns_its_exit_code() {
        let mut out = Vec::new();
        let code = run_launch_with(&sh("printf hi; exit 3"), &std::env::temp_dir(), &mut out)
            .expect("run");
        assert_eq!(code, 3);
        assert!(String::from_utf8_lossy(&out).contains("hi"));
    }

    #[test]
    fn signal_exit_is_128_plus_signo() {
        let mut out = Vec::new();
        let code =
            run_launch_with(&sh("kill -TERM $$"), &std::env::temp_dir(), &mut out).expect("run");
        assert_eq!(code, 128 + libc::SIGTERM);
    }

    #[test]
    fn sink_error_kills_the_child() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("broken sink"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let started = Instant::now();
        let r = run_launch_with(
            &sh("printf x; sleep 30"),
            &std::env::temp_dir(),
            &mut Broken,
        );
        assert!(r.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
