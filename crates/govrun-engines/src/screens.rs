//! Session sockets: every harness listens on one, so another terminal can
//! add a screen to it (`govrun attach`). Local only, never a network
//! socket: on Unix a socket in a folder only this user can open (folder
//! 0700, socket 0600, the peer's uid checked before a byte is read); on
//! Windows a named pipe that refuses remote clients and admits this user
//! alone.
//!
//! The protocol, version 1: the client's first line is
//! `{"v":1,"size":[cols,rows]}` (or `{"v":1,"query":"screens"}`, answered
//! with one line and closed). Then the harness sends its rendered screen
//! as raw bytes, and the client sends one JSON line per input event
//! (`key`, `mouse`, `paste`, or a new `size`).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// The protocol version this build speaks.
pub const VERSION: u64 = 1;
/// The longest first line a harness reads.
pub const HELLO_MAX: usize = 256;
/// The longest input line (a large paste); longer lines are dropped.
pub const LINE_MAX: usize = 1 << 20;
/// How long a harness waits for a client's first line.
pub const HELLO_WAIT: Duration = Duration::from_millis(250);
/// The largest screen side a client may report.
pub const SIDE_MAX: u16 = 1000;
/// A client's reported size is clamped to these before use: the
/// smallest screen the harness draws for, and the largest.
pub const CLIENT_MIN: (u16, u16) = (20, 5);
/// See [`CLIENT_MIN`].
pub const CLIENT_MAX: (u16, u16) = (500, 200);

/// A client's size within [`CLIENT_MIN`] ..= [`CLIENT_MAX`].
pub fn clamp_size(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(CLIENT_MIN.0, CLIENT_MAX.0),
        rows.clamp(CLIENT_MIN.1, CLIENT_MAX.1),
    )
}
/// Chunks queued for a screen before it counts as not reading, and
/// chunks queued from a peer before it counts as flooding (it is dropped).
const QUEUE: usize = 1024;
/// How long one write to a peer may block before the peer counts as gone.
pub const WRITE_WAIT: Duration = Duration::from_secs(5);
/// How long a sweep waits before it tries a silent socket again.
pub const STALE_RETRY: Duration = Duration::from_millis(200);

// ---- where ------------------------------------------------------------------

/// The folder the session sockets live in: `$XDG_RUNTIME_DIR/govrun`, else
/// `<data dir>/run`.
pub fn socket_dir_from(
    var: &dyn Fn(&str) -> Option<String>,
    data_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(x) = var("XDG_RUNTIME_DIR").filter(|v| !v.trim().is_empty()) {
        let p = PathBuf::from(x);
        if p.is_absolute() {
            return Some(p.join("govrun"));
        }
    }
    data_dir.map(|d| d.join("run"))
}

/// The longest socket path this build binds (the platform limit is 104
/// or 108 bytes).
pub const PATH_MAX: usize = 100;

/// [`socket_dir_from`] for this process; when a socket there would pass
/// [`PATH_MAX`], a folder of this user's in the temp folder instead.
pub fn socket_dir() -> Option<PathBuf> {
    let dir = socket_dir_from(&|k| std::env::var(k).ok(), govrun_core::paths::data_dir())?;
    Some(short_enough(dir, std::env::temp_dir()))
}

/// `dir`, or `<tmp>/govrun-<uid>` when a socket in `dir` would be too long.
pub fn short_enough(dir: PathBuf, tmp: PathBuf) -> PathBuf {
    if socket_path(&dir, Uuid::nil()).as_os_str().len() <= PATH_MAX {
        return dir;
    }
    #[cfg(unix)]
    let who = current_uid().to_string();
    #[cfg(not(unix))]
    let who = "user".to_string();
    let fallback = tmp.join(format!("govrun-{who}"));
    // A long TMPDIR too: `/tmp` is short everywhere it exists.
    #[cfg(unix)]
    if socket_path(&fallback, Uuid::nil()).as_os_str().len() > PATH_MAX {
        return PathBuf::from("/tmp").join(format!("govrun-{who}"));
    }
    fallback
}

/// Session `id`'s socket in `dir`.
pub fn socket_path(dir: &Path, id: Uuid) -> PathBuf {
    dir.join(format!("{id}.sock"))
}

/// Session `id`'s named pipe.
#[cfg(windows)]
pub fn pipe_name(id: Uuid) -> String {
    format!(r"\\.\pipe\govrun-{id}")
}

// ---- messages ---------------------------------------------------------------

/// A client's first line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hello {
    /// A screen of `cols` x `rows`.
    Screen { cols: u16, rows: u16 },
    /// The screen count and sizes, then close.
    Query,
}

/// A screen's first line.
pub fn hello_line(cols: u16, rows: u16) -> String {
    format!("{}\n", json!({"v": VERSION, "size": [cols, rows]}))
}

/// Set to `1` on the `govrun attach` a launcher grown from a harness runs
/// in that session's tile: the screen passes Ctrl-C and Ctrl-\ to the
/// session instead of detaching. Not a secret: the harness decides which
/// screen is the first (see [`vouch_line`]), never this variable.
pub const FIRST_SCREEN_ENV: &str = "GOVRUN_FIRST_SCREEN";

/// The variable naming the session a launcher opened by a growing
/// harness hosts as its first tile (the session's task id).
pub const GROW_TASK_ENV: &str = "GOVRUN_GROW_TASK";

/// The launcher a harness grew into vouches for its tile: its first line
/// carries the one-time token the harness handed it on its standard
/// input (never the environment, argv or disk). Answered `ok` or `no`,
/// then closed; on `ok` the next screen the launcher itself started is
/// the session's first screen.
pub fn vouch_line(token: &str) -> String {
    format!("{}\n", json!({"v": VERSION, "vouch": token}))
}

/// The token a vouch line carries, if the line is one.
pub fn hello_vouch(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return None;
    }
    let t = v.get("vouch")?.as_str()?.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Vouches for this launcher's tile on session `id`: true when the
/// harness answered `ok`.
pub fn vouch(dir: &Path, id: Uuid, token: &str) -> io::Result<bool> {
    let mut s = connect(dir, id)?;
    // Refused or closed without a word (a harness closes a peer it will
    // not hear at once, so setting the timeout or the write itself may
    // fail with "not connected"): no.
    if set_read_timeout(&s, Some(Duration::from_secs(2))).is_err() {
        return Ok(false);
    }
    if s.write_all(vouch_line(token).as_bytes()).is_err() {
        return Ok(false);
    }
    Ok(read_line_limited(&mut s, 16).is_ok_and(|l| l.trim() == "ok"))
}

/// The descriptor the launcher a harness grew into reads its one-time
/// token from: a pipe the harness writes once and closes. Never the
/// environment, argv or disk; the terminal stays on 0, 1 and 2.
pub const TOKEN_FD: i32 = 3;

/// Spawns `cmd` with a pipe on [`TOKEN_FD`]; returns the child and the
/// pipe's writing end (only the child holds the reading end).
#[cfg(unix)]
pub fn spawn_with_token_pipe(
    cmd: &mut std::process::Command,
) -> io::Result<(std::process::Child, std::fs::File)> {
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    let (r, w) = {
        // No other child starts while the pipe is not yet close-on-exec.
        let _handing = govrun_core::spawnlock::handing();
        cloexec_pipe()?
    };
    // SAFETY: `w` is this process's own new descriptor, owned from here.
    let writer = unsafe { std::fs::File::from_raw_fd(w) };
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if r == TOKEN_FD {
                if libc::fcntl(r, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
            } else if libc::dup2(r, TOKEN_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn();
    // SAFETY: the reading end is the child's now (or nobody's).
    unsafe { libc::close(r) };
    Ok((child?, writer))
}

/// A pipe whose two ends are close-on-exec: made so at once on Linux
/// (pipe2), set right after elsewhere (the caller holds
/// [`govrun_core::spawnlock::handing`] meanwhile).
#[cfg(unix)]
fn cloexec_pipe() -> io::Result<(libc::c_int, libc::c_int)> {
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: `fds` has room for the two descriptors pipe2(2) writes.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // SAFETY: `fds` has room for the two descriptors pipe(2) writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: an open descriptor; only its close-on-exec flag
            // changes.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    Ok((fds[0], fds[1]))
}

/// Reads the token from [`TOKEN_FD`] when it is a pipe, and closes it.
#[cfg(unix)]
pub fn read_token_pipe() -> io::Result<String> {
    use std::os::fd::FromRawFd;
    // SAFETY: an all-zero stat is a valid value of the plain struct.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is valid for writing.
    if unsafe { libc::fstat(TOKEN_FD, &mut st) } < 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFIFO
    {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no token pipe"));
    }
    // SAFETY: descriptor 3 is the pipe the harness handed this process;
    // owned (and closed) here.
    let pipe = unsafe { std::fs::File::from_raw_fd(TOKEN_FD) };
    let mut token = String::new();
    pipe.take(256).read_to_string(&mut token)?;
    Ok(token.trim().to_string())
}

/// The descriptor the launcher a harness grew into keeps for the release
/// (`/launcher off`): one end of a socket pair whose other end only that
/// harness holds. The harness asks [`RELEASE_ASK`]; the launcher answers
/// [`RELEASE_OK`] (and closes, letting go of the terminal) or
/// [`RELEASE_BUSY`] (other sessions are open in it).
pub const RELEASE_FD: i32 = 4;

/// The harness's line: let go of this terminal.
pub const RELEASE_ASK: &str = "release";
/// The launcher's answer: it lets go and closes.
pub const RELEASE_OK: &str = "ok";
/// The launcher's answer: other sessions are open in it, it stays.
pub const RELEASE_BUSY: &str = "busy";

/// How long the harness waits for the launcher's answer.
pub const RELEASE_WAIT: Duration = Duration::from_secs(3);

/// [`spawn_with_token_pipe`], plus a socket pair on [`RELEASE_FD`]:
/// returns the child, the token pipe's writing end and this side of the
/// pair (only the child holds the other end; both are close-on-exec here,
/// so nothing else this process starts inherits them).
#[cfg(unix)]
pub fn spawn_with_token_and_release(
    cmd: &mut std::process::Command,
) -> io::Result<(
    std::process::Child,
    std::fs::File,
    std::os::unix::net::UnixStream,
)> {
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
    use std::os::unix::process::CommandExt;
    // No other child starts until all four descriptors are
    // close-on-exec (a tool's shell forked in between would keep them).
    let (ours, tok, w, rel) = {
        let _handing = govrun_core::spawnlock::handing();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        let (tok, w) = cloexec_pipe()?;
        let rel = theirs.into_raw_fd();
        for fd in [rel, ours.as_raw_fd()] {
            // SAFETY: an open descriptor; only its close-on-exec flag
            // changes.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        (ours, tok, w, rel)
    };
    // SAFETY: `w` is this process's own new descriptor, owned from here.
    let writer = unsafe { std::fs::File::from_raw_fd(w) };
    // SAFETY: only async-signal-safe calls between fork and exec. Both
    // ends are first copied above the two targets, so neither placing
    // overwrites the other whatever numbers they had.
    unsafe {
        cmd.pre_exec(move || {
            let high_tok = libc::fcntl(tok, libc::F_DUPFD, 10);
            let high_rel = libc::fcntl(rel, libc::F_DUPFD, 10);
            if high_tok < 0 || high_rel < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(high_tok, TOKEN_FD) < 0 || libc::dup2(high_rel, RELEASE_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            libc::close(high_tok);
            libc::close(high_rel);
            Ok(())
        });
    }
    let child = cmd.spawn();
    // SAFETY: the reading end and the child's socket are the child's now
    // (or nobody's).
    unsafe {
        libc::close(tok);
        libc::close(rel);
    }
    Ok((child?, writer, ours))
}

/// The launcher's end of the release pair ([`RELEASE_FD`]), when it is a
/// socket whose other end is this process's parent (the harness that
/// started it: the vouch) and this user. Taken once and made
/// close-on-exec, so no process the launcher starts inherits it.
#[cfg(unix)]
pub fn take_release_socket() -> Option<std::os::unix::net::UnixStream> {
    use std::os::fd::FromRawFd;
    // SAFETY: an all-zero stat is a valid value of the plain struct.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is valid for writing.
    if unsafe { libc::fstat(RELEASE_FD, &mut st) } < 0
        || (st.st_mode & libc::S_IFMT) != libc::S_IFSOCK
    {
        return None;
    }
    // SAFETY: descriptor 4 is the socket the harness handed this process;
    // owned (and closed) here.
    let s = unsafe { std::os::unix::net::UnixStream::from_raw_fd(RELEASE_FD) };
    // SAFETY: an open descriptor; only its close-on-exec flag changes.
    unsafe { libc::fcntl(RELEASE_FD, libc::F_SETFD, libc::FD_CLOEXEC) };
    // SAFETY: getppid has no preconditions.
    let parent = u32::try_from(unsafe { libc::getppid() }).ok()?;
    match peer(&s) {
        Ok((uid, pid)) if uid == current_uid() && pid == parent => Some(s),
        _ => None,
    }
}

/// The harness's side: asks the launcher on `s` to let go of the
/// terminal. True when it will ([`RELEASE_OK`]); false when other
/// sessions keep it ([`RELEASE_BUSY`]).
pub fn ask_release(s: &mut (impl Read + Write)) -> io::Result<bool> {
    s.write_all(format!("{RELEASE_ASK}\n").as_bytes())?;
    s.flush()?;
    let line = read_line_limited(s, 16)?;
    match line.trim() {
        RELEASE_OK => Ok(true),
        RELEASE_BUSY => Ok(false),
        other => Err(io::Error::other(format!(
            "the launcher answered {:?}",
            other.chars().take(16).collect::<String>()
        ))),
    }
}

/// The launcher's side: answers each [`RELEASE_ASK`] on `s` with
/// `answer()` until the harness closes its end. Anything else ends it.
pub fn serve_release(mut s: impl Read + Write, answer: impl Fn() -> bool) {
    loop {
        let Ok(line) = read_line_limited(&mut s, 16) else {
            return;
        };
        if line.trim() != RELEASE_ASK {
            return;
        }
        let reply = if answer() { RELEASE_OK } else { RELEASE_BUSY };
        if s.write_all(format!("{reply}\n").as_bytes()).is_err() || s.flush().is_err() {
            return;
        }
        if reply == RELEASE_OK {
            return;
        }
    }
}

/// Equal in time that does not depend on where two tokens differ.
pub fn same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A query's first line.
pub fn query_line() -> String {
    format!("{}\n", json!({"v": VERSION, "query": "screens"}))
}

fn side(v: Option<&Value>) -> Option<u16> {
    let n = v?.as_u64()?;
    (1..=u64::from(SIDE_MAX)).contains(&n).then_some(n as u16)
}

fn size_of(v: Option<&Value>) -> Option<(u16, u16)> {
    let a = v?.as_array()?;
    if a.len() != 2 {
        return None;
    }
    Some((side(a.first())?, side(a.get(1))?))
}

/// Parses a first line; `Err` says why it is refused.
pub fn parse_hello(line: &str) -> Result<Hello, String> {
    let v: Value = serde_json::from_str(line.trim()).map_err(|_| "not json".to_string())?;
    match v.get("v").and_then(Value::as_u64) {
        Some(VERSION) => {}
        Some(n) => return Err(format!("protocol {n}, this harness speaks {VERSION}")),
        None => return Err("no protocol version".to_string()),
    }
    if v.get("query").and_then(Value::as_str) == Some("screens") {
        return Ok(Hello::Query);
    }
    let (cols, rows) = size_of(v.get("size")).ok_or("no size")?;
    let (cols, rows) = clamp_size(cols, rows);
    Ok(Hello::Screen { cols, rows })
}

/// A query's answer: the screens' sizes, the harness's own first.
pub fn screens_reply(sizes: &[(u16, u16)]) -> String {
    let s: Vec<[u16; 2]> = sizes.iter().map(|(c, r)| [*c, *r]).collect();
    format!(
        "{}\n",
        json!({"v": VERSION, "screens": s.len(), "sizes": s})
    )
}

/// The sizes in a query's answer.
pub fn parse_screens_reply(line: &str) -> Option<Vec<(u16, u16)>> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return None;
    }
    v.get("sizes")?
        .as_array()?
        .iter()
        .map(|s| size_of(Some(s)))
        .collect()
}

/// One decoded input line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    Event(Event),
    /// The screen's new size.
    Size(u16, u16),
}

fn code_str(c: KeyCode) -> Option<String> {
    Some(match c {
        KeyCode::Char(ch) => format!("c{ch}"),
        KeyCode::F(n) => format!("f{n}"),
        KeyCode::Enter => "enter".into(),
        KeyCode::Esc => "esc".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Tab => "tab".into(),
        KeyCode::BackTab => "backtab".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Insert => "insert".into(),
        _ => return None,
    })
}

fn code_of(s: &str) -> Option<KeyCode> {
    if let Some(rest) = s.strip_prefix('c') {
        let mut it = rest.chars();
        if let (Some(ch), None) = (it.next(), it.next()) {
            return Some(KeyCode::Char(ch));
        }
    }
    if let Some(n) = s.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return Some(KeyCode::F(n));
    }
    Some(match s {
        "enter" => KeyCode::Enter,
        "esc" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "delete" => KeyCode::Delete,
        "insert" => KeyCode::Insert,
        _ => return None,
    })
}

fn button_str(b: MouseButton) -> &'static str {
    match b {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

fn button_of(s: &str) -> Option<MouseButton> {
    Some(match s {
        "left" => MouseButton::Left,
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => return None,
    })
}

/// One input line for `ev` (with its newline); `None` for what a screen
/// never sends (focus changes; a resize goes as [`size_line`]).
pub fn encode_event(ev: &Event) -> Option<String> {
    let v = match ev {
        Event::Key(k) => {
            let kind = match k.kind {
                KeyEventKind::Press => "press",
                KeyEventKind::Repeat => "repeat",
                KeyEventKind::Release => "release",
            };
            json!({"key": code_str(k.code)?, "mods": k.modifiers.bits(), "kind": kind})
        }
        Event::Mouse(m) => {
            let (kind, button) = match m.kind {
                MouseEventKind::Down(b) => ("down", Some(b)),
                MouseEventKind::Up(b) => ("up", Some(b)),
                MouseEventKind::Drag(b) => ("drag", Some(b)),
                MouseEventKind::Moved => ("moved", None),
                MouseEventKind::ScrollUp => ("scrollup", None),
                MouseEventKind::ScrollDown => ("scrolldown", None),
                MouseEventKind::ScrollLeft => ("scrollleft", None),
                MouseEventKind::ScrollRight => ("scrollright", None),
            };
            json!({
                "mouse": kind,
                "button": button.map(button_str),
                "col": m.column,
                "row": m.row,
                "mods": m.modifiers.bits(),
            })
        }
        Event::Paste(s) => json!({"paste": s}),
        _ => return None,
    };
    Some(format!("{v}\n"))
}

/// A resize line.
pub fn size_line(cols: u16, rows: u16) -> String {
    format!("{}\n", json!({"size": [cols, rows]}))
}

/// Decodes one input line; `None` for anything malformed.
pub fn decode_line(line: &str) -> Option<Incoming> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if let Some((c, r)) = size_of(v.get("size")) {
        let (c, r) = clamp_size(c, r);
        return Some(Incoming::Size(c, r));
    }
    if let Some(p) = v.get("paste").and_then(Value::as_str) {
        return Some(Incoming::Event(Event::Paste(p.to_string())));
    }
    let mods = v
        .get("mods")
        .and_then(Value::as_u64)
        .and_then(|m| u8::try_from(m).ok())
        .map(KeyModifiers::from_bits_truncate)
        .unwrap_or(KeyModifiers::NONE);
    if let Some(k) = v.get("key").and_then(Value::as_str) {
        let kind = match v.get("kind").and_then(Value::as_str) {
            Some("repeat") => KeyEventKind::Repeat,
            Some("release") => KeyEventKind::Release,
            _ => KeyEventKind::Press,
        };
        return Some(Incoming::Event(Event::Key(KeyEvent {
            code: code_of(k)?,
            modifiers: mods,
            kind,
            state: KeyEventState::NONE,
        })));
    }
    let kind = v.get("mouse").and_then(Value::as_str)?;
    let button = || v.get("button").and_then(Value::as_str).and_then(button_of);
    let kind = match kind {
        "down" => MouseEventKind::Down(button()?),
        "up" => MouseEventKind::Up(button()?),
        "drag" => MouseEventKind::Drag(button()?),
        "moved" => MouseEventKind::Moved,
        "scrollup" => MouseEventKind::ScrollUp,
        "scrolldown" => MouseEventKind::ScrollDown,
        "scrollleft" => MouseEventKind::ScrollLeft,
        "scrollright" => MouseEventKind::ScrollRight,
        _ => return None,
    };
    let at = |k: &str| {
        v.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
    };
    Some(Incoming::Event(Event::Mouse(MouseEvent {
        kind,
        column: at("col")?,
        row: at("row")?,
        modifiers: mods,
    })))
}

/// Ctrl-\: detaches a screen (the harness keeps running). Terminals
/// report it as `\` or as `4` with Control.
pub fn is_detach(k: &KeyEvent) -> bool {
    k.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(k.code, KeyCode::Char('\\') | KeyCode::Char('4'))
}

/// Splits a byte stream into lines, dropping any over [`LINE_MAX`].
#[derive(Debug, Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
    skipping: bool,
}

impl LineSplitter {
    /// The complete lines in `chunk` (and what came before it).
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in chunk {
            if b == b'\n' {
                if !self.skipping {
                    out.push(String::from_utf8_lossy(&self.buf).into_owned());
                }
                self.buf.clear();
                self.skipping = false;
            } else if !self.skipping {
                self.buf.push(b);
                if self.buf.len() > LINE_MAX {
                    self.buf.clear();
                    self.skipping = true;
                }
            }
        }
        out
    }
}

/// Reads one line of at most `max` bytes, byte by byte so nothing after
/// it is consumed.
pub fn read_line_limited(r: &mut impl Read, max: usize) -> io::Result<String> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match r.read(&mut b)? {
            0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed")),
            _ if b[0] == b'\n' => break,
            _ => {
                line.push(b[0]);
                if line.len() > max {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
                }
            }
        }
    }
    String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not utf-8"))
}

// ---- the link ---------------------------------------------------------------

/// Both directions of a connection as channels: the bytes that arrive,
/// and a queue of bytes to send. The incoming side disconnects when the
/// peer closes; dropping `outgoing` closes the connection.
pub struct Link {
    pub incoming: Receiver<Vec<u8>>,
    pub outgoing: SyncSender<Vec<u8>>,
}

/// What a harness refuses beyond another user's peers: its own
/// descendants (the agent's tools run as this user too), and, for a
/// screen, a process working in or run from the task's workspace.
#[derive(Debug, Clone, Default)]
pub struct Guard {
    /// The harness's process id.
    pub harness_pid: u32,
    /// The task's workspace.
    pub workspace: Option<PathBuf>,
    /// The harness's own binary (a govrun built in the workspace attaches).
    pub own_exe: Option<PathBuf>,
}

/// The longest parent chain walked.
const CHAIN_MAX: usize = 256;

impl Guard {
    /// This process, for `workspace`.
    pub fn here(workspace: Option<PathBuf>) -> Guard {
        Guard {
            harness_pid: std::process::id(),
            workspace: workspace.map(|w| w.canonicalize().unwrap_or(w)),
            own_exe: std::env::current_exe()
                .ok()
                .map(|e| e.canonicalize().unwrap_or(e)),
        }
    }

    /// True when the harness is an ancestor of `pid` (the harness itself
    /// is not its own descendant: its code is the harness's).
    pub fn descendant(&self, pid: u32, parent_of: &dyn Fn(u32) -> Option<u32>) -> bool {
        if pid == self.harness_pid {
            return false;
        }
        let mut at = pid;
        for _ in 0..CHAIN_MAX {
            match parent_of(at) {
                Some(p) if p == self.harness_pid => return true,
                Some(p) if p > 1 && p != at => at = p,
                _ => return false,
            }
        }
        false
    }

    /// True when `pid` works in the workspace, or runs a program from it
    /// other than the harness's own binary.
    pub fn inside_workspace(
        &self,
        pid: u32,
        cwd_of: &dyn Fn(u32) -> Option<PathBuf>,
        exe_of: &dyn Fn(u32) -> Option<PathBuf>,
    ) -> bool {
        let Some(ws) = &self.workspace else {
            return false;
        };
        if pid == self.harness_pid {
            return false;
        }
        if cwd_of(pid).is_some_and(|c| c.starts_with(ws)) {
            return true;
        }
        exe_of(pid).is_some_and(|e| e.starts_with(ws) && self.own_exe.as_ref() != Some(&e))
    }

    /// Why peer `pid` may not attach as a screen; `None` when it may.
    pub fn refuse_screen(&self, pid: u32) -> Option<&'static str> {
        if self.descendant(pid, &parent_pid) {
            return Some("a process the harness started");
        }
        if self.inside_workspace(pid, &process_cwd, &process_exe) {
            return Some("a process working in the task's workspace");
        }
        None
    }
}

/// `pid`'s parent (Linux: `/proc/<pid>/stat`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ppid ...`: comm may hold spaces and brackets.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// `pid`'s working folder.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// `pid`'s program.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// `pid`'s parent (macOS: `proc_pidinfo`).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn parent_pid(pid: u32) -> Option<u32> {
    // SAFETY: an all-zero proc_bsdinfo is a valid value of the plain struct.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is valid for `size` bytes; the call writes at most that.
    let n = unsafe {
        libc::proc_pidinfo(
            i32::try_from(pid).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (n == size).then_some(info.pbi_ppid)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn c_path(raw: &[libc::c_char]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let bytes: Vec<u8> = raw
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

/// `pid`'s working folder.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    // SAFETY: an all-zero proc_vnodepathinfo is a valid value.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: `info` is valid for `size` bytes; the call writes at most that.
    let n = unsafe {
        libc::proc_pidinfo(
            i32::try_from(pid).ok()?,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut info as *mut libc::proc_vnodepathinfo).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let flat: Vec<libc::c_char> = info.pvi_cdir.vip_path.iter().flatten().copied().collect();
    c_path(&flat)
}

/// `pid`'s program.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    let mut buf = vec![0 as libc::c_char; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is valid for its length; the call writes at most that.
    let n = unsafe {
        libc::proc_pidpath(
            i32::try_from(pid).ok()?,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    if n <= 0 {
        return None;
    }
    c_path(&buf)
}

/// Unknown here: no process is taken for a descendant (the uid check
/// and the screen limits still stand).
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    windows
)))]
pub fn parent_pid(_pid: u32) -> Option<u32> {
    None
}

/// See [`parent_pid`].
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
pub fn process_cwd(_pid: u32) -> Option<PathBuf> {
    None
}

/// See [`parent_pid`].
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    windows
)))]
pub fn process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

/// The user id of this process.
#[cfg(unix)]
pub fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    /// A connection to or from a harness.
    pub type Stream = UnixStream;

    /// The uid at the other end of `s`.
    pub fn peer_uid(s: &UnixStream) -> io::Result<u32> {
        peer(s).map(|(uid, _)| uid)
    }

    /// The uid and process id at the other end of `s`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn peer(s: &UnixStream) -> io::Result<(u32, u32)> {
        let mut cred = libc::ucred {
            pid: 0,
            uid: u32::MAX,
            gid: u32::MAX,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` is a valid ucred and `len` its size; the kernel
        // writes at most `len` bytes.
        let rc = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let pid = u32::try_from(cred.pid).map_err(|_| io::Error::other("no peer pid"))?;
        Ok((cred.uid, pid))
    }

    /// The uid and process id at the other end of `s`.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn peer(s: &UnixStream) -> io::Result<(u32, u32)> {
        // SAFETY: an all-zero xucred is a valid value of the plain struct.
        let mut cred: libc::xucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::xucred>() as libc::socklen_t;
        // SAFETY: `cred` is a valid xucred and `len` its size; the kernel
        // writes at most `len` bytes.
        let rc = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERCRED,
                (&mut cred as *mut libc::xucred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if cred.cr_version != libc::XUCRED_VERSION {
            return Err(io::Error::other("unknown peer credential version"));
        }
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: `pid` is a valid pid_t and `len` its size.
        let rc = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let pid = u32::try_from(pid).map_err(|_| io::Error::other("no peer pid"))?;
        Ok((cred.cr_uid, pid))
    }

    /// The uid at the other end of `s`: unknown on this system, so every
    /// peer is refused.
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    )))]
    pub fn peer(_s: &UnixStream) -> io::Result<(u32, u32)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "peer credentials unknown on this system",
        ))
    }

    /// Makes `dir` a folder only this user can open: created 0700, and
    /// refused when it is a link or another user's.
    pub fn private_dir(dir: &Path) -> io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let m = std::fs::symlink_metadata(dir)?;
        if m.file_type().is_symlink() || !m.is_dir() {
            return Err(io::Error::other(format!(
                "{} is not a plain folder",
                dir.display()
            )));
        }
        if m.uid() != current_uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} belongs to another user", dir.display()),
            ));
        }
        if m.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// True when `path` is a socket nothing answers on.
    fn stale(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
            && UnixStream::connect(path).is_err()
    }

    /// [`stale`], asked twice [`STALE_RETRY`] apart (a busy harness may
    /// miss one connect).
    fn stale_twice(path: &Path) -> bool {
        if !stale(path) {
            return false;
        }
        std::thread::sleep(STALE_RETRY);
        stale(path)
    }

    /// A harness's listening socket; removed when dropped.
    pub struct Listener {
        inner: UnixListener,
        path: PathBuf,
        uid: u32,
        guard: Guard,
    }

    impl Listener {
        /// Listens for session `id` in `dir`, admitting this user alone.
        pub fn bind(dir: &Path, id: Uuid) -> io::Result<Listener> {
            Self::bind_for(dir, id, current_uid())
        }

        /// [`Listener::bind`] admitting peers of `uid` alone (tests use
        /// another uid to see a peer refused).
        pub fn bind_for(dir: &Path, id: Uuid, uid: u32) -> io::Result<Listener> {
            private_dir(dir)?;
            let path = socket_path(dir, id);
            if let Ok(m) = std::fs::symlink_metadata(&path) {
                if !m.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} is not a socket", path.display()),
                    ));
                }
                if !stale(&path) {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "another harness listens for this session",
                    ));
                }
                std::fs::remove_file(&path)?;
            }
            let inner = UnixListener::bind(&path)?;
            // The folder is 0700, so nobody else reached it meanwhile.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Listener {
                inner,
                path,
                uid,
                guard: Guard::here(None),
            })
        }

        /// The same session under a new id (`/clear` begins one): the new
        /// path is bound in the same private folder, admitting the same
        /// user and refusing what the same guard names, then this
        /// socket's path is removed (a failed bind leaves it serving).
        /// This listener answers nobody new
        /// after it (its path is gone); its owner stops its accept loop
        /// and drops it, which never touches the new path.
        pub fn rebind(&self, id: Uuid) -> io::Result<Listener> {
            let next = self.successor(id)?;
            self.unlink();
            Ok(next)
        }

        /// The listener for `id` in the same private folder, admitting
        /// the same user and refusing what the same guard names; this
        /// one's path is untouched (a failure changes nothing).
        pub fn successor(&self, id: Uuid) -> io::Result<Listener> {
            let dir = self
                .path
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no socket folder"))?;
            Ok(Self::bind_for(&dir, id, self.uid)?.with_guard(self.guard.clone()))
        }

        /// Removes this listener's path: it answers nobody new after.
        pub fn unlink(&self) {
            let _ = std::fs::remove_file(&self.path);
        }

        /// Refuses what `guard` names (the workspace check is the
        /// caller's, per screen: see [`Listener::guard_of`]).
        pub fn with_guard(mut self, guard: Guard) -> Listener {
            self.guard = guard;
            self
        }

        /// What this listener refuses.
        pub fn guard_of(&self) -> &Guard {
            &self.guard
        }

        /// The socket's path.
        pub fn path(&self) -> &Path {
            &self.path
        }

        /// The next connection. A peer of another user, or one the
        /// harness started (the agent's own tools), is closed before a
        /// byte is read (`PermissionDenied`).
        pub fn accept(&self) -> io::Result<Stream> {
            self.accept_peer().map(|(s, _)| s)
        }

        /// [`Listener::accept`], with the peer's process id.
        pub fn accept_peer(&self) -> io::Result<(Stream, u32)> {
            let (s, pid, descendant) = self.accept_peer_marked()?;
            if descendant {
                let _ = s.shutdown(std::net::Shutdown::Both);
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "a process the harness started was refused",
                ));
            }
            Ok((s, pid))
        }

        /// [`Listener::accept_peer`], a process the harness started
        /// reported (`true`) instead of refused: the harness's own session
        /// socket refuses it unless it is the launcher the harness grew
        /// into, or that launcher's tile. A peer of another user, or of
        /// unknown identity, is still refused here.
        pub fn accept_peer_marked(&self) -> io::Result<(Stream, u32, bool)> {
            let (s, _) = self.inner.accept()?;
            let refuse = |why: &str| {
                let _ = s.shutdown(std::net::Shutdown::Both);
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    why.to_string(),
                ))
            };
            match peer(&s) {
                Ok((uid, _)) if uid != self.uid => refuse("a peer of another user was refused"),
                Ok((_, pid)) => {
                    let descendant = self.guard.descendant(pid, &parent_pid);
                    Ok((s, pid, descendant))
                }
                Err(_) => refuse("a peer of unknown identity was refused"),
            }
        }

        /// Wakes a blocked [`Listener::accept`] (on the way out).
        pub fn wake(&self) {
            let _ = UnixStream::connect(&self.path);
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Connects to session `id`: the socket must be this user's, and so
    /// must the process answering on it.
    pub fn connect(dir: &Path, id: Uuid) -> io::Result<Stream> {
        let path = socket_path(dir, id);
        let m = std::fs::symlink_metadata(&path)?;
        if !m.file_type().is_socket() || m.uid() != current_uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not this user's session socket",
            ));
        }
        let s = UnixStream::connect(&path)?;
        if peer_uid(&s)? != current_uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the harness on that socket is another user's",
            ));
        }
        Ok(s)
    }

    /// True when session `id` has a socket in `dir`.
    pub fn exists(dir: &Path, id: Uuid) -> bool {
        std::fs::symlink_metadata(socket_path(dir, id)).is_ok_and(|m| m.file_type().is_socket())
    }

    /// The sessions listening in `dir`, and the stale sockets removed
    /// (each tried twice first). Only `govrun doctor --fix` and the
    /// launcher's start-up call this; listings call [`scan`].
    pub fn sweep(dir: &Path) -> (Vec<Uuid>, Vec<PathBuf>) {
        let (live, stale) = scan(dir);
        let removed = stale
            .into_iter()
            .filter(|p| stale_twice(p) && std::fs::remove_file(p).is_ok())
            .collect();
        (live, removed)
    }

    /// The sessions listening in `dir`, and the stale sockets found
    /// (nothing removed).
    pub fn scan(dir: &Path) -> (Vec<Uuid>, Vec<PathBuf>) {
        let mut live = Vec::new();
        let mut stale_found = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (live, stale_found);
        };
        for e in rd.filter_map(Result::ok) {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("sock") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let is_sock = std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.file_type().is_socket() && m.uid() == current_uid());
            if !is_sock {
                continue;
            }
            if stale(&path) {
                stale_found.push(path);
            } else {
                live.push(id);
            }
        }
        live.sort();
        stale_found.sort();
        (live, stale_found)
    }

    /// Ends a peer's wait for its first line from another thread (a
    /// harness making room for a newer peer): the read fails at once.
    pub struct Evict {
        conn: Option<Stream>,
    }

    impl Evict {
        /// The handle for `s`'s handshake.
        pub fn of(s: &Stream) -> Evict {
            Evict {
                conn: s.try_clone().ok(),
            }
        }

        /// Closes the connection: a blocked [`read_hello`] returns.
        pub fn evict(&self) {
            if let Some(c) = &self.conn {
                let _ = c.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    /// [`read_hello`] that ends early when `evict` is used.
    pub fn read_hello_with(s: &mut Stream, _evict: &Evict) -> io::Result<String> {
        read_hello(s)
    }

    /// Reads a client's first line, waiting at most [`HELLO_WAIT`].
    pub fn read_hello(s: &mut Stream) -> io::Result<String> {
        s.set_read_timeout(Some(HELLO_WAIT))?;
        let line = read_line_limited(s, HELLO_MAX);
        s.set_read_timeout(None)?;
        line
    }

    /// Sets how long a read on `s` may wait (`None`: forever).
    pub fn set_read_timeout(s: &Stream, t: Option<Duration>) -> io::Result<()> {
        s.set_read_timeout(t)
    }

    /// Pumps `s` through two threads: one reads, one writes.
    pub fn link(s: Stream) -> io::Result<Link> {
        let mut reader = s.try_clone()?;
        let mut writer = s;
        // A peer that stops reading cannot hold the writer forever.
        writer.set_write_timeout(Some(WRITE_WAIT))?;
        // Bounded: a peer that sends faster than the harness reads is
        // dropped once [`QUEUE`] chunks wait, never buffered without end.
        let (in_tx, incoming) = mpsc::sync_channel::<Vec<u8>>(QUEUE);
        let (outgoing, out_rx) = mpsc::sync_channel::<Vec<u8>>(QUEUE);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if in_tx.try_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = reader.shutdown(std::net::Shutdown::Both);
        });
        std::thread::spawn(move || {
            for chunk in out_rx {
                if writer.write_all(&chunk).is_err() {
                    break;
                }
            }
            let _ = writer.shutdown(std::net::Shutdown::Both);
        });
        Ok(Link { incoming, outgoing })
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{
        ERROR_PIPE_CONNECTED, ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{
        CopySid, EqualSid, GetLengthSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
        GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, PeekNamedPipe, WaitNamedPipeW,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    /// A connection to or from a harness: one end of a named pipe.
    pub struct Stream(OwnedHandle);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl Stream {
        fn raw(&self) -> HANDLE {
            self.0.as_raw_handle() as HANDLE
        }

        /// Bytes waiting to be read; `Err` once the pipe is broken.
        fn available(&self) -> io::Result<u32> {
            let mut avail = 0u32;
            // SAFETY: the handle is an open pipe; only the count is read.
            let ok = unsafe {
                PeekNamedPipe(
                    self.raw(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(avail)
        }
    }

    impl Read for Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut n = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `buf` is valid for `len` bytes; synchronous read.
            let ok = unsafe {
                ReadFile(
                    self.raw(),
                    buf.as_mut_ptr(),
                    len,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE as i32)
                {
                    return Ok(0);
                }
                return Err(e);
            }
            Ok(n as usize)
        }
    }

    impl Write for Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut n = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `buf` is valid for `len` bytes; synchronous write.
            let ok =
                unsafe { WriteFile(self.raw(), buf.as_ptr(), len, &mut n, std::ptr::null_mut()) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(n as usize)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// This user's SID as a string (`S-1-5-21-...`).
    fn user_sid() -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo handle of this process; `token` receives a
        // handle closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `token` is the open handle from above.
        let token = unsafe { OwnedHandle::from_raw_handle(token as _) };
        let mut buf = vec![0u8; 256];
        let mut len = 0u32;
        // SAFETY: `buf` is valid for its length; the call writes a
        // TOKEN_USER and the SID it points to inside it.
        let ok = unsafe {
            GetTokenInformation(
                token.as_raw_handle() as HANDLE,
                TokenUser,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `buf` starts with a TOKEN_USER
        // (read unaligned: the Vec<u8> promises no alignment).
        let user: TOKEN_USER = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
        let mut s: *mut u16 = std::ptr::null_mut();
        // SAFETY: the SID points into `buf`, alive here; `s` receives a
        // LocalAlloc'd string freed below.
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut s) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut n = 0;
        // SAFETY: `s` is a NUL-terminated wide string.
        while unsafe { *s.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: `s` holds `n` valid u16s.
        let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, n) });
        // SAFETY: `s` came from LocalAlloc inside the call above.
        unsafe { LocalFree(s.cast()) };
        Ok(out)
    }

    /// A security descriptor admitting this user alone (freed on drop).
    struct OnlyMe(*mut core::ffi::c_void);

    impl OnlyMe {
        fn new() -> io::Result<OnlyMe> {
            let sddl = wide(&format!("D:P(A;;GA;;;{})", user_sid()?));
            let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `sddl` is NUL-terminated; `sd` receives a LocalAlloc'd
            // descriptor freed on drop.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(OnlyMe(sd))
        }
    }

    impl Drop for OnlyMe {
        fn drop(&mut self) {
            // SAFETY: allocated by LocalAlloc in `new`.
            unsafe { LocalFree(self.0) };
        }
    }

    /// A SID copied out of whatever held it.
    struct Sid(Vec<u8>);

    impl Sid {
        /// Copies the SID at `p`.
        ///
        /// # Safety
        /// `p` points to a valid SID.
        unsafe fn copy(p: PSID) -> io::Result<Sid> {
            // SAFETY: `p` is a valid SID (the caller's promise).
            let n = unsafe { GetLengthSid(p) };
            let mut v = vec![0u8; n as usize];
            // SAFETY: `v` holds `n` bytes, the SID's length.
            if unsafe { CopySid(n, v.as_mut_ptr().cast(), p) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Sid(v))
        }

        fn ptr(&self) -> PSID {
            self.0.as_ptr() as PSID
        }

        fn same_as(&self, p: PSID) -> bool {
            // SAFETY: both point to valid SIDs; EqualSid only reads them.
            unsafe { EqualSid(self.ptr(), p) != 0 }
        }
    }

    /// One token information class, as bytes.
    fn token_info(token: HANDLE, class: i32) -> io::Result<Vec<u8>> {
        let mut len = 0u32;
        // SAFETY: a size query: no buffer, only `len` is written.
        unsafe { GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: `buf` is valid for `len` bytes.
        let ok =
            unsafe { GetTokenInformation(token, class, buf.as_mut_ptr().cast(), len, &mut len) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    /// The user and the default owner of process `pid`'s token (`None`:
    /// this process).
    fn process_sids(pid: Option<u32>) -> io::Result<(Sid, Sid)> {
        let process = match pid {
            None => None,
            Some(pid) => {
                // SAFETY: opens a handle owned below.
                let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: `h` is the handle opened above.
                Some(unsafe { OwnedHandle::from_raw_handle(h as _) })
            }
        };
        let ph = match &process {
            Some(p) => p.as_raw_handle() as HANDLE,
            // SAFETY: the pseudo handle of this process.
            None => unsafe { GetCurrentProcess() },
        };
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `ph` is a process handle; `token` receives a handle
        // owned below.
        if unsafe { OpenProcessToken(ph, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `token` is the handle opened above.
        let token = unsafe { OwnedHandle::from_raw_handle(token as _) };
        let th = token.as_raw_handle() as HANDLE;
        let ub = token_info(th, TokenUser)?;
        // SAFETY: `ub` starts with a TOKEN_USER (read unaligned).
        let u: TOKEN_USER = unsafe { std::ptr::read_unaligned(ub.as_ptr().cast()) };
        // SAFETY: the SID points into `ub`, alive here.
        let user = unsafe { Sid::copy(u.User.Sid)? };
        let ob = token_info(th, TokenOwner)?;
        // SAFETY: `ob` starts with a TOKEN_OWNER (read unaligned).
        let o: TOKEN_OWNER = unsafe { std::ptr::read_unaligned(ob.as_ptr().cast()) };
        // SAFETY: the SID points into `ob`, alive here.
        let owner = unsafe { Sid::copy(o.Owner)? };
        Ok((user, owner))
    }

    /// `pid`'s parent, from a process snapshot.
    pub fn parent_pid(pid: u32) -> Option<u32> {
        // SAFETY: a snapshot handle owned below.
        let h = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: `h` is the snapshot opened above.
        let snap = unsafe { OwnedHandle::from_raw_handle(h as _) };
        let sh = snap.as_raw_handle() as HANDLE;
        // SAFETY: an all-zero PROCESSENTRY32W is a valid value.
        let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `e` is valid with its size set.
        let mut more = unsafe { Process32FirstW(sh, &mut e) } != 0;
        while more {
            if e.th32ProcessID == pid {
                return Some(e.th32ParentProcessID);
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(sh, &mut e) } != 0;
        }
        None
    }

    /// `pid`'s program.
    pub fn process_exe(pid: u32) -> Option<PathBuf> {
        // SAFETY: opens a handle owned below.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        // SAFETY: `h` is the handle opened above.
        let p = unsafe { OwnedHandle::from_raw_handle(h as _) };
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` is valid for `len` u16s.
        let ok = unsafe {
            QueryFullProcessImageNameW(
                p.as_raw_handle() as HANDLE,
                PROCESS_NAME_WIN32,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }

    /// A harness's named pipe. One instance always waits for the next
    /// client, so a client never finds the name missing between two.
    pub struct Listener {
        name: String,
        sd: OnlyMe,
        pending: std::sync::Mutex<Option<Stream>>,
        guard: Guard,
    }

    // SAFETY: the descriptor pointer is only read, by the calls that
    // create pipe instances.
    unsafe impl Send for Listener {}
    // SAFETY: as above.
    unsafe impl Sync for Listener {}

    impl Listener {
        /// Listens for session `id` (`dir` is unused: pipes have their own
        /// namespace).
        pub fn bind(_dir: &Path, id: Uuid) -> io::Result<Listener> {
            let l = Listener {
                name: pipe_name(id),
                sd: OnlyMe::new()?,
                pending: std::sync::Mutex::new(None),
                guard: Guard::here(None),
            };
            // The first instance claims the name: another harness for
            // this session fails here.
            let first = l.instance(true)?;
            *l.pending.lock().unwrap_or_else(|p| p.into_inner()) = Some(first);
            Ok(l)
        }

        /// The same session under a new id (`/clear` begins one): a new
        /// pipe named for `id`, refusing what the same guard names. The
        /// old name's instances close when this listener is dropped (its
        /// owner stops its accept loop first); pipes leave no file
        /// behind.
        pub fn rebind(&self, id: Uuid) -> io::Result<Listener> {
            Ok(Self::bind(Path::new(""), id)?.with_guard(self.guard.clone()))
        }

        /// [`Listener::rebind`]: the new pipe is created first, and this
        /// one's name stays until it is dropped.
        pub fn successor(&self, id: Uuid) -> io::Result<Listener> {
            self.rebind(id)
        }

        /// Pipes leave no file: the old name closes when its listener is
        /// dropped.
        pub fn unlink(&self) {}

        /// Refuses what `guard` names (the workspace check is the
        /// caller's, per screen).
        pub fn with_guard(mut self, guard: Guard) -> Listener {
            self.guard = guard;
            self
        }

        /// What this listener refuses.
        pub fn guard_of(&self) -> &Guard {
            &self.guard
        }

        /// The pipe's name.
        pub fn path(&self) -> &Path {
            Path::new(&self.name)
        }

        fn instance(&self, first: bool) -> io::Result<Stream> {
            let mut mode = PIPE_ACCESS_DUPLEX;
            if first {
                mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.sd.0,
                bInheritHandle: 0,
            };
            let name = wide(&self.name);
            // SAFETY: `name` is NUL-terminated and `sa` valid for the call.
            let h = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    mode,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    64 * 1024,
                    64 * 1024,
                    0,
                    &sa,
                )
            };
            if h == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `h` is the pipe instance created above.
            Ok(Stream(unsafe { OwnedHandle::from_raw_handle(h as _) }))
        }

        /// The next connection. A client the harness started (the
        /// agent's own tools) is closed before a byte is read.
        pub fn accept(&self) -> io::Result<Stream> {
            self.accept_peer().map(|(s, _)| s)
        }

        /// [`Listener::accept`], with the client's process id.
        pub fn accept_peer(&self) -> io::Result<(Stream, u32)> {
            let taken = self
                .pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            let s = match taken {
                Some(s) => s,
                None => self.instance(false)?,
            };
            // SAFETY: a synchronous connect on the instance above.
            let ok = unsafe { ConnectNamedPipe(s.raw(), std::ptr::null_mut()) };
            // SAFETY: reads the calling thread's last error.
            let connected = ok != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            // The next instance waits before this one is served.
            if let Ok(next) = self.instance(false) {
                *self.pending.lock().unwrap_or_else(|p| p.into_inner()) = Some(next);
            }
            if !connected {
                return Err(io::Error::last_os_error());
            }
            let mut pid = 0u32;
            // SAFETY: `s` is a connected server end; only `pid` is written.
            if unsafe { GetNamedPipeClientProcessId(s.raw(), &mut pid) } == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "a client of unknown identity was refused",
                ));
            }
            if self.guard.descendant(pid, &parent_pid) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "a process the harness started was refused",
                ));
            }
            Ok((s, pid))
        }

        /// [`Listener::accept_peer`]: on Windows a process the harness
        /// started is always refused (a harness never grows into the
        /// launcher in place there), so it is never reported.
        pub fn accept_peer_marked(&self) -> io::Result<(Stream, u32, bool)> {
            self.accept_peer().map(|(s, pid)| (s, pid, false))
        }

        /// Wakes a blocked [`Listener::accept`] (on the way out).
        pub fn wake(&self) {
            let _ = open(&self.name);
        }
    }

    fn open(name: &str) -> io::Result<Stream> {
        let w = wide(name);
        // SAFETY: `w` is NUL-terminated; the handle is owned below. The
        // server may identify this client, never impersonate it.
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `h` is the handle opened above.
        Ok(Stream(unsafe { OwnedHandle::from_raw_handle(h as _) }))
    }

    /// True when the process serving `s` is this user's, and so is the
    /// pipe (its owner this user, or this user's default owner).
    fn server_is_mine(s: &Stream) -> io::Result<bool> {
        let mut pid = 0u32;
        // SAFETY: `s` is an open client end; only `pid` is written.
        if unsafe { GetNamedPipeServerProcessId(s.raw(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let (me, my_owner) = process_sids(None)?;
        let (server, _) = process_sids(Some(pid))?;
        if !me.same_as(server.ptr()) {
            return Ok(false);
        }
        let mut owner: PSID = std::ptr::null_mut();
        let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `s` is an open handle; `owner` points into `sd`, freed
        // below.
        let rc = unsafe {
            GetSecurityInfo(
                s.raw(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let ok = !owner.is_null() && (me.same_as(owner) || my_owner.same_as(owner));
        // SAFETY: allocated by LocalAlloc inside GetSecurityInfo.
        unsafe { LocalFree(sd) };
        Ok(ok)
    }

    /// Connects to session `id`'s pipe: served by this user's process,
    /// owned by this user.
    pub fn connect(_dir: &Path, id: Uuid) -> io::Result<Stream> {
        let s = open(&pipe_name(id))?;
        if !server_is_mine(&s)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the harness on that pipe is another user's",
            ));
        }
        Ok(s)
    }

    /// True when session `id`'s pipe exists (without taking an instance).
    pub fn exists(_dir: &Path, id: Uuid) -> bool {
        let w = wide(&pipe_name(id));
        // SAFETY: `w` is NUL-terminated.
        let ok = unsafe { WaitNamedPipeW(w.as_ptr(), 1) };
        // SAFETY: reads the calling thread's last error.
        ok != 0 || unsafe { GetLastError() } == ERROR_SEM_TIMEOUT
    }

    /// Pipes vanish with their harness: nothing is ever stale (the live
    /// ones are found by trying each candidate's pipe, see [`exists`]).
    pub fn sweep(_dir: &Path) -> (Vec<Uuid>, Vec<PathBuf>) {
        (Vec::new(), Vec::new())
    }

    /// See [`sweep`].
    pub fn scan(_dir: &Path) -> (Vec<Uuid>, Vec<PathBuf>) {
        (Vec::new(), Vec::new())
    }

    /// Ends a peer's wait for its first line from another thread (a
    /// harness making room for a newer peer): the wait polls this flag.
    pub struct Evict {
        flag: std::sync::atomic::AtomicBool,
    }

    impl Evict {
        /// The handle for `s`'s handshake.
        pub fn of(_s: &Stream) -> Evict {
            Evict {
                flag: std::sync::atomic::AtomicBool::new(false),
            }
        }

        /// Ends the wait: [`read_hello_with`] returns an error.
        pub fn evict(&self) {
            self.flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// Reads a client's first line, waiting at most [`HELLO_WAIT`].
    pub fn read_hello(s: &mut Stream) -> io::Result<String> {
        read_hello_with(s, &Evict::of(s))
    }

    /// [`read_hello`] that ends early when `evict` is used.
    pub fn read_hello_with(s: &mut Stream, evict: &Evict) -> io::Result<String> {
        let deadline = Instant::now() + HELLO_WAIT;
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        loop {
            if evict.flag.load(std::sync::atomic::Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "evicted"));
            }
            if s.available()? == 0 {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "no first line"));
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if s.read(&mut b)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
            }
            if b[0] == b'\n' {
                break;
            }
            line.push(b[0]);
            if line.len() > HELLO_MAX {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
        }
        String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not utf-8"))
    }

    /// Timeouts do not apply to pipes (reads poll).
    pub fn set_read_timeout(_s: &Stream, _t: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    /// Pumps `s` on one thread: a synchronous pipe handle serialises its
    /// reads and writes, so reads happen only when bytes are waiting.
    pub fn link(mut s: Stream) -> io::Result<Link> {
        // Bounded as on Unix: a flooding peer is dropped.
        let (in_tx, incoming) = mpsc::sync_channel::<Vec<u8>>(QUEUE);
        let (outgoing, out_rx) = mpsc::sync_channel::<Vec<u8>>(QUEUE);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 8192];
            loop {
                let mut idle = true;
                match s.available() {
                    Err(_) => break,
                    Ok(0) => {}
                    Ok(n) => {
                        let want = (n as usize).min(buf.len());
                        match s.read(&mut buf[..want]) {
                            Ok(0) | Err(_) => break,
                            Ok(k) => {
                                if in_tx.try_send(buf[..k].to_vec()).is_err() {
                                    break;
                                }
                                idle = false;
                            }
                        }
                    }
                }
                loop {
                    match out_rx.try_recv() {
                        Ok(chunk) => {
                            if s.write_all(&chunk).is_err() {
                                return;
                            }
                            idle = false;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    }
                }
                if idle {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Ok(Link { incoming, outgoing })
    }
}

/// The screens attached to session `id` (the harness's own first), by
/// asking it; `None` when it does not answer.
pub fn query_screens(dir: &Path, id: Uuid) -> Option<Vec<(u16, u16)>> {
    let mut s = connect(dir, id).ok()?;
    set_read_timeout(&s, Some(Duration::from_millis(300))).ok()?;
    s.write_all(query_line().as_bytes()).ok()?;
    let line = read_line_limited(&mut s, 4096).ok()?;
    parse_screens_reply(&line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_the_runtime_dir_else_the_data_dir() {
        // Absolute on this platform: Windows needs a drive.
        let run = if cfg!(windows) {
            "C:/run/user/501"
        } else {
            "/run/user/501"
        };
        let xdg = |k: &str| (k == "XDG_RUNTIME_DIR").then(|| run.to_string());
        assert_eq!(
            socket_dir_from(&xdg, Some(PathBuf::from("/d"))),
            Some(PathBuf::from(run).join("govrun"))
        );
        let none = |_: &str| None;
        assert_eq!(
            socket_dir_from(&none, Some(PathBuf::from("/d"))),
            Some(PathBuf::from("/d/run"))
        );
        let relative = |_: &str| Some("run".to_string());
        assert_eq!(
            socket_dir_from(&relative, Some(PathBuf::from("/d"))),
            Some(PathBuf::from("/d/run"))
        );
    }

    #[test]
    fn hellos_round_trip_and_other_versions_are_refused() {
        assert_eq!(
            parse_hello(&hello_line(120, 40)),
            Ok(Hello::Screen {
                cols: 120,
                rows: 40
            })
        );
        assert_eq!(parse_hello(&query_line()), Ok(Hello::Query));
        // A vouch is no screen: it carries the token and nothing else.
        let v = vouch_line("t0k");
        assert!(parse_hello(&v).is_err());
        assert_eq!(hello_vouch(&v).as_deref(), Some("t0k"));
        assert_eq!(hello_vouch(&hello_line(120, 40)), None);
        assert_eq!(hello_vouch(r#"{"v":1,"vouch":" "}"#), None);
        assert_eq!(hello_vouch(r#"{"v":2,"vouch":"t0k"}"#), None);
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "abd") && !same_token("abc", "ab"));
        assert!(parse_hello(r#"{"v":2,"size":[1,1]}"#).is_err());
        assert!(parse_hello(r#"{"size":[1,1]}"#).is_err());
        assert!(parse_hello(r#"{"v":1,"size":[0,1]}"#).is_err());
        assert!(parse_hello(r#"{"v":1,"size":[5000,1]}"#).is_err());
        assert!(parse_hello("hello").is_err());
        let reply = screens_reply(&[(120, 40), (80, 24)]);
        assert_eq!(parse_screens_reply(&reply), Some(vec![(120, 40), (80, 24)]));
    }

    #[test]
    fn events_round_trip() {
        let evs = [
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            Event::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE)),
            Event::Paste("two\nlines \"quoted\"".to_string()),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 3,
                row: 9,
                modifiers: KeyModifiers::NONE,
            }),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::ALT,
            }),
        ];
        for ev in evs {
            let line = encode_event(&ev).unwrap();
            assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
            assert_eq!(decode_line(&line), Some(Incoming::Event(ev)));
        }
        assert_eq!(
            decode_line(&size_line(90, 30)),
            Some(Incoming::Size(90, 30))
        );
        assert_eq!(encode_event(&Event::FocusGained), None);
        assert_eq!(decode_line(r#"{"key":"nope"}"#), None);
        assert_eq!(decode_line("}"), None);
    }

    #[test]
    fn ctrl_backslash_detaches() {
        assert!(is_detach(&KeyEvent::new(
            KeyCode::Char('\\'),
            KeyModifiers::CONTROL
        )));
        assert!(is_detach(&KeyEvent::new(
            KeyCode::Char('4'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_detach(&KeyEvent::new(
            KeyCode::Char('\\'),
            KeyModifiers::NONE
        )));
    }

    #[test]
    fn lines_split_across_chunks_and_long_ones_are_dropped() {
        let mut s = LineSplitter::default();
        assert!(s.push(b"{\"a\"").is_empty());
        assert_eq!(s.push(b":1}\n{\"b\":2}\n{"), vec!["{\"a\":1}", "{\"b\":2}"]);
        let long = vec![b'x'; LINE_MAX + 10];
        assert!(s.push(&long).is_empty());
        assert_eq!(s.push(b"\nok\n"), vec!["ok"]);
    }

    #[test]
    fn a_long_folder_falls_back_to_the_temp_folder() {
        let short = PathBuf::from("/run/user/501/govrun");
        assert_eq!(short_enough(short.clone(), PathBuf::from("/tmp")), short);
        let long = PathBuf::from(format!("/{}", "x".repeat(80)));
        let got = short_enough(long.clone(), PathBuf::from("/tmp"));
        assert!(got.starts_with("/tmp") && got.to_string_lossy().contains("govrun-"));
        #[cfg(unix)]
        {
            let got = short_enough(long.clone(), long);
            assert!(got.to_string_lossy().starts_with("/tmp/govrun-"), "{got:?}");
        }
    }

    #[test]
    fn client_sizes_are_clamped() {
        assert_eq!(
            parse_hello(r#"{"v":1,"size":[1,1]}"#),
            Ok(Hello::Screen { cols: 20, rows: 5 })
        );
        assert_eq!(
            parse_hello(r#"{"v":1,"size":[999,999]}"#),
            Ok(Hello::Screen {
                cols: 500,
                rows: 200
            })
        );
        assert_eq!(
            decode_line(r#"{"size":[3,900]}"#),
            Some(Incoming::Size(20, 200))
        );
    }

    #[test]
    fn descendants_and_workspace_processes_are_refused() {
        // 10 is the harness; 11 its tool; 12 the tool's child; 20 another
        // terminal's process.
        let parents = |p: u32| match p {
            12 => Some(11),
            11 => Some(10),
            10 => Some(1),
            20 => Some(1),
            _ => None,
        };
        let ws = PathBuf::from("/repo");
        let g = Guard {
            harness_pid: 10,
            workspace: Some(ws.clone()),
            own_exe: Some(PathBuf::from("/usr/local/bin/govrun")),
        };
        let none = |_: u32| None;
        assert!(g.descendant(12, &parents));
        assert!(g.descendant(11, &parents));
        assert!(!g.descendant(20, &parents));
        assert!(!g.descendant(10, &parents), "the harness itself");
        let cwd = |p: u32| (p == 20).then(|| PathBuf::from("/repo/src"));
        assert!(g.inside_workspace(20, &cwd, &none));
        let exe = |p: u32| (p == 20).then(|| PathBuf::from("/repo/tools/nc"));
        assert!(g.inside_workspace(20, &none, &exe));
        let own = |p: u32| (p == 20).then(|| PathBuf::from("/usr/local/bin/govrun"));
        let elsewhere = |p: u32| (p == 20).then(|| PathBuf::from("/Users/me"));
        assert!(!g.inside_workspace(20, &elsewhere, &own));
        // The harness's own binary built inside the workspace still attaches.
        let g2 = Guard {
            own_exe: Some(PathBuf::from("/repo/target/debug/govrun")),
            ..g.clone()
        };
        let built = |p: u32| (p == 20).then(|| PathBuf::from("/repo/target/debug/govrun"));
        assert!(!g2.inside_workspace(20, &elsewhere, &built));
        // A parent loop never hangs.
        let looped = |p: u32| Some(if p == 30 { 31 } else { 30 });
        assert!(!g.descendant(30, &looped));
    }

    #[cfg(windows)]
    mod windows_pipes {
        use super::super::*;

        #[test]
        fn a_rebind_moves_the_session_to_its_new_id_and_the_old_path_goes() {
            let tmp = tempfile::tempdir().unwrap();
            let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
            let l = Listener::bind(Path::new(""), old).unwrap();
            let guard = Guard::here(Some(tmp.path().to_path_buf()));
            let l = l.with_guard(guard.clone());
            let n = l.rebind(new).unwrap();
            assert_eq!(n.path(), Path::new(&pipe_name(new)));
            assert_eq!(n.guard_of().workspace, guard.workspace);
            // The old name closes with its listener: nothing answers it.
            drop(l);
            assert!(!exists(Path::new(""), old));
            assert!(
                connect(Path::new(""), old).is_err(),
                "the old id answers nobody"
            );
            // The new one does, on the same rules.
            assert!(exists(Path::new(""), new));
            let c = connect(Path::new(""), new).unwrap();
            let s = n.accept().unwrap();
            let (a, b) = (link(s).unwrap(), link(c).unwrap());
            b.outgoing.send(b"key\n".to_vec()).unwrap();
            assert_eq!(
                a.incoming.recv_timeout(Duration::from_secs(2)).unwrap(),
                b"key\n"
            );
        }
    }

    #[cfg(unix)]
    mod unix_sockets {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        /// A temp folder short enough for a socket path (macOS's own temp
        /// folder is not).
        fn short_tmp() -> tempfile::TempDir {
            tempfile::Builder::new()
                .prefix("gr")
                .tempdir_in("/tmp")
                .unwrap()
        }

        /// A peer that floods a screen nobody reads is dropped once the
        /// incoming queue holds [`QUEUE`] frames, never buffered without
        /// bound.
        #[test]
        fn a_flooding_peer_is_dropped_when_the_incoming_queue_is_full() {
            use std::io::{Read, Write};
            let (s, mut c) = std::os::unix::net::UnixStream::pair().unwrap();
            let link = link(s).unwrap();
            c.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let chunk = vec![b'x'; 8192];
            // 2,048 full chunks or more, more than the queue holds; a write
            // that fails means the link already dropped the peer.
            for _ in 0..2048 {
                if c.write_all(&chunk).is_err() {
                    break;
                }
            }
            // Dropped: the peer reads the end of the stream.
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut one = [0u8; 1];
            assert_eq!(
                c.read(&mut one).ok(),
                Some(0),
                "the flooding peer stays connected"
            );
            assert!(link.incoming.try_iter().count() <= QUEUE);
        }

        #[test]
        fn the_socket_is_private_and_removed_with_its_listener() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            let id = Uuid::new_v4();
            let l = Listener::bind(&dir, id).unwrap();
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(l.path()), 0o600);
            assert!(exists(&dir, id));
            assert_eq!(sweep(&dir).0, vec![id]);
            drop(l);
            assert!(!exists(&dir, id));
        }

        #[test]
        fn a_rebind_moves_the_session_to_its_new_id_and_the_old_path_goes() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
            let l = Listener::bind(&dir, old).unwrap();
            let guard = Guard::here(Some(tmp.path().to_path_buf()));
            let l = l.with_guard(guard.clone());
            let n = l.rebind(new).unwrap();
            // The old path is gone at once: nothing to sweep, nothing to
            // reach.
            assert!(!exists(&dir, old));
            let e = connect(&dir, old).expect_err("the old id answers nobody");
            assert_eq!(e.kind(), io::ErrorKind::NotFound);
            // The same rules hold on the new one: private, this user's,
            // the same guard.
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(n.path()), 0o600);
            assert_eq!(n.guard_of().workspace, guard.workspace);
            let c = connect(&dir, new).unwrap();
            let s = n.accept().unwrap();
            let (a, b) = (link(s).unwrap(), link(c).unwrap());
            b.outgoing.send(b"key\n".to_vec()).unwrap();
            assert_eq!(
                a.incoming.recv_timeout(Duration::from_secs(2)).unwrap(),
                b"key\n"
            );
            // The old listener, dropped late, never removes the new path;
            // nothing stale is left to sweep (the sweep's probe goes last:
            // it queues on the new listener).
            drop(l);
            assert!(exists(&dir, new));
            assert_eq!(sweep(&dir), (vec![new], Vec::new()));
        }

        #[test]
        fn a_loose_folder_is_tightened_and_a_link_refused() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _l = Listener::bind(&dir, Uuid::new_v4()).unwrap();
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            let link = tmp.path().join("linked");
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            assert!(Listener::bind(&link, Uuid::new_v4()).is_err());
        }

        #[test]
        fn stale_sockets_are_swept_and_a_live_one_kept() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            let gone = Uuid::new_v4();
            // Left behind as a crash would: the file stays, nothing listens.
            // A datagram socket, never a dropped listener: a process another
            // test spawns meanwhile could inherit that and keep it listening
            // (see the test below).
            private_dir(&dir).unwrap();
            drop(std::os::unix::net::UnixDatagram::bind(socket_path(&dir, gone)).unwrap());
            assert!(exists(&dir, gone));
            let live = Uuid::new_v4();
            let _l = Listener::bind(&dir, live).unwrap();
            let (alive, removed) = sweep(&dir);
            assert_eq!(alive, vec![live]);
            assert_eq!(removed, vec![socket_path(&dir, gone)]);
            assert!(!exists(&dir, gone));
            // A second harness never takes a live session's path over.
            let l = Listener::bind(&dir, live);
            assert!(l.is_err(), "a live session is never taken over");
        }

        /// Why a dropped listener is no crash leftover in a test: a process
        /// spawned while it was open (another test's child, here one made
        /// on purpose) keeps the socket listening, so it reads live and
        /// is kept. (Whether it is swept once that child exits depends on
        /// no other test's child holding it too, so that is not asserted.)
        #[test]
        fn a_socket_a_child_still_holds_is_kept() {
            use std::os::fd::AsRawFd;
            use std::os::unix::process::CommandExt;
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            private_dir(&dir).unwrap();
            let id = Uuid::new_v4();
            let l = std::os::unix::net::UnixListener::bind(socket_path(&dir, id)).unwrap();
            let fd = l.as_raw_fd();
            let mut cmd = std::process::Command::new("sleep");
            cmd.arg("30");
            // SAFETY: one async-signal-safe call between fork and exec, in
            // the child alone (so no other test's child keeps the socket):
            // the child's copy of the listener survives its exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = cmd.spawn().unwrap();
            drop(l);
            assert_eq!(sweep(&dir), (vec![id], vec![]), "held by the child");
            assert!(exists(&dir, id));
            let _ = child.kill();
            let _ = child.wait();
        }

        #[test]
        fn a_peer_of_another_uid_is_refused_before_any_byte() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            let id = Uuid::new_v4();
            let l = Listener::bind_for(&dir, id, current_uid().wrapping_add(1)).unwrap();
            let mut c = connect(&dir, id).unwrap();
            let _ = c.write_all(hello_line(80, 24).as_bytes());
            let e = l.accept().expect_err("refused");
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            let mut buf = [0u8; 1];
            assert_eq!(c.read(&mut buf).unwrap_or(0), 0, "closed on the client");
        }

        /// Run as a child by the test below: connects and waits.
        #[test]
        fn child_connector() {
            let Ok(path) = std::env::var("GOVRUN_TEST_CONNECT") else {
                return;
            };
            if let Ok(mut s) = std::os::unix::net::UnixStream::connect(path) {
                let _ = s.write_all(hello_line(80, 24).as_bytes());
                let mut b = [0u8; 1];
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = s.read(&mut b);
            }
        }

        fn accept_from_child(l: Listener) -> io::Result<u32> {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "screens::tests::unix_sockets::child_connector",
                    "--test-threads=1",
                    "--quiet",
                ])
                .env("GOVRUN_TEST_CONNECT", l.path())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(l.accept_peer().map(|(_, pid)| pid));
            });
            let got = rx
                .recv_timeout(Duration::from_secs(20))
                .expect("the child connected");
            let _ = child.kill();
            let _ = child.wait();
            got
        }

        #[test]
        fn a_process_the_harness_started_is_refused() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            let l = Listener::bind(&dir, Uuid::new_v4()).unwrap();
            let e = accept_from_child(l).expect_err("a child is refused");
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            // The same child, from a harness that did not start it: taken.
            let l = Listener::bind(&dir, Uuid::new_v4())
                .unwrap()
                .with_guard(Guard {
                    harness_pid: u32::MAX - 7,
                    ..Guard::default()
                });
            let pid = accept_from_child(l).expect("not a descendant");
            assert_ne!(pid, std::process::id());
        }

        #[test]
        fn a_link_carries_bytes_both_ways() {
            let tmp = short_tmp();
            let dir = tmp.path().join("run");
            let id = Uuid::new_v4();
            let l = Listener::bind(&dir, id).unwrap();
            let c = connect(&dir, id).unwrap();
            let s = l.accept().unwrap();
            let a = link(s).unwrap();
            let b = link(c).unwrap();
            a.outgoing.send(b"frame".to_vec()).unwrap();
            assert_eq!(
                b.incoming.recv_timeout(Duration::from_secs(2)).unwrap(),
                b"frame"
            );
            b.outgoing.send(b"key\n".to_vec()).unwrap();
            assert_eq!(
                a.incoming.recv_timeout(Duration::from_secs(2)).unwrap(),
                b"key\n"
            );
            drop(b);
            assert!(a.incoming.recv_timeout(Duration::from_secs(2)).is_err());
        }
    }
    #[cfg(unix)]
    #[test]
    fn a_release_is_asked_once_and_answered_ok_or_busy() {
        let (mut harness, launcher) = std::os::unix::net::UnixStream::pair().unwrap();
        let answers = std::sync::Arc::new(std::sync::Mutex::new(vec![true, false]));
        let a = answers.clone();
        let t = std::thread::spawn(move || {
            serve_release(launcher, move || a.lock().unwrap().pop().unwrap_or(false));
        });
        // Busy first (other sessions open), then ok; after ok it closes.
        assert!(!ask_release(&mut harness).unwrap());
        assert!(ask_release(&mut harness).unwrap());
        t.join().unwrap();
        assert!(
            ask_release(&mut harness).is_err(),
            "nobody answers after ok"
        );
        // Anything but the ask ends the launcher's side.
        let (mut h, l) = std::os::unix::net::UnixStream::pair().unwrap();
        let t = std::thread::spawn(move || serve_release(l, || true));
        h.write_all(b"quit\n").unwrap();
        t.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_token_and_the_release_socket_land_on_their_descriptors() {
        use std::io::BufRead;
        let mut cmd = std::process::Command::new("/bin/sh");
        // Reads the token from 3, says it on 4, then echoes what 4 says.
        cmd.args([
            "-c",
            "read t <&3; echo \"$t\" >&4; read x <&4; echo \"got:$x\"",
        ])
        .stdout(std::process::Stdio::piped());
        let (child, mut pipe, ours) = spawn_with_token_and_release(&mut cmd).unwrap();
        pipe.write_all(b"tok123\n").unwrap();
        drop(pipe);
        let mut lines = std::io::BufReader::new(ours.try_clone().unwrap());
        let mut first = String::new();
        lines.read_line(&mut first).unwrap();
        assert_eq!(first.trim(), "tok123");
        (&ours).write_all(b"release\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "got:release");
    }
    /// The variable that makes [`probe_child`] report instead of passing.
    #[cfg(unix)]
    const PROBE_ENV: &str = "GOVRUN_SCREENS_PROBE";

    /// The kind of descriptor `fd` is: `sock`, `fifo`, `other` or `none`.
    #[cfg(unix)]
    fn fd_kind(fd: i32) -> &'static str {
        // SAFETY: an all-zero stat is a valid value of the plain struct.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `st` is valid for writing.
        if unsafe { libc::fstat(fd, &mut st) } < 0 {
            return "none";
        }
        match st.st_mode & libc::S_IFMT {
            libc::S_IFSOCK => "sock",
            libc::S_IFIFO => "fifo",
            _ => "other",
        }
    }

    /// Run as a child of the tests below (this test binary again, with
    /// [`PROBE_ENV`]): reports what it was handed, then passes.
    #[cfg(unix)]
    #[test]
    fn probe_child() {
        match std::env::var(PROBE_ENV).as_deref() {
            Ok("release") => {
                let had = fd_kind(RELEASE_FD);
                let got = take_release_socket();
                let after = fd_kind(RELEASE_FD);
                let got = if got.is_some() { "some" } else { "none" };
                println!("PROBE had={had} got={got} after={after}");
            }
            Ok("fds") => {
                let n = (3..512)
                    .filter(|fd| matches!(fd_kind(*fd), "sock" | "fifo"))
                    .count();
                println!("PROBE pipes={n}");
            }
            _ => {}
        }
    }

    /// This test binary as [`probe_child`] with `mode`, started by `cmd`
    /// (`None`: directly); its `PROBE` line.
    #[cfg(unix)]
    fn probe(mode: &str, mut cmd: std::process::Command) -> String {
        let out = cmd
            .env(PROBE_ENV, mode)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find_map(|l| l.split_once("PROBE ").map(|(_, r)| r.trim().to_string()))
            .unwrap_or_default()
    }

    #[cfg(unix)]
    fn probe_args() -> [&'static str; 5] {
        [
            "--exact",
            "screens::tests::probe_child",
            "--nocapture",
            "--test-threads",
            "1",
        ]
    }

    /// The test binary, run as the probe, with `fd` placed on
    /// [`RELEASE_FD`] (via `/bin/sh` when `through_shell`).
    #[cfg(unix)]
    fn with_fd4(fd: Option<i32>, through_shell: bool) -> std::process::Command {
        use std::os::unix::process::CommandExt;
        let exe = std::env::current_exe().unwrap();
        let mut cmd = if through_shell {
            let mut c = std::process::Command::new("/bin/sh");
            // `; :` keeps the shell as the probe's parent (no exec).
            let line = format!("\"$0\" {}; :", probe_args().join(" "));
            c.arg("-c").arg(line).arg(&exe);
            c
        } else {
            let mut c = std::process::Command::new(&exe);
            c.args(probe_args());
            c
        };
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                match fd {
                    Some(fd) if fd == RELEASE_FD => {
                        if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Some(fd) => {
                        if libc::dup2(fd, RELEASE_FD) < 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    None => {
                        libc::close(RELEASE_FD);
                    }
                }
                Ok(())
            });
        }
        cmd
    }

    #[cfg(unix)]
    #[test]
    fn the_release_socket_is_kept_only_from_the_parent_and_closed_otherwise() {
        use std::os::fd::AsRawFd;
        // Made by this process, handed to its own child: kept.
        let (_ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let line = probe("release", with_fd4(Some(theirs.as_raw_fd()), false));
        assert_eq!(line, "had=sock got=some after=sock", "the parent's pair");
        // Made by this process, handed on through a shell: the probe's
        // parent is the shell, not the pair's maker: refused and closed.
        let line = probe("release", with_fd4(Some(theirs.as_raw_fd()), true));
        assert_eq!(line, "had=sock got=none after=none", "a grandchild");
        // Nothing on the descriptor: nothing taken.
        let line = probe("release", with_fd4(None, false));
        assert_eq!(line, "had=none got=none after=none", "no socket");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_started_while_the_grow_hands_its_descriptors_holds_neither() {
        let exe = std::env::current_exe().unwrap();
        let spawn_probe = || {
            let _spawning = govrun_core::spawnlock::spawning();
            let mut c = std::process::Command::new(&exe);
            c.args(probe_args());
            c.env(PROBE_ENV, "fds")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let read = |c: std::process::Child| {
            let out = c.wait_with_output().unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(|l| l.split_once("PROBE ").map(|(_, r)| r.trim().to_string()))
                .unwrap_or_default()
        };
        let baseline = read(spawn_probe());
        assert!(baseline.starts_with("pipes="), "{baseline:?}");
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        let grows = std::thread::spawn(move || {
            for _ in 0..40 {
                let mut cmd = std::process::Command::new("/bin/sh");
                cmd.args(["-c", "exit 0"]);
                let (mut child, pipe, ours) = spawn_with_token_and_release(&mut cmd).unwrap();
                drop((pipe, ours));
                let _ = child.wait();
            }
            d.store(true, std::sync::atomic::Ordering::Release);
        });
        let mut probes = 0;
        while !done.load(std::sync::atomic::Ordering::Acquire) || probes < 10 {
            let line = read(spawn_probe());
            assert_eq!(line, baseline, "a probe kept a handed descriptor");
            probes += 1;
        }
        grows.join().unwrap();
    }
}
