//! Leaving the terminal the way it was, on every exit and on a panic.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::thread::ThreadId;

use crossterm::cursor::Show;
use crossterm::event::{DisableBracketedPaste, DisableMouseCapture};
use crossterm::terminal::{LeaveAlternateScreen, SetTitle, disable_raw_mode};

/// True while the pane owns the terminal.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Keyboard enhancement was pushed and must be popped on the way out.
static ENHANCED: AtomicBool = AtomicBool::new(false);
/// The screen was taken without the alternate screen and mouse
/// reporting (`TERM=dumb`): the way out writes neither back.
static PLAIN: AtomicBool = AtomicBool::new(false);

/// This harness set the window title (standalone only): the way out
/// clears it and brings the terminal's saved title back.
static TITLED: AtomicBool = AtomicBool::new(false);
/// Saves the terminal's own title on its title stack (XTWINOPS).
const TITLE_PUSH: &[u8] = b"\x1b[22;0t";
/// Brings the saved title back.
const TITLE_POP: &[u8] = b"\x1b[23;0t";

/// True when this harness owns the window title: standalone on a full
/// screen (`alternate`), never in a launcher's tile (the launcher owns
/// the title there) and never on a plain terminal (`TERM=dumb`), which
/// gets no escapes.
pub fn owns_title(standalone: bool, hosted: bool, alternate: bool) -> bool {
    standalone && !hosted && alternate
}

/// Sets the window title to [`govrun_tui::title`] of `subject` when this
/// harness owns it ([`owns_title`]): the terminal's own title is saved
/// first, and the way out ([`restore_sequence`]) clears it. Returns true
/// when the title was written.
pub fn set_title<W: Write>(out: &mut W, owns: bool, subject: &str) -> std::io::Result<bool> {
    set_title_with(&TITLED, out, owns, subject)
}

fn set_title_with<W: Write>(
    titled: &AtomicBool,
    out: &mut W,
    owns: bool,
    subject: &str,
) -> std::io::Result<bool> {
    if !owns {
        return Ok(false);
    }
    if !titled.swap(true, Ordering::AcqRel) {
        out.write_all(TITLE_PUSH)?;
    }
    crossterm::queue!(out, SetTitle(govrun_tui::title(subject)))?;
    out.flush()?;
    Ok(true)
}

/// Writes the window title again for `subject` (`/cd`), only when this
/// harness set it before ([`set_title`]); true when written.
pub fn retitle<W: Write>(out: &mut W, subject: &str) -> std::io::Result<bool> {
    if !TITLED.load(Ordering::Acquire) {
        return Ok(false);
    }
    set_title_with(&TITLED, out, true, subject)
}

/// Clears the title this harness set, once, bringing the saved one back.
fn clear_title_with<W: Write>(titled: &AtomicBool, out: &mut W) -> std::io::Result<()> {
    if titled.swap(false, Ordering::AcqRel) {
        crossterm::queue!(out, SetTitle(""))?;
        out.write_all(TITLE_POP)?;
    }
    Ok(())
}

/// What taking the terminal turns on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenPlan {
    /// Switch to the alternate screen (and bracketed paste).
    pub alternate: bool,
    /// Turn on mouse reporting (full screen, or hosted in a launcher tile,
    /// which forwards reports once the tile turns mouse mode on).
    pub mouse: bool,
}

/// The plan for `caps`: a plain terminal (`TERM=dumb`) gets neither the
/// alternate screen nor mouse reporting. `takes_mouse` is true when this pane
/// receives mouse reports (full screen, or hosted in a launcher tile).
/// `mouse_off` is the session's own setting (its config or `GOVRUN_NO_MOUSE`).
pub fn screen_plan(caps: govrun_tui::TermCaps, takes_mouse: bool, mouse_off: bool) -> ScreenPlan {
    ScreenPlan {
        alternate: caps.alternate_screen(),
        mouse: takes_mouse && caps.mouse() && !mouse_off,
    }
}

/// Mouse reporting off: the terminal's own selection works again.
pub const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// Turns mouse reporting on or off mid-session (`/mouse`).
pub fn set_mouse<W: Write>(out: &mut W, on: bool) -> std::io::Result<()> {
    out.write_all(if on { MOUSE_ON } else { MOUSE_OFF }.as_bytes())?;
    out.flush()
}

/// Writes what `plan` turns on to `out` (raw mode is the caller's), and
/// remembers a plain plan so [`restore_sequence`] writes nothing back
/// for it.
pub fn enter_screen<W: Write>(out: &mut W, plan: ScreenPlan) -> std::io::Result<()> {
    PLAIN.store(!plan.alternate, Ordering::Release);
    write_enter(out, plan)
}

/// The escapes `plan` turns on, written to `out`.
pub fn write_enter<W: Write>(out: &mut W, plan: ScreenPlan) -> std::io::Result<()> {
    use crossterm::event::EnableBracketedPaste;
    use crossterm::terminal::EnterAlternateScreen;
    if plan.alternate {
        crossterm::queue!(out, EnterAlternateScreen, EnableBracketedPaste)?;
    }
    if plan.mouse {
        out.write_all(MOUSE_ON.as_bytes())?;
    }
    out.flush()
}

/// Mouse reporting on: clicks and the wheel (1000), drags only while a
/// button is held (1002, button-event tracking), SGR coordinates (1006).
/// Never 1003 (any motion): tmux and terminals keep their own text
/// selection with Shift, and no event arrives for a bare pointer move.
pub const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";

/// Pushes keyboard enhancement (escape codes disambiguated, alternate
/// keys reported) when the terminal supports it, so Shift-Enter arrives
/// apart from Enter. True when pushed; [`restore_sequence`] pops it.
pub fn push_keyboard_enhancement<W: Write>(out: &mut W) -> bool {
    use crossterm::event::{KeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
    // The probe waits up to two seconds for a reply; only terminals known
    // to speak the protocol are asked (Terminal.app and the like never
    // are, so nothing stalls and no reply lands in the input).
    let env = |k: &str| std::env::var(k).ok();
    if !may_enhance(&env) || !crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
    {
        return false;
    }
    let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
    let pushed = crossterm::execute!(out, PushKeyboardEnhancementFlags(flags)).is_ok();
    ENHANCED.store(pushed, Ordering::Release);
    pushed
}
/// True for terminals known to support keyboard enhancement (kitty's
/// protocol): kitty, WezTerm, Ghostty, foot, iTerm2, Alacritty.
pub fn may_enhance(env: &dyn Fn(&str) -> Option<String>) -> bool {
    if env("KITTY_WINDOW_ID").is_some() || env("TERM").is_some_and(|t| t.starts_with("xterm-kitty"))
    {
        return true;
    }
    env("TERM_PROGRAM").is_some_and(|p| {
        matches!(
            p.as_str(),
            "WezTerm" | "ghostty" | "iTerm.app" | "Alacritty" | "foot"
        )
    }) || env("TERM").is_some_and(|t| t == "foot" || t == "alacritty")
}

static HOOK: Once = Once::new();
/// The thread that draws the UI: only a panic there gives the terminal
/// back (a worker's panic must not garble the screen still in use).
static UI_THREAD: Mutex<Option<ThreadId>> = Mutex::new(None);

/// Marks the terminal as taken (raw mode, alternate screen) or given back;
/// taking it records the calling thread as the UI thread.
pub fn set_active(on: bool) {
    if on && let Ok(mut t) = UI_THREAD.lock() {
        *t = Some(std::thread::current().id());
    }
    ACTIVE.store(on, Ordering::Release);
}

/// True when a panic on `here` should restore the terminal: it is the UI
/// thread (or none was recorded).
pub fn panics_restore(ui: Option<ThreadId>, here: ThreadId) -> bool {
    ui.is_none_or(|t| t == here)
}

/// Writes what gives the terminal back: mouse capture and bracketed
/// paste off, the main screen back, the cursor shown.
/// Every sequence is written even when one fails; the first error is
/// returned.
pub fn restore_sequence<W: Write>(out: &mut W) -> std::io::Result<()> {
    restore_sequence_for(out, PLAIN.load(Ordering::Acquire))
}

/// [`restore_sequence`] for a screen taken plain (`plain`: no alternate
/// screen, `TERM=dumb`) or full. A plain screen keeps the last frame (the
/// transcript stays in the scrollback): the cursor goes below its last
/// row and one blank line follows, so the exit lines never land over it.
pub fn restore_sequence_for<W: Write>(out: &mut W, plain: bool) -> std::io::Result<()> {
    let rows = if plain {
        crossterm::terminal::size().map_or(0, |(_, h)| h)
    } else {
        0
    };
    restore_sequence_rows(out, plain, rows)
}

/// [`restore_sequence_for`] on a terminal `rows` high (the frame's last
/// row is `rows - 1`; `0` when the size is unknown).
pub fn restore_sequence_rows<W: Write>(out: &mut W, plain: bool, rows: u16) -> std::io::Result<()> {
    let mut first: Option<std::io::Error> = None;
    let mut keep = |r: std::io::Result<()>| {
        if let Err(e) = r
            && first.is_none()
        {
            first = Some(e);
        }
    };
    if ENHANCED.swap(false, Ordering::AcqRel) {
        keep(crossterm::queue!(
            out,
            crossterm::event::PopKeyboardEnhancementFlags
        ));
    }
    // A plain terminal never had the alternate screen or the mouse.
    if plain {
        // Never cleared: below the frame's last row, then a blank line.
        if rows > 0 {
            keep(crossterm::queue!(
                out,
                crossterm::cursor::MoveTo(0, rows - 1)
            ));
        }
        keep(out.write_all(b"\r\n\r\n"));
    } else {
        keep(crossterm::queue!(out, DisableMouseCapture));
        keep(crossterm::queue!(out, DisableBracketedPaste));
        keep(crossterm::queue!(out, LeaveAlternateScreen));
    }
    keep(crossterm::queue!(out, Show));
    // A plain screen never had a title written (see [`owns_title`]).
    if !plain {
        keep(clear_title_with(&TITLED, out));
    }
    keep(out.flush());
    match first {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The panic hook's work: when `active`, restore the terminal on `out`
/// and leave raw mode, once. True when it restored anything.
pub fn on_panic<W: Write>(active: &AtomicBool, out: &mut W) -> bool {
    if !active.swap(false, Ordering::AcqRel) {
        return false;
    }
    let _ = restore_sequence(out);
    let _ = disable_raw_mode();
    true
}

/// Gives the terminal back (normal exit).
pub fn restore() {
    on_panic(&ACTIVE, &mut std::io::stdout());
}

/// Installs, once, a panic hook that restores the terminal before the
/// previous hook prints the panic.
pub fn install_panic_hook() {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let ui = UI_THREAD.lock().ok().and_then(|t| *t);
            if panics_restore(ui, std::thread::current().id()) {
                on_panic(&ACTIVE, &mut std::io::stdout());
            }
            previous(info);
        }));
    });
}

/// One key event as `govrun keys` prints it.
pub fn key_line(k: &crossterm::event::KeyEvent) -> String {
    format!(
        "code {:?} · modifiers {:?} · kind {:?}",
        k.code, k.modifiers, k.kind
    )
}

/// `govrun keys`: raw mode, one line per key event the terminal sends,
/// until Esc twice in a row; so a user can paste what their terminal
/// really sends.
pub fn print_keys() -> std::io::Result<()> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, read};
    /// Gives the terminal back however `print_keys` ends, a panic included.
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            if ENHANCED.swap(false, Ordering::AcqRel) {
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::event::PopKeyboardEnhancementFlags
                );
            }
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
    let mut out = std::io::stdout();
    writeln!(out, "press keys; Esc twice quits")?;
    crossterm::terminal::enable_raw_mode()?;
    let _guard = Guard;
    // Report keys as the harness sees them, enhancement included.
    let _ = push_keyboard_enhancement(&mut out);
    let mut escs = 0;
    loop {
        match read()? {
            Event::Key(k) => {
                write!(out, "{}\r\n", key_line(&k))?;
                out.flush()?;
                if k.code == KeyCode::Esc && k.kind != KeyEventKind::Release {
                    escs += 1;
                    if escs == 2 {
                        return Ok(());
                    }
                } else if k.kind != KeyEventKind::Release {
                    escs = 0;
                }
            }
            other => {
                write!(out, "event {other:?}\r\n")?;
                out.flush()?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_escape_is_written_standalone_and_never_hosted() {
        let osc = "\x1b]0;GovRun · fix the login bug\x07";
        let mut hosted = Vec::new();
        let flag = AtomicBool::new(false);
        let wrote = set_title_with(
            &flag,
            &mut hosted,
            owns_title(false, true, true),
            "fix the login bug",
        )
        .unwrap();
        assert!(
            !wrote && hosted.is_empty(),
            "a hosted tile never sets the title"
        );
        // A dumb terminal (no alternate screen) gets no escape at all.
        let dumb = screen_plan(govrun_tui::TermCaps::plain(), false, false);
        let mut plain = Vec::new();
        let owns = owns_title(true, false, dumb.alternate);
        assert!(!set_title_with(&flag, &mut plain, owns, "x").unwrap());
        assert!(plain.is_empty(), "no OSC under TERM=dumb");
        let mut tile = Vec::new();
        assert!(!set_title_with(&flag, &mut tile, owns_title(false, false, true), "x").unwrap());
        assert!(tile.is_empty());
        let mut alone = Vec::new();
        assert!(
            set_title_with(
                &flag,
                &mut alone,
                owns_title(true, false, true),
                "fix the login bug"
            )
            .unwrap()
        );
        let text = String::from_utf8(alone).unwrap();
        assert!(
            text.contains(osc) || text.contains("\x1b]2;GovRun · fix the login bug"),
            "{text:?}"
        );
        // The way out clears it once.
        assert!(
            text.starts_with("\x1b[22;0t"),
            "the own title saved first: {text:?}"
        );
        let mut out = Vec::new();
        clear_title_with(&flag, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[23;0t"), "{text:?}");
        let mut again = Vec::new();
        clear_title_with(&flag, &mut again).unwrap();
        assert!(again.is_empty(), "cleared once");
    }

    #[test]
    fn a_panic_while_drawing_restores_the_terminal_once() {
        let active = AtomicBool::new(true);
        let mut out: Vec<u8> = Vec::new();
        // A render path that panics, with the hook's work run for it.
        let r = std::panic::catch_unwind(|| {
            panic!("render failed");
        });
        assert!(r.is_err());
        assert!(on_panic(&active, &mut out));
        let text = String::from_utf8_lossy(&out);
        for seq in ["\x1b[?1049l", "\x1b[?2004l", "\x1b[?25h"] {
            assert!(text.contains(seq), "{seq:?} in {text:?}");
        }
        // On Windows crossterm turns the mouse off through the console
        // API, never through the writer.
        if cfg!(unix) {
            assert!(text.contains("\x1b[?1000l"), "{text:?}");
        }
        let mut again: Vec<u8> = Vec::new();
        assert!(!on_panic(&active, &mut again), "only once");
        assert!(again.is_empty());
    }

    #[test]
    fn only_a_panic_on_the_ui_thread_restores() {
        let ui = std::thread::current().id();
        assert!(panics_restore(Some(ui), ui));
        assert!(panics_restore(None, ui));
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        assert!(
            !panics_restore(Some(ui), other),
            "a worker's panic leaves the UI alone"
        );
    }

    /// Fails its first write, then accepts the rest.
    struct FailOnce(bool, Vec<u8>);

    impl Write for FailOnce {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if !self.0 {
                self.0 = true;
                return Err(std::io::Error::other("closed"));
            }
            self.1.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_does_not_skip_the_other_restores() {
        ENHANCED.store(true, Ordering::Release);
        let mut out = FailOnce(false, Vec::new());
        assert!(
            restore_sequence(&mut out).is_err(),
            "the first error is kept"
        );
        let text = String::from_utf8_lossy(&out.1);
        for seq in ["\x1b[?1049l", "\x1b[?25h"] {
            assert!(text.contains(seq), "{seq:?} in {text:?}");
        }
        // The first write fails. On Unix that is the mouse sequence; on
        // Windows the mouse goes off through the console API, so the
        // first write is bracketed paste's and it is the one lost.
        if cfg!(unix) {
            assert!(text.contains("\x1b[?2004l"), "{text:?}");
        }
    }

    #[test]
    fn a_plain_screen_keeps_the_transcript_above_the_exit_lines() {
        let mut out = Vec::new();
        restore_sequence_rows(&mut out, true, 44).unwrap();
        let text = String::from_utf8_lossy(&out);
        // Below the frame's last row (44, one-based), then a blank line;
        // never a clear, so the transcript stays in the scrollback.
        let at = text.find("\x1b[44;1H").expect("moved to the last row");
        assert!(text[at..].contains("\r\n\r\n"), "{text:?}");
        assert!(text.contains("\x1b[?25h"), "{text:?}");
        for seq in ["\x1b[2J", "\x1b[3J", "\x1b[1;1H", "\x1b[?1049l"] {
            assert!(!text.contains(seq), "{seq:?} in {text:?}");
        }
        // A full screen goes back to the main one instead.
        let mut out = Vec::new();
        let r = restore_sequence_for(&mut out, false);
        // On Windows turning off a mouse never captured fails in the
        // console API (a test has no console); the rest is still written.
        if cfg!(unix) {
            r.unwrap();
        }
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains("\x1b[2J"), "{text:?}");
        assert!(text.contains("\x1b[?1049l"), "{text:?}");
    }

    #[test]
    fn only_known_terminals_are_probed_for_enhancement() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(!may_enhance(&env(&[
            ("TERM_PROGRAM", "Apple_Terminal"),
            ("TERM", "xterm-256color")
        ])));
        assert!(!may_enhance(&env(&[])));
        assert!(may_enhance(&env(&[("TERM_PROGRAM", "WezTerm")])));
        assert!(may_enhance(&env(&[("KITTY_WINDOW_ID", "1")])));
        assert!(may_enhance(&env(&[("TERM_PROGRAM", "ghostty")])));
    }

    #[test]
    fn mouse_off_writes_no_capture_sequence() {
        let mut out = Vec::new();
        write_enter(
            &mut out,
            ScreenPlan {
                alternate: true,
                mouse: false,
            },
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&out).contains("\x1b[?1000h"));
        let mut out = Vec::new();
        set_mouse(&mut out, false).unwrap();
        assert_eq!(out, MOUSE_OFF.as_bytes());
        let mut out = Vec::new();
        set_mouse(&mut out, true).unwrap();
        assert_eq!(out, MOUSE_ON.as_bytes());
    }

    #[test]
    fn a_dumb_terminal_gets_no_alternate_screen_and_no_mouse() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        let dumb = govrun_tui::TermCaps::from_env(&env(&[("TERM", "dumb")]), true);
        let plan = screen_plan(dumb, true, false);
        assert_eq!(
            plan,
            ScreenPlan {
                alternate: false,
                mouse: false
            }
        );
        let mut out = Vec::new();
        write_enter(&mut out, plan).unwrap();
        assert!(out.is_empty(), "{:?}", String::from_utf8_lossy(&out));
        // A usual terminal: both full screen; mouse only when the pane takes reports.
        let xterm = govrun_tui::TermCaps::from_env(&env(&[("TERM", "xterm-256color")]), true);
        let plan = screen_plan(xterm, true, false);
        let mut out = Vec::new();
        write_enter(&mut out, plan).unwrap();
        let text = String::from_utf8_lossy(&out);
        for seq in ["\x1b[?1049h", "\x1b[?2004h", "\x1b[?1000h"] {
            assert!(text.contains(seq), "{seq:?} in {text:?}");
        }
        assert!(!screen_plan(xterm, false, false).mouse);
        // Hosted in a tile the pane takes mouse reports (true), except on a
        // dumb terminal.
        assert!(screen_plan(xterm, true, false).mouse);
        assert!(!screen_plan(dumb, true, false).mouse);
        // The session's own setting (its config) releases the mouse.
        assert!(!screen_plan(xterm, true, true).mouse);
    }

    #[test]
    fn the_mouse_uses_button_event_tracking_not_any_motion() {
        let term = |k: &str| (k == "TERM").then(|| "xterm-256color".to_string());
        let xterm = govrun_tui::TermCaps::from_env(&term, true);
        let mut out = Vec::new();
        write_enter(&mut out, screen_plan(xterm, true, false)).unwrap();
        let text = String::from_utf8_lossy(&out);
        // Clicks and the wheel, drags with a button held, SGR coordinates.
        for seq in ["\x1b[?1000h", "\x1b[?1002h", "\x1b[?1006h"] {
            assert!(text.contains(seq), "{seq:?} in {text:?}");
        }
        assert!(!text.contains("\x1b[?1003h"), "no any-motion: {text:?}");
    }
}
