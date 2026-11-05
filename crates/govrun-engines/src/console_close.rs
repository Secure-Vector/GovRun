//! Windows: the console window closing (or a logoff, a shutdown, a
//! Ctrl-Break) runs one callback before the default handler ends the
//! process, so a session releases its lock and stops its children when
//! its window is closed. The callback runs on the handler's own thread
//! and may block for a few seconds (Windows allows about five). No-op
//! elsewhere: unix sessions catch SIGHUP and SIGTERM instead.

/// Installs `f` as the console-close callback (the first call wins).
#[cfg(windows)]
pub fn on_close(f: Box<dyn Fn() + Send + Sync>) -> bool {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };

    static CALLBACK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

    unsafe extern "system" fn on_ctrl(kind: u32) -> windows_sys::core::BOOL {
        if matches!(
            kind,
            CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
        ) && let Some(f) = CALLBACK.get()
        {
            f();
        }
        // Not handled: the next handler (in the end the default) runs.
        0
    }

    if CALLBACK.set(f).is_err() {
        return false;
    }
    // SAFETY: `on_ctrl` is a plain function valid for the whole process;
    // the callback it reads is set once and never dropped.
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) != 0 }
}

/// Installs `f` as the console-close callback: nothing to do off Windows.
#[cfg(not(windows))]
pub fn on_close(f: Box<dyn Fn() + Send + Sync>) -> bool {
    drop(f);
    false
}
