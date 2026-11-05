//! Per-process switches set from the command line, kept in process state
//! rather than the environment so they never reach a shell command or a
//! launched engine.

use std::sync::atomic::{AtomicBool, Ordering};

static NO_LESSONS: AtomicBool = AtomicBool::new(false);

/// The one list of launcher-only switches that travel in the environment:
/// the hosted flag, the hosted hint and auto-approve, and the grow ticket
/// (the session and the one-time first-screen token a harness hands the
/// launcher it grows into). Only a launcher (or that harness) sets them,
/// for a process it starts itself; they are scrubbed from the shell's
/// environment when `govrun` starts, and never handed to an attach tile
/// or a terminal window the launcher opens. `--no-lessons` is process
/// state ([`set_no_lessons`]), never in this list.
pub const LAUNCHER_ONLY_ENV: &[&str] = &[
    "GOVRUN_HOSTED",
    "GOVRUN_HOSTED_HINT",
    "GOVRUN_AUTO_APPROVE",
    "GOVRUN_GROW_TASK",
    "GOVRUN_FIRST_SCREEN",
];

/// `--no-lessons`: this process starts no session with lessons.
pub fn set_no_lessons() {
    NO_LESSONS.store(true, Ordering::SeqCst);
}

/// Whether `--no-lessons` was given to this process.
pub fn no_lessons() -> bool {
    NO_LESSONS.load(Ordering::SeqCst)
}
