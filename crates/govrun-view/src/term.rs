//! Entering and always leaving the full-screen terminal mode.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::thread::ThreadId;

use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};

/// True while the view owns the terminal.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: Once = Once::new();
/// The thread that runs the view; only its panics end the view.
static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
/// The message of a panic on a helper thread while the view was up. The
/// helper's work is caught with `catch_unwind` and the view carries on, so
/// the message is kept here instead of printed over the screen.
static THREAD_PANIC: Mutex<Option<String>> = Mutex::new(None);
/// The window title the view last set (see [`set_title`]).
static TITLE: Mutex<String> = Mutex::new(String::new());
/// True once the view set a title: the teardown then clears it.
static TITLED: AtomicBool = AtomicBool::new(false);
/// Saves the terminal's own title on its title stack (XTWINOPS), where
/// the terminal keeps one.
const TITLE_PUSH: &[u8] = b"\x1b[22;0t";
/// Brings the saved title back.
const TITLE_POP: &[u8] = b"\x1b[23;0t";

/// `<audit dir>/govrun.log`, where every abnormal exit leaves one line.
static EXIT_LOG: OnceLock<PathBuf> = OnceLock::new();

/// The file abnormal exits are logged to: `govrun.log` in `audit_dir`.
pub fn set_exit_log_dir(audit_dir: &std::path::Path) {
    let _ = EXIT_LOG.set(audit_dir.join("govrun.log"));
}

/// One line for an exit log: local time, the command and its pid, the ids
/// of the tasks whose finish was not recorded yet, and why the view ended.
pub fn exit_log_line(
    now: chrono::DateTime<chrono::Local>,
    ids: &[uuid::Uuid],
    reason: &str,
) -> String {
    let ids = if ids.is_empty() {
        "-".to_string()
    } else {
        ids.iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    // One line, whatever the reason says.
    let reason: String = reason
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!(
        "{} govrun view pid={} tasks={ids} reason={reason}",
        now.to_rfc3339(),
        std::process::id()
    )
}

/// Appends one line to the exit log, best effort: a failure to log never
/// stops an exit.
pub fn log_exit(reason: &str) {
    log_line(&crate::owned::pending_ids(), reason);
}

/// True when the exit log already mentions `id`.
pub fn log_mentions(id: uuid::Uuid) -> bool {
    EXIT_LOG
        .get()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_some_and(|t| t.contains(&id.to_string()))
}

/// Appends one exit-log line about `ids`. Also used when the view finds
/// a task another govrun left without a finish (its launcher was killed
/// outright, which no handler can see), so even a SIGKILL leaves a line.
pub fn log_line(ids: &[uuid::Uuid], reason: &str) {
    let Some(path) = EXIT_LOG.get() else { return };
    let line = exit_log_line(chrono::Local::now(), ids, reason);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Queues the teardown: mouse capture and bracketed paste off, the
/// alternate screen left, the cursor shown. The one list every exit path
/// writes. A step that fails never skips the ones after it (on Windows
/// the mouse goes off through the console, which can refuse); the first
/// error is returned once all are queued.
pub fn teardown<W: Write>(w: &mut W) -> std::io::Result<()> {
    let steps = [
        queue!(w, DisableMouseCapture),
        queue!(w, DisableBracketedPaste),
        queue!(w, LeaveAlternateScreen),
        queue!(w, Show),
    ];
    let mut first = steps.into_iter().find_map(Result::err);
    // Wait (briefly) for a title write in flight, so none lands after the
    // clear; never block for good (a panic may hold the lock on this
    // thread).
    let mut guard = None;
    for _ in 0..50 {
        match TITLE.try_lock() {
            Ok(g) => {
                guard = Some(g);
                break;
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                guard = Some(p.into_inner());
                break;
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
    if TITLED.swap(false, Ordering::AcqRel) {
        if let Some(last) = guard.as_mut() {
            last.clear();
        }
        if let Err(e) = clear_title(w) {
            first.get_or_insert(e);
        }
    }
    first.map_or(Ok(()), Err)
}

/// Writes the window title `title` (OSC 2 through crossterm's
/// `SetTitle`), saving the terminal's own title first when `first`.
pub fn title_sequence<W: Write>(w: &mut W, title: &str, first: bool) -> std::io::Result<()> {
    if first {
        w.write_all(TITLE_PUSH)?;
    }
    queue!(w, SetTitle(title))
}

/// Clears the window title and brings the terminal's saved one back.
pub fn clear_title<W: Write>(w: &mut W) -> std::io::Result<()> {
    queue!(w, SetTitle(""))?;
    w.write_all(TITLE_POP)
}

/// Sets the window title to [`govrun_tui::title`] of `subject` (the
/// inspected agent's name, else the folder) when it changed, while the
/// view owns the terminal. The launcher owns the title: a harness it
/// hosts never sets one.
pub fn set_title(subject: &str) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let title = govrun_tui::title(subject);
    let mut last = crate::owned::lock(&TITLE);
    // Checked again under the lock: a restore on the signal thread
    // clears ACTIVE first, then waits for this lock, so no title is
    // written after it.
    if *last == title || !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let first = !TITLED.swap(true, Ordering::AcqRel);
    let mut out = std::io::stdout();
    let _ = title_sequence(&mut out, &title, first);
    let _ = out.flush();
    *last = title;
}

/// Leaves the alternate screen and raw mode, once. Safe to call from any
/// exit path, including a panic or a signal.
pub fn restore() {
    if ACTIVE.swap(false, Ordering::AcqRel) {
        let mut out = std::io::stdout();
        let _ = teardown(&mut out);
        let _ = out.flush();
        let _ = disable_raw_mode();
    }
}

/// Takes the message of the last helper-thread panic, if any.
pub fn take_thread_panic() -> Option<String> {
    crate::owned::lock(&THREAD_PANIC).take()
}

/// Everything an abrupt exit must do: leave one line in the exit log, close
/// the audit record of every task still running (as interrupted, once,
/// waiting for a finish being written; see [`crate::owned::finalize_abrupt`]),
/// end every tile it started ([`crate::owned::stop_live`]), and last
/// give the terminal back: a write to a terminal nobody reads can block,
/// and nothing before it may wait on it.
pub fn on_abrupt_exit(reason: &str) {
    abrupt_steps(AbruptSteps {
        // Marked first, so a harness that exits on the same signal records
        // `interrupted` too.
        mark: &mut crate::owned::mark_abrupt,
        log: &mut || log_exit(reason),
        // Every tile and child this launcher started ends with it: TERM,
        // up to three seconds, then KILL. None is left running under pid 1.
        stop_tiles: &mut || crate::owned::stop_live(crate::owned::LIVE_GRACE),
        finalize: &mut crate::owned::finalize_abrupt,
        restore: &mut restore,
    });
}

/// The steps of [`on_abrupt_exit`], run in their order by [`abrupt_steps`].
struct AbruptSteps<'a> {
    mark: &'a mut dyn FnMut(),
    log: &'a mut dyn FnMut(),
    stop_tiles: &'a mut dyn FnMut(),
    finalize: &'a mut dyn FnMut(),
    restore: &'a mut dyn FnMut(),
}

/// The terminal last: a write to a terminal nobody reads can block, and
/// nothing may wait on it.
fn abrupt_steps(s: AbruptSteps<'_>) {
    (s.mark)();
    (s.log)();
    (s.stop_tiles)();
    (s.finalize)();
    (s.restore)();
}

/// Owns the terminal for its lifetime: raw mode, alternate screen,
/// bracketed paste and mouse capture (SGR reports) on entry, all restored
/// on drop.
pub struct TerminalGuard {
    #[cfg(unix)]
    _signals: Option<signals::SignalRestore>,
    #[cfg(windows)]
    _ctrl: Option<win_ctrl::CtrlRestore>,
}

impl TerminalGuard {
    pub fn enter() -> std::io::Result<TerminalGuard> {
        let _ = MAIN_THREAD.set(std::thread::current().id());
        PANIC_HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let on_main = MAIN_THREAD.get() == Some(&std::thread::current().id());
                if on_main || !ACTIVE.load(Ordering::Acquire) {
                    on_abrupt_exit(&format!("panic: {info}"));
                    previous(info);
                } else {
                    log_exit(&format!("helper thread panic (view kept running): {info}"));
                    *crate::owned::lock(&THREAD_PANIC) = Some(info.to_string());
                }
            }));
        });
        enable_raw_mode()?;
        ACTIVE.store(true, Ordering::Release);
        let mut out = std::io::stdout();
        // `GOVRUN_NO_MOUSE=1` or `[ui] mouse = false`: the terminal keeps
        // its own text selection; keys do everything the mouse did.
        let entered = execute!(out, EnterAlternateScreen, EnableBracketedPaste).and_then(|_| {
            if govrun_core::config::mouse_released() {
                Ok(())
            } else {
                execute!(out, EnableMouseCapture)
            }
        });
        if let Err(e) = entered {
            restore();
            return Err(e);
        }
        Ok(TerminalGuard {
            #[cfg(unix)]
            _signals: signals::SignalRestore::install(),
            #[cfg(windows)]
            _ctrl: win_ctrl::CtrlRestore::install(),
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// SIGTERM, SIGHUP, SIGINT and SIGQUIT close the running tasks' audit
/// records and restore the terminal, then take their default action. (In
/// raw mode Ctrl-C and Ctrl-\ arrive as keys, so SIGINT and SIGQUIT come
/// only from outside.)
#[cfg(unix)]
mod signals {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

    pub struct SignalRestore {
        handle: signal_hook::iterator::Handle,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl SignalRestore {
        pub fn install() -> Option<SignalRestore> {
            let mut signals =
                signal_hook::iterator::Signals::new([SIGTERM, SIGHUP, SIGINT, SIGQUIT]).ok()?;
            let handle = signals.handle();
            let thread = std::thread::spawn(move || {
                if let Some(sig) = signals.forever().next() {
                    super::on_abrupt_exit(&format!("signal {sig}"));
                    let _ = signal_hook::low_level::emulate_default_handler(sig);
                }
            });
            Some(SignalRestore {
                handle,
                thread: Some(thread),
            })
        }
    }

    impl Drop for SignalRestore {
        fn drop(&mut self) {
            // Closing ends the thread, which drops the `Signals` and so
            // unregisters its actions through signal-hook. signal-hook does
            // not reinstate the default disposition afterwards (these
            // signals are ignored until exit); the view ends just before
            // govrun exits, so that window is only the closing lines.
            self.handle.close();
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// The Windows counterpart: Ctrl-Break, console close, logoff and shutdown
/// close the audit records and restore the terminal first, then let the
/// default handler end the process.
#[cfg(windows)]
mod win_ctrl {
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };

    static ARMED: AtomicBool = AtomicBool::new(false);

    /// Console control handlers run on their own thread, so real work is
    /// fine here.
    unsafe extern "system" fn on_ctrl(kind: u32) -> windows_sys::core::BOOL {
        if matches!(
            kind,
            CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
        ) && ARMED.load(Ordering::SeqCst)
        {
            super::on_abrupt_exit(&format!("console control event {kind}"));
        }
        0
    }

    pub struct CtrlRestore;

    impl CtrlRestore {
        pub fn install() -> Option<CtrlRestore> {
            ARMED.store(true, Ordering::SeqCst);
            // SAFETY: `on_ctrl` is a plain function valid for the process.
            if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
                ARMED.store(false, Ordering::SeqCst);
                return None;
            }
            Some(CtrlRestore)
        }
    }

    impl Drop for CtrlRestore {
        fn drop(&mut self) {
            ARMED.store(false, Ordering::SeqCst);
            // SAFETY: removes the handler registered in `install`.
            unsafe {
                SetConsoleCtrlHandler(Some(on_ctrl), 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abrupt_exit_stops_the_tiles_before_it_touches_the_terminal() {
        let order = std::cell::RefCell::new(Vec::new());
        let step = |name: &'static str| {
            let order = &order;
            move || order.borrow_mut().push(name)
        };
        let (mut a, mut b, mut c, mut d, mut e) = (
            step("mark"),
            step("log"),
            step("tiles"),
            step("finalize"),
            step("terminal"),
        );
        abrupt_steps(AbruptSteps {
            mark: &mut a,
            log: &mut b,
            stop_tiles: &mut c,
            finalize: &mut d,
            restore: &mut e,
        });
        assert_eq!(
            *order.borrow(),
            ["mark", "log", "tiles", "finalize", "terminal"]
        );
    }

    #[test]
    fn the_teardown_turns_mouse_capture_off_with_the_alternate_screen() {
        let mut bytes = Vec::new();
        let r = teardown(&mut bytes);
        let text = String::from_utf8(bytes).expect("utf8");
        for seq in ["\x1b[?2004l", "\x1b[?1049l", "\x1b[?25h"] {
            assert!(text.contains(seq), "{seq:?} missing from {text:?}");
        }
        // On Windows crossterm turns the mouse off through the console
        // API, not the writer, and a test has no console to restore: the
        // rest of the teardown still runs.
        if cfg!(windows) {
            return;
        }
        r.expect("queue");
        for seq in ["\x1b[?1000l", "\x1b[?1002l", "\x1b[?1003l", "\x1b[?1006l"] {
            assert!(text.contains(seq), "{seq:?} missing from {text:?}");
        }
        // Mouse reports stop before the main screen comes back.
        assert!(text.find("\x1b[?1000l") < text.find("\x1b[?1049l"));
    }

    #[test]
    fn an_exit_log_line_names_the_time_tasks_and_reason() {
        let now = chrono::Local::now();
        let id = uuid::Uuid::new_v4();
        let line = exit_log_line(now, &[id], "panic: at src/x.rs:1\nboom");
        assert!(line.starts_with(&now.to_rfc3339()));
        assert!(
            line.contains(&format!("govrun view pid={} ", std::process::id())),
            "{line}"
        );
        assert!(line.contains(&format!("tasks={id}")));
        assert!(line.ends_with("reason=panic: at src/x.rs:1 boom"), "{line}");
        assert!(!line.contains('\n'));
        assert!(exit_log_line(now, &[], "signal 1").contains("tasks=- "));
    }
}
