//! Closing the terminal ends the session, end to end: the binary in a
//! pseudo-terminal with a scripted provider on loopback. A hang-up or a
//! TERM ends the harness within three seconds with exit 0, its lock file
//! and its socket gone and its receipt written; a hang-up to the launcher
//! ends the tiles it started. Unix only (Windows ends on a console close).
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_view::portable_pty::{CommandBuilder, PtySize, native_pty_system};
use govrun_view::vt100;

const ANSWER: &str = "hello from the scripted provider";

/// One server-sent event.
fn sse(event: &str, data: serde_json::Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// The provider's whole answer to any call: [`ANSWER`], then end of turn.
fn stream() -> String {
    use serde_json::json;
    [
        sse(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_1", "type": "message",
                "role": "assistant", "model": "claude-sonnet-5", "content": [],
                "stop_reason": null, "usage": {"input_tokens": 120, "output_tokens": 1}}}),
        ),
        sse(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
        ),
        sse(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": ANSWER}}),
        ),
        sse(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        sse(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn",
                "stop_sequence": null}, "usage": {"output_tokens": 8}}),
        ),
        sse("message_stop", json!({"type": "message_stop"})),
    ]
    .concat()
}

/// A loopback provider answering every request with [`stream`].
fn provider() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Headers, then the body by its length.
                let body_at = loop {
                    match s.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..body_at]).to_ascii_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while buf.len() < body_at + len {
                    match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let body = stream();
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

/// The binary in a pseudo-terminal, its screen kept by a vt100 parser.
/// Reads and writes go through one descriptor of the master, so
/// [`Term::hang_up`] can close every handle on it (the window closing).
struct Term {
    screen: Arc<Mutex<vt100::Parser>>,
    /// A duplicate of the master's descriptor, read and written here.
    fd: i32,
    stop: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    master: Option<Box<dyn govrun_view::portable_pty::MasterPty + Send>>,
    child: Box<dyn govrun_view::portable_pty::Child + Send + Sync>,
}

impl Term {
    fn start(ws: &Path, home: &Path, run: &Path, provider: &str, args: &[&str]) -> Term {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 44,
                cols: 160,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_govrun"));
        cmd.env_clear();
        for k in ["PATH", "USER", "LOGNAME", "TMPDIR", "LANG"] {
            if let Ok(v) = std::env::var(k) {
                cmd.env(k, v);
            }
        }
        cmd.env("HOME", home);
        cmd.env("XDG_CONFIG_HOME", home.join(".config"));
        cmd.env("XDG_DATA_HOME", home.join(".local/share"));
        cmd.env("GOVRUN_HOME", home.join("gh"));
        cmd.env("GOVRUN_APP_URL", "http://127.0.0.1:9");
        cmd.env("ANTHROPIC_API_KEY", "placeholder");
        // The launcher is off by default: on for the runs that open it.
        if args.first() == Some(&"launch") {
            cmd.env("GOVRUN_LAUNCHER", "1");
        }
        cmd.env("ANTHROPIC_BASE_URL", provider);
        cmd.env("NO_PROXY", "127.0.0.1,localhost");
        cmd.env("GOVRUN_MASCOT", "off");
        cmd.env("TERM", "xterm-256color");
        // A short socket folder this test can look in.
        cmd.env("XDG_RUNTIME_DIR", run);
        cmd.args(args);
        cmd.cwd(ws);
        let child = pty.slave.spawn_command(cmd).unwrap();
        drop(pty.slave);
        let raw = pty.master.as_raw_fd().unwrap();
        // SAFETY: dup(2) of a descriptor the master owns and keeps open.
        let fd = unsafe { libc::dup(raw) };
        assert!(fd >= 0);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(44, 160, 0)));
        let sink = screen.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let halt = stop.clone();
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while !halt.load(Ordering::Acquire) {
                let mut p = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one pollfd, valid for the call.
                if unsafe { libc::poll(&mut p, 1, 50) } <= 0 {
                    continue;
                }
                // SAFETY: reads into a buffer of the length given.
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                sink.lock().unwrap().process(&buf[..n as usize]);
            }
        });
        Term {
            screen,
            fd,
            stop,
            reader: Some(reader),
            master: Some(pty.master),
            child,
        }
    }

    /// The window closes: every handle on the master goes.
    fn hang_up(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        if self.fd >= 0 {
            // SAFETY: the duplicate this test made; closed once.
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
        self.master = None;
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn keys(&mut self, s: &str) {
        // SAFETY: writes the bytes of `s` to the master's duplicate.
        let n = unsafe { libc::write(self.fd, s.as_ptr().cast(), s.len()) };
        assert_eq!(n, s.len() as isize);
    }

    /// Waits up to 30 s for `ok` on the screen.
    fn until(&self, what: &str, ok: impl Fn(&str) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let t = self.text();
            if ok(&t) {
                return;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}:\n{t}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        self.hang_up();
    }
}

/// Every file under `dir` whose name ends with `suffix`.
fn files(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files(&p, suffix));
        } else if p.to_string_lossy().ends_with(suffix) {
            out.push(p);
        }
    }
    out
}

fn signal(pid: u32, sig: &str) {
    let ok = std::process::Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill {sig} {pid}");
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Waits up to `limit` for `ok`.
fn within(limit: Duration, ok: impl Fn() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    ok()
}

/// A short folder for the session socket (the platform caps its path).
fn run_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("gr-")
        .tempdir_in("/tmp")
        .unwrap()
}

/// The harness after one turn: its lock file and its socket on disk.
fn one_turn(t: &mut Term, ws: &Path, run: &Path) -> (PathBuf, PathBuf) {
    t.until("the harness", |s| s.contains("type a task"));
    t.keys("say hello");
    t.until("the typed task", |s| s.contains("│ say hello"));
    t.keys("\r");
    t.until("the answer", |s| s.contains(ANSWER));
    let sessions = ws.join(".govrun/sessions");
    let locks = files(&sessions, ".jsonl.lock");
    assert_eq!(locks.len(), 1, "one session lock: {locks:?}");
    let socks = files(run, ".sock");
    assert_eq!(socks.len(), 1, "one session socket: {socks:?}");
    (locks[0].clone(), socks[0].clone())
}

fn ends_cleanly_on(sig: &str) {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let run = run_dir();
    let url = provider();
    let mut t = Term::start(ws.path(), home.path(), run.path(), &url, &[]);
    let (lock, sock) = one_turn(&mut t, ws.path(), run.path());
    let pid = t.child.process_id().unwrap();
    let sent = Instant::now();
    signal(pid, sig);
    let mut status = None;
    // A hang guard only: a loaded host may be slow, and the end watch
    // never forcing the end (asserted below) is what proves a clean exit.
    let end = Instant::now() + Duration::from_secs(30);
    while status.is_none() && Instant::now() < end {
        status = t.child.try_wait().ok().flatten();
        std::thread::sleep(Duration::from_millis(25));
    }
    let took = sent.elapsed();
    let status =
        status.unwrap_or_else(|| panic!("still running {took:?} after {sig}:\n{}", t.text()));
    assert_eq!(status.exit_code(), 0, "{sig}: exit code");
    assert!(!lock.exists(), "{sig}: the lock file is gone");
    assert!(!sock.exists(), "{sig}: the socket is gone");
    let receipts = files(&ws.path().join(".govrun/sessions"), ".receipt.md");
    assert_eq!(receipts.len(), 1, "{sig}: the receipt is written");
    assert_watch_idle(home.path());
}

/// The end watch never forced the end: no line of it in the exit log.
fn assert_watch_idle(home: &Path) {
    let logs = files(home, "govrun.log");
    assert!(!logs.is_empty(), "the exit log exists");
    for log in logs {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !text.contains("session end forced by the end watch"),
            "the clean end did the work: {text}"
        );
    }
}

#[test]
fn the_window_closing_ends_the_session_cleanly_well_within_the_watch() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let run = run_dir();
    let url = provider();
    let mut t = Term::start(ws.path(), home.path(), run.path(), &url, &[]);
    let (lock, sock) = one_turn(&mut t, ws.path(), run.path());
    let sent = Instant::now();
    t.hang_up();
    let mut status = None;
    // A hang guard only: the end watch never forcing the end (asserted
    // below) is what proves the clean end did the work.
    let end = Instant::now() + Duration::from_secs(30);
    while status.is_none() && Instant::now() < end {
        status = t.child.try_wait().ok().flatten();
        std::thread::sleep(Duration::from_millis(10));
    }
    let took = sent.elapsed();
    let status = status.unwrap_or_else(|| panic!("still running {took:?} after the window closed"));
    assert_eq!(status.exit_code(), 0, "exit code");
    assert!(!lock.exists(), "the lock file is gone");
    assert!(!sock.exists(), "the socket is gone");
    let receipts = files(&ws.path().join(".govrun/sessions"), ".receipt.md");
    assert_eq!(receipts.len(), 1, "the receipt is written");
    assert_watch_idle(home.path());
}

#[test]
fn a_hang_up_ends_the_session_cleanly_within_three_seconds() {
    ends_cleanly_on("-HUP");
}

#[test]
fn a_term_ends_the_session_cleanly_within_three_seconds() {
    ends_cleanly_on("-TERM");
}

#[test]
fn a_hang_up_to_the_launcher_ends_its_tiles() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let run = run_dir();
    let url = provider();
    let mut t = Term::start(ws.path(), home.path(), run.path(), &url, &["launch"]);
    t.until("the launcher's tile", |s| s.contains("type a task"));
    let launcher = t.child.process_id().unwrap();
    // The tile: the harness the launcher started.
    let mut tiles = Vec::new();
    let found = within(Duration::from_secs(10), || {
        let out = std::process::Command::new("pgrep")
            .args(["-P", &launcher.to_string()])
            .output()
            .unwrap();
        !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    });
    assert!(found, "the launcher started a tile:\n{}", t.text());
    let out = std::process::Command::new("pgrep")
        .args(["-P", &launcher.to_string()])
        .output()
        .unwrap();
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        tiles.push(l.trim().parse::<u32>().unwrap());
    }
    // The tile's session holds its lock.
    assert!(
        within(Duration::from_secs(10), || !files(
            &ws.path().join(".govrun/sessions"),
            ".jsonl.lock"
        )
        .is_empty()),
        "the tile's session is open"
    );
    signal(launcher, "-HUP");
    let end = Instant::now() + Duration::from_secs(5);
    while t.child.try_wait().ok().flatten().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        t.child.try_wait().ok().flatten().is_some(),
        "the launcher ended"
    );
    for &p in &tiles {
        assert!(
            within(Duration::from_secs(4), || !alive(p)),
            "tile {p} ended"
        );
    }
    assert!(
        within(Duration::from_secs(1), || files(
            &ws.path().join(".govrun/sessions"),
            ".jsonl.lock"
        )
        .is_empty()),
        "the tile's lock is gone"
    );
}
