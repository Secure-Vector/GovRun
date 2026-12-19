//! A JSON-RPC 2.0 client over a boxed child's stdin and stdout, one JSON
//! object per line. Tolerant of unknown fields; a line that is not JSON,
//! or longer than [`MAX_LINE`], closes the server (never the harness). A
//! request that gets no answer in time kills the server.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::boxed::{BoxSpec, Boxed};

/// The longest line read from a server.
pub const MAX_LINE: usize = 4 * 1024 * 1024;
/// The most a server may send between two requests (counted from the
/// start of each); past it the server is closed.
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Lines read ahead of the client, at most.
const AHEAD: usize = 16;
/// How long a write to the server's input may take.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// The most tools taken from one server.
pub const MAX_TOOLS: usize = 200;
/// How long `initialize` and `tools/list` may take.
pub const START_TIMEOUT: Duration = Duration::from_secs(20);
/// The protocol revision this client speaks.
pub const PROTOCOL: &str = "2025-06-18";
/// The most pages of `tools/list` followed.
const MAX_PAGES: usize = 5;
/// How often a waiting request looks at its stop flag.
const TICK: Duration = Duration::from_millis(25);
/// The longest stderr line kept for a failure message.
const TAIL_MAX: usize = 120;

/// One tool a server offers.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

enum Incoming {
    Msg(Value),
    Bad(String),
}

/// A running server.
pub struct Client {
    boxed: Boxed,
    stdin: Arc<Mutex<ChildStdin>>,
    rx: Receiver<Incoming>,
    /// Bytes read since the current request began.
    read: Arc<AtomicU64>,
    next_id: u64,
    closed: Option<String>,
    /// The last line the server wrote to stderr.
    tail: Tail,
    /// The exit code once the server ended by itself (`Some(None)`: by a
    /// signal).
    exit: Option<Option<i32>>,
    /// Set while a call runs: once true, the request is cancelled.
    stop: Option<Arc<AtomicBool>>,
}

impl Client {
    /// Starts the server and runs the `initialize` handshake.
    pub fn start(
        argv: &[String],
        env: &[String],
        cwd: &Path,
        client_name: &str,
    ) -> Result<Client, String> {
        let spec = BoxSpec { argv, env, cwd };
        let mut boxed = Boxed::spawn(&spec, true).map_err(|e| format!("cannot start: {e}"))?;
        let stdin = boxed.child.stdin.take().ok_or("no stdin")?;
        let stdout = boxed.child.stdout.take().ok_or("no stdout")?;
        let tail = Tail::default();
        if let Some(err) = boxed.child.stderr.take() {
            let tail = tail.clone();
            std::thread::spawn(move || drain(err, &tail));
        }
        let (tx, rx) = sync_channel(AHEAD);
        let read = Arc::new(AtomicU64::new(0));
        let counted = read.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                match read_line(&mut r) {
                    Ok(None) => break,
                    Ok(Some(line))
                        if counted.fetch_add(line.len() as u64 + 1, Ordering::Relaxed)
                            > MAX_BYTES =>
                    {
                        let _ = tx.send(Incoming::Bad("too much output".into()));
                        break;
                    }
                    Ok(Some(line)) if line.trim().is_empty() => continue,
                    Ok(Some(line)) => match serde_json::from_str::<Value>(&line) {
                        Ok(v) if v.is_object() => {
                            if tx.send(Incoming::Msg(v)).is_err() {
                                break;
                            }
                        }
                        _ => {
                            let _ = tx.send(Incoming::Bad("malformed reply".into()));
                            break;
                        }
                    },
                    Err(why) => {
                        let _ = tx.send(Incoming::Bad(why));
                        break;
                    }
                }
            }
        });
        let mut c = Client {
            boxed,
            stdin: Arc::new(Mutex::new(stdin)),
            rx,
            read,
            next_id: 1,
            closed: None,
            tail,
            exit: None,
            stop: None,
        };
        let params = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": client_name, "version": env!("CARGO_PKG_VERSION") },
        });
        if c.request("initialize", params, START_TIMEOUT).is_err()
            || c.notify("notifications/initialized", json!({})).is_err()
        {
            c.tail.wait(TAIL_WAIT);
            return Err(c.reason());
        }
        Ok(c)
    }

    /// The flag that cancels the running request once it is set.
    pub fn set_stop(&mut self, stop: Option<Arc<AtomicBool>>) {
        self.stop = stop;
    }

    /// False once the server closed or its process ended (then closed).
    pub fn alive(&mut self) -> bool {
        if self.closed.is_some() {
            return false;
        }
        match self.boxed.wait_for(Duration::ZERO, None) {
            Some(code) => {
                self.exit = Some(code);
                self.close("the server exited");
                false
            }
            None => true,
        }
    }

    /// Why the server stopped, in a few words: what the client saw and
    /// the exit code, then the last line it wrote to stderr as
    /// `· server stderr: …` (clipped, redacted; the server's text, so it
    /// comes last and is fenced before the model sees it). Never waits.
    pub fn reason(&self) -> String {
        let mut out = self.closed.clone().unwrap_or_else(|| "stopped".into());
        match self.exit {
            Some(Some(code)) => out.push_str(&format!(" · exit code {code}")),
            Some(None) => out.push_str(" · ended by a signal"),
            None => {}
        }
        let tail = self.tail.line();
        if !tail.is_empty() {
            out.push_str(&format!("{STDERR_MARK}{tail}"));
        }
        out
    }

    /// The server's stderr tail, to wait on without holding the client.
    pub fn tail(&self) -> Tail {
        self.tail.clone()
    }

    /// Stops the server and its detached descendants, waiting at most
    /// until `until` for the descendants' KILL (the harness's exit).
    pub fn shutdown(mut self, until: Instant) {
        self.boxed.kill_tree_until(Some(until));
    }

    /// The child's process id.
    pub fn pid(&self) -> u32 {
        self.boxed.id()
    }

    /// Why the server closed, once it did.
    pub fn closed(&self) -> Option<&str> {
        self.closed.as_deref()
    }

    fn close(&mut self, why: &str) -> String {
        if self.exit.is_none() {
            // A server that ended by itself: its exit code, when it comes
            // at once.
            let grace = if why == "the server exited" || why == "the server closed its input" {
                Duration::from_millis(300)
            } else {
                Duration::ZERO
            };
            self.exit = self.boxed.wait_for(grace, None);
        }
        self.boxed.kill_tree();
        self.closed = Some(why.to_string());
        why.to_string()
    }

    fn write(&mut self, msg: &Value) -> Result<(), String> {
        if let Some(why) = &self.closed {
            return Err(why.clone());
        }
        let mut line = msg.to_string();
        line.push('\n');
        // On its own thread: a server that stops reading cannot hold the
        // harness; past the limit it is closed, which ends the write.
        let stdin = self.stdin.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut s = stdin.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tx.send(s.write_all(line.as_bytes()).and_then(|_| s.flush()).is_ok());
        });
        match rx.recv_timeout(WRITE_TIMEOUT) {
            Ok(true) => Ok(()),
            Ok(false) => Err(self.close("the server closed its input")),
            Err(_) => Err(self.close("the server stopped reading")),
        }
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    /// Sends a request and waits for its answer. A timeout, a malformed
    /// line or the server's exit closes the server.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.read.store(0, Ordering::Relaxed);
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let until = Instant::now() + timeout;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let msg = match self.rx.recv_timeout(left.min(TICK)) {
                Ok(Incoming::Msg(v)) => v,
                Ok(Incoming::Bad(why)) => return Err(self.close(&why)),
                Err(RecvTimeoutError::Timeout)
                    if self
                        .stop
                        .as_ref()
                        .is_some_and(|s| s.load(Ordering::Relaxed)) =>
                {
                    // The server is told and kept; a late answer to this
                    // id is passed over by the next request.
                    let note = json!({ "requestId": id, "reason": "cancelled by the user" });
                    let _ = self.notify("notifications/cancelled", note);
                    return Err("cancelled".into());
                }
                Err(RecvTimeoutError::Timeout) if Instant::now() < until => continue,
                Err(RecvTimeoutError::Timeout) => return Err(self.close("timed out")),
                Err(RecvTimeoutError::Disconnected) => return Err(self.close("the server exited")),
            };
            // A request from the server: this client offers nothing back.
            if msg.get("method").is_some() {
                if let Some(rid) = msg.get("id").cloned() {
                    let _ = self.write(&json!({
                        "jsonrpc": "2.0",
                        "id": rid,
                        "error": { "code": -32601, "message": "not supported" },
                    }));
                }
                continue;
            }
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                let text = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("error");
                return Err(clip(text, 200));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Every tool the server offers (following `nextCursor`).
    pub fn list_tools(&mut self) -> Result<Vec<RemoteTool>, String> {
        list_tools(self)
    }

    /// Calls a tool; the text of its result and whether the server
    /// marked it an error.
    pub fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<(String, bool), String> {
        call_tool(self, name, arguments, timeout)
    }
}

impl Rpc for Client {
    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        Client::request(self, method, params, timeout)
    }
}

/// A JSON-RPC connection to a server: a child over stdio ([`Client`]) or
/// a remote server over HTTP ([`crate::remote::Remote`]).
pub trait Rpc {
    /// Sends a request and waits for its result.
    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String>;
}

/// Every tool the server offers (following `nextCursor`).
pub fn list_tools(rpc: &mut dyn Rpc) -> Result<Vec<RemoteTool>, String> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let r = rpc.request("tools/list", params, START_TIMEOUT)?;
        for t in r
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(MAX_TOOLS.saturating_sub(out.len()))
        {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            out.push(RemoteTool {
                name: name.to_string(),
                description: t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                input_schema: t
                    .get("inputSchema")
                    .cloned()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({ "type": "object" })),
            });
        }
        cursor = r
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() || out.len() >= MAX_TOOLS {
            break;
        }
    }
    Ok(out)
}

/// Calls a tool; the text of its result and whether the server
/// marked it an error. Content that is not text is named, not kept.
pub fn call_tool(
    rpc: &mut dyn Rpc,
    name: &str,
    arguments: Value,
    timeout: Duration,
) -> Result<(String, bool), String> {
    let r = rpc.request(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
        timeout,
    )?;
    let is_error = r.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let mut parts: Vec<String> = Vec::new();
    for c in r
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match c.get("type").and_then(Value::as_str) {
            Some("text") => parts.push(
                c.get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
            // A short id of its bytes: a new image under the same text
            // is a new result (for the model and the loop detector).
            Some(other) => parts.push(format!(
                "[{} content not shown] · id {}",
                clip(other, 20),
                content_id(c)
            )),
            None => {}
        }
    }
    if parts.is_empty()
        && let Some(s) = r.get("structuredContent")
    {
        parts.push(s.to_string());
    }
    Ok((parts.join("\n"), is_error))
}

/// Eight hex digits that tell one non-text content part from another
/// (its data, or the whole part when it has none).
fn content_id(c: &Value) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    match c.get("data").and_then(Value::as_str) {
        Some(d) => d.hash(&mut h),
        None => c.to_string().hash(&mut h),
    }
    format!("{:08x}", h.finish() as u32)
}

/// Where a failure's stderr tail starts: everything after it is the
/// server's text.
pub const STDERR_MARK: &str = " · server stderr: ";
/// How long a failure waits for the last stderr line of a server that
/// ended.
pub const TAIL_WAIT: Duration = Duration::from_millis(300);

/// The last stderr line of a server, and whether the stream ended.
#[derive(Clone, Default)]
pub struct Tail(Arc<Mutex<(String, bool)>>);

impl Tail {
    fn get(&self) -> std::sync::MutexGuard<'_, (String, bool)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last line (clipped, redacted).
    pub fn line(&self) -> String {
        self.get().0.clone()
    }

    /// Waits up to `d` for the stream to end (its last line read).
    pub fn wait(&self, d: Duration) {
        let until = Instant::now() + d;
        while !self.get().1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Reads stderr to its end, whatever it holds: a line past [`TAIL_MAX`]
/// bytes is cut, never a reason to stop (a server blocked on a full
/// stderr pipe would hang). Only the last line is kept.
fn drain(mut err: impl std::io::Read, tail: &Tail) {
    let cap = TAIL_MAX * 4;
    let (mut line, mut buf) = (Vec::with_capacity(cap), [0u8; 8192]);
    let keep = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line);
        if !text.trim().is_empty() {
            tail.get().0 = clip(&govrun_core::secrets::redact(&text).0, TAIL_MAX);
        }
        line.clear();
    };
    loop {
        let n = match err.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // A pipe that fails to read does not recover.
            Err(_) => break,
        };
        for &b in &buf[..n] {
            if b == b'\n' {
                keep(&mut line);
            } else if line.len() < cap {
                line.push(b);
            }
        }
    }
    keep(&mut line);
    tail.get().1 = true;
}

/// One line, without its newline; `None` at the end of the stream.
fn read_line<R: BufRead>(r: &mut R) -> Result<Option<String>, String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let chunk = r.fill_buf().map_err(|_| "read failed".to_string())?;
        if chunk.is_empty() {
            return Ok((!buf.is_empty()).then(|| String::from_utf8_lossy(&buf).into_owned()));
        }
        match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => {
                buf.extend_from_slice(&chunk[..i]);
                r.consume(i + 1);
                if buf.len() > MAX_LINE {
                    return Err("reply too large".into());
                }
                return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
            }
            None => {
                let n = chunk.len();
                buf.extend_from_slice(chunk);
                r.consume(n);
                if buf.len() > MAX_LINE {
                    return Err("reply too large".into());
                }
            }
        }
    }
}

/// At most `n` characters of one line of `s`.
pub fn clip(s: &str, n: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        let mut t: String = one.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.boxed.kill_tree();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers every request with `result`.
    struct Fixed(Value);
    impl Rpc for Fixed {
        fn request(&mut self, _: &str, _: Value, _: Duration) -> Result<Value, String> {
            Ok(self.0.clone())
        }
    }

    fn shot(data: &str) -> String {
        let mut rpc = Fixed(json!({"content": [
            {"type": "text", "text": "Took the screenshot"},
            {"type": "image", "data": data, "mimeType": "image/png"}
        ]}));
        call_tool(
            &mut rpc,
            "browser_take_screenshot",
            json!({}),
            Duration::from_secs(1),
        )
        .unwrap()
        .0
    }

    #[test]
    fn content_not_shown_is_told_apart_by_its_bytes() {
        // Two different images under the same sentence are two results
        // (the loop detector compares what came back); the same image is
        // the same result.
        assert!(shot("AAAA").contains("[image content not shown]"));
        assert_ne!(shot("AAAA"), shot("BBBB"));
        assert_eq!(shot("AAAA"), shot("AAAA"));
    }
}
