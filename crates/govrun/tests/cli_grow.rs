//! Plain `govrun` grows into the launcher in its own terminal, end to end:
//! the binary in a 160x44 pseudo-terminal, a scripted provider on
//! loopback, one turn, `/launcher`, the launcher with the session as tile 1
//! (its transcript kept), `q` back to the harness alone, then `n n` the
//! same way. Unix only (Windows opens the launcher in a new window).
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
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
struct Term {
    screen: Arc<Mutex<vt100::Parser>>,
    input: Box<dyn Write + Send>,
    /// The pseudo-terminal's master, for its line discipline (raw mode).
    master: Arc<Mutex<Option<Box<dyn govrun_view::portable_pty::MasterPty + Send>>>>,
    child: Box<dyn govrun_view::portable_pty::Child + Send + Sync>,
}

impl Term {
    fn start(ws: &Path, home: &Path, provider: &str) -> Term {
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
        cmd.env("ANTHROPIC_BASE_URL", provider);
        cmd.env("NO_PROXY", "127.0.0.1,localhost");
        cmd.env("GOVRUN_MASCOT", "off");
        // The launcher is off by default: on, with the native harness alone.
        cmd.env("GOVRUN_LAUNCHER", "native");
        cmd.env("TERM", "xterm-256color");
        cmd.cwd(ws);
        let child = pty.slave.spawn_command(cmd).unwrap();
        drop(pty.slave);
        let mut reader = pty.master.try_clone_reader().unwrap();
        let input = pty.master.take_writer().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(44, 160, 0)));
        let sink = screen.clone();
        // The master stays open as long as its reader runs.
        let master = Arc::new(Mutex::new(Some(pty.master)));
        let keep = master.clone();
        std::thread::spawn(move || {
            let _keep = keep;
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().process(&buf[..n]);
            }
        });
        Term {
            screen,
            input,
            master,
            child,
        }
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn keys(&mut self, s: &str) {
        self.input.write_all(s.as_bytes()).unwrap();
        self.input.flush().unwrap();
    }

    /// Types `text`, waits until the input box shows it (so the harness
    /// read it as typing, not as part of a paste with the Enter), then
    /// presses Enter.
    fn line(&mut self, text: &str) {
        let shown = format!("│ {text}");
        let before = self.text().matches(&shown).count();
        self.keys(text);
        self.until(&format!("the typed {text:?}"), |s| {
            s.matches(&shown).count() > before
        });
        self.keys("\r");
    }

    /// Ctrl-G: the launcher back in GovRun mode, its own keys on the footer.
    fn rail(&mut self) {
        self.keys("\x07");
        self.until("the launcher's keys", |s| {
            s.contains("q quit") && !s.contains(TYPING)
        });
    }

    /// Ctrl-C, its "again" hint, then the second Ctrl-C.
    fn ctrl_c_twice(&mut self) {
        self.keys("\x03");
        self.until("the Ctrl-C hint", |s| s.contains("Ctrl-C again"));
        self.keys("\x03");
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
    }
}

const LAUNCHER: &str = "GovRun Launcher";
/// The launcher's footer in terminal mode (keys go to the tile).
const TYPING: &str = "Ctrl-G agents";
const BACK: &str = "this terminal shows the session again";

#[test]
fn launcher_and_n_n_grow_the_harness_in_place_and_q_gives_it_back() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let url = provider();
    let mut t = Term::start(ws.path(), home.path(), &url);
    // The harness alone: no launcher chrome.
    t.until("the harness", |s| s.contains("type a task"));
    assert!(!t.text().contains(LAUNCHER));
    // One turn.
    t.line("say hello");
    t.until("the answer", |s| s.contains(ANSWER));

    // `/launcher`: the launcher on this terminal, the session its tile 1
    // with the transcript, never a "closed" line.
    t.line("/launcher");
    t.until("the launcher", |s| {
        s.contains(LAUNCHER) && s.contains(ANSWER) || s.contains("the launcher closed")
    });
    let s = t.text();
    assert!(!s.contains("the launcher closed"), "{s}");
    assert!(s.contains("say hello"), "the transcript kept: {s}");
    let folder = ws.path().file_name().unwrap().to_string_lossy().to_string();
    assert!(s.contains(&folder), "the tile names the session: {s}");

    // `q` (from the launcher's own keys): the launcher closes, the harness
    // takes its terminal back with the transcript intact.
    t.rail();
    t.keys("q");
    t.until("the harness again", |s| {
        s.contains(BACK) && !s.contains(LAUNCHER)
    });
    let s = t.text();
    assert!(s.contains(ANSWER) && s.contains("say hello"), "{s}");

    // `n n` reaches the same place.
    t.keys("n");
    t.until("the grow hint", |s| s.contains("n again adds a session"));
    t.keys("n");
    t.until("the launcher again", |s| {
        s.contains(LAUNCHER) && s.contains(ANSWER)
    });
    t.rail();
    t.keys("q");
    t.until("the harness once more", |s| {
        !s.contains(LAUNCHER) && s.contains(ANSWER)
    });

    // The session ends as it always did.
    t.ctrl_c_twice();
    let end = Instant::now() + Duration::from_secs(30);
    while t.child.try_wait().ok().flatten().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(t.child.try_wait().ok().flatten().is_some(), "{}", t.text());
}

/// Every audit row under `dir` of the given `type`.
fn audit_rows(dir: &Path, kind: &str) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl") {
                let text = std::fs::read_to_string(&p).unwrap_or_default();
                for line in text.lines() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
                        && v.pointer("/kind/type").and_then(|t| t.as_str()) == Some(kind)
                    {
                        out.push(v);
                    }
                }
            }
        }
    }
    out
}

const OFF: &str = "launcher off · this terminal shows the session alone";

#[test]
fn launcher_off_shrinks_back_in_place_and_refuses_with_another_session_open() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let url = provider();
    let mut t = Term::start(ws.path(), home.path(), &url);
    t.until("the harness", |s| s.contains("type a task"));
    // The terminal's modes as the harness alone sets them.
    let modes = |t: &Term| {
        let p = t.screen.lock().unwrap();
        let s = p.screen();
        // Raw mode is the line discipline's: its input, output and local
        // flags as the terminal has them.
        let raw = t
            .master
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|m| m.get_termios())
            .map(|tio| {
                (
                    tio.input_flags.bits(),
                    tio.output_flags.bits(),
                    tio.local_flags.bits(),
                )
            });
        (
            s.alternate_screen(),
            s.mouse_protocol_mode(),
            s.mouse_protocol_encoding(),
            s.bracketed_paste(),
            raw,
        )
    };
    let alone = modes(&t);
    assert!(alone.4.is_some(), "the terminal's flags can be read");
    // In a plain harness: not in a launcher.
    t.line("/launcher off");
    t.until("the refusal", |s| s.contains("not in a launcher"));
    // One turn, then grow.
    t.line("say hello");
    t.until("the answer", |s| s.contains(ANSWER));
    t.line("/launcher on");
    t.until("the launcher", |s| {
        s.contains(LAUNCHER) && s.contains(ANSWER)
    });
    t.line("/launcher status");
    t.until("the status", |s| s.contains("grown from this harness"));

    // `/launcher off` typed in the tile: the launcher lets go, the harness
    // takes the terminal back full screen with its transcript.
    t.line("/launcher off");
    t.until("the harness again", |s| {
        s.contains(OFF) && !s.contains(LAUNCHER)
    });
    let s = t.text();
    assert!(s.contains(ANSWER) && s.contains("say hello"), "{s}");
    assert!(!s.contains("the launcher closed"), "{s}");
    assert_eq!(modes(&t), alone, "the terminal's modes as before the grow");
    // Both handovers are in the audit: to the launcher and back.
    let rows = audit_rows(home.path(), "handover");
    let to: Vec<&str> = rows
        .iter()
        .filter_map(|v| v.pointer("/kind/to").and_then(|t| t.as_str()))
        .collect();
    assert_eq!(to, ["launcher", "harness"], "{rows:?}");
    let pids: Vec<u64> = rows
        .iter()
        .filter_map(|v| v.pointer("/kind/pid").and_then(|p| p.as_u64()))
        .collect();
    assert_eq!(pids.len(), 2);
    assert_eq!(
        pids[0], pids[1],
        "the launcher that let go is the one vouched for"
    );
    // The session goes on: a second turn in the same terminal.
    t.line("again");
    t.until("the second answer", |s| s.matches(ANSWER).count() >= 2);

    // Grown again, with a second session open beside it: off refuses.
    t.line("/launcher");
    t.until("the launcher again", |s| {
        s.contains(LAUNCHER) && s.contains(ANSWER)
    });
    // Ctrl-G to the rail, `n` and Enter: a second harness in a tile.
    t.rail();
    t.keys("n");
    t.until("the new-agent form", |s| s.contains("Enter launch"));
    t.keys("\r");
    // The second harness has begun its session, and the form is gone.
    let end = Instant::now() + Duration::from_secs(30);
    while audit_rows(home.path(), "task_started").len() < 2 {
        assert!(Instant::now() < end, "no second session:\n{}", t.text());
        std::thread::sleep(Duration::from_millis(100));
    }
    t.until("the form closed", |s| !s.contains("Enter launch"));
    // Back to the first session (`k` walks the agents up; the launcher
    // is in GovRun mode after the form) and into it.
    t.keys("k");
    t.keys("\r");
    t.until("typing into the tile", |s| s.contains(TYPING));
    t.line("/launcher off");
    t.until("the refusal in the launcher", |s| {
        s.contains("other sessions are open in this launcher") && s.contains(LAUNCHER)
    });

    // Ctrl-G then `q` twice (it asks while the second session runs): the
    // launcher stops that session and lets go; the harness ends as always.
    t.rail();
    t.keys("q");
    t.until("the quit question", |s| s.contains("q again quits"));
    t.keys("q");
    t.until("the harness after the quit", |s| {
        !s.contains(LAUNCHER) && s.contains(ANSWER)
    });
    t.ctrl_c_twice();
    let end = Instant::now() + Duration::from_secs(30);
    while t.child.try_wait().ok().flatten().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(t.child.try_wait().ok().flatten().is_some(), "{}", t.text());
}

/// `/clear`, then `/launcher on`: the launcher finds the cleared session
/// under its new id (its socket moved with the clear), and `/launcher off`
/// gives the terminal back. Then `/clear` typed in the grown tile: the
/// tile follows the new session, and `/launcher off` still lets go.
#[test]
fn launcher_on_after_clear_finds_the_new_session_and_a_tile_follows_a_clear() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let url = provider();
    let mut t = Term::start(ws.path(), home.path(), &url);
    t.until("the harness", |s| s.contains("type a task"));
    t.line("say hello");
    t.until("the answer", |s| s.contains(ANSWER));
    t.line("/clear");
    t.until("the clear", |s| s.contains("context cleared"));

    // The launcher reaches the session under its new id.
    t.line("/launcher on");
    t.until("the launcher with its tile", |s| {
        s.contains(LAUNCHER) && s.contains("context cleared") && s.contains(TYPING)
            || s.contains("the launcher closed")
    });
    let s = t.text();
    assert!(!s.contains("the launcher closed"), "{s}");
    assert!(!s.contains("did not answer"), "{s}");
    t.line("/launcher off");
    t.until("the harness again", |s| {
        s.contains(OFF) && !s.contains(LAUNCHER)
    });

    // Grown again, `/clear` in the tile: accepted, the tile stays on the
    // session (now the new one) and `/launcher off` still lets go.
    t.line("/launcher on");
    t.until("the launcher again, typing into the tile", |s| {
        s.contains(LAUNCHER) && s.contains(TYPING)
    });
    t.line("/clear");
    t.until("the clear in the tile", |s| {
        s.contains(LAUNCHER) && s.contains("context cleared")
    });
    let s = t.text();
    assert!(!s.contains("children end instead"), "{s}");
    // The cleared session's successor is on record (the third start);
    // then give the launcher a poll or two to follow it.
    let end = Instant::now() + Duration::from_secs(30);
    while audit_rows(home.path(), "task_started").len() < 3 {
        assert!(
            Instant::now() < end,
            "no session after the clear:\n{}",
            t.text()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(1500));
    t.line("/launcher off");
    t.until("the harness after the tile's clear", |s| {
        s.contains(OFF) && !s.contains(LAUNCHER)
    });

    // Three sessions, each chained to the one it continues.
    let started = audit_rows(home.path(), "task_started");
    let chained: Vec<_> = started
        .iter()
        .filter_map(|v| v.pointer("/kind/continues").and_then(|c| c.as_str()))
        .map(str::to_string)
        .collect();
    assert_eq!(started.len(), 3, "{started:?}");
    assert_eq!(chained.len(), 2, "{started:?}");
    let ids: Vec<String> = started
        .iter()
        .filter_map(|v| v.pointer("/task_id").and_then(|c| c.as_str()))
        .map(str::to_string)
        .collect();
    for c in &chained {
        assert!(ids.contains(c), "{c} continues a recorded task");
    }

    t.ctrl_c_twice();
    let end = Instant::now() + Duration::from_secs(30);
    while t.child.try_wait().ok().flatten().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(t.child.try_wait().ok().flatten().is_some(), "{}", t.text());
}
