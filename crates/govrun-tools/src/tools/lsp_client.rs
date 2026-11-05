//! A small JSON-RPC client for language servers over stdio: Content-Length
//! framing, requests with a timeout, the server's pushed diagnostics, and
//! one child process that ends with the client.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

/// The server could not answer yet (still working out the project).
pub const CONTENT_MODIFIED: i64 = -32801;
pub const SERVER_CANCELLED: i64 = -32802;
/// Longest message body read from a server.
const MAX_FRAME: usize = 16 * 1024 * 1024;
/// Server stderr kept (for a start that fails); the rest is dropped.
const STDERR_KEEP: usize = 64 * 1024;

#[derive(Debug)]
pub enum RpcError {
    /// The server answered with an error.
    Server {
        code: i64,
        message: String,
    },
    Timeout,
    /// The server went away.
    Closed,
}

impl RpcError {
    /// True for the answers that mean "ask again shortly".
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Timeout)
            || matches!(self, Self::Server { code, .. }
                if *code == CONTENT_MODIFIED || *code == SERVER_CANCELLED)
    }
}

/// One message as it goes on the wire.
pub fn frame(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

/// Reads one framed message; `None` at a clean end of the stream.
pub async fn read_frame<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Option<Value>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().ok();
        }
    }
    let len = len.ok_or_else(|| io::Error::other("no Content-Length"))?;
    if len > MAX_FRAME {
        return Err(io::Error::other("message too large"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(io::Error::other)
}

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>>>;
/// Per document: how many times the server pushed, and the latest list.
type Diags = Arc<Mutex<HashMap<String, (u64, Vec<Value>)>>>;
type Stdin = Arc<AsyncMutex<ChildStdin>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn send(stdin: &Stdin, msg: &Value) -> io::Result<()> {
    let mut w = stdin.lock().await;
    w.write_all(&frame(msg)).await?;
    w.flush().await
}

pub struct Client {
    stdin: Stdin,
    pending: Pending,
    next: AtomicI64,
    diags: Diags,
    /// Open documents: uri → (version, text).
    docs: Mutex<HashMap<String, (i64, String)>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    child: Option<Child>,
}

impl Client {
    /// Starts `bin` in `root` with exactly `env`. The child is killed if
    /// the client is dropped.
    pub fn spawn(
        bin: &Path,
        args: &[&str],
        root: &Path,
        env: Vec<(String, String)>,
    ) -> io::Result<Self> {
        let mut child = Command::new(bin)
            .args(args)
            .current_dir(root)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin: Stdin = Arc::new(AsyncMutex::new(
            child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("no stdin"))?,
        ));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no stdout"))?;
        let mut errs = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("no stderr"))?;
        let pending: Pending = Arc::default();
        let diags: Diags = Arc::default();
        let stderr: Arc<Mutex<Vec<u8>>> = Arc::default();
        {
            let keep = stderr.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = errs.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut k = lock(&keep);
                    let room = STDERR_KEEP.saturating_sub(k.len());
                    k.extend_from_slice(&buf[..n.min(room)]);
                }
            });
        }
        {
            let (stdin, pending, diags) = (stdin.clone(), pending.clone(), diags.clone());
            tokio::spawn(async move {
                let mut r = BufReader::new(stdout);
                while let Ok(Some(msg)) = read_frame(&mut r).await {
                    dispatch(msg, &stdin, &pending, &diags).await;
                }
                // The server is gone: every waiting request ends.
                lock(&pending).clear();
            });
        }
        Ok(Self {
            stdin,
            pending,
            next: AtomicI64::new(1),
            diags,
            docs: Mutex::default(),
            stderr,
            child: Some(child),
        })
    }

    /// What the server wrote to stderr so far (first 64 KB), lossy.
    pub fn stderr_head(&self) -> String {
        String::from_utf8_lossy(&lock(&self.stderr)).into_owned()
    }

    pub async fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        send(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
        .await
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<Value, RpcError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if send(&self.stdin, &msg).await.is_err() {
            lock(&self.pending).remove(&id);
            return Err(RpcError::Closed);
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(RpcError::Closed),
            Err(_) => {
                lock(&self.pending).remove(&id);
                Err(RpcError::Timeout)
            }
        }
    }

    /// Tells the server the document's current text (opens it, or replaces
    /// the text). False when it was already open with this text.
    pub async fn sync(&self, uri: &str, language_id: &str, text: &str) -> io::Result<bool> {
        let (method, params) = {
            let mut docs = lock(&self.docs);
            match docs.get_mut(uri) {
                Some((_, old)) if old == text => return Ok(false),
                Some((version, old)) => {
                    *version += 1;
                    *old = text.to_string();
                    (
                        "textDocument/didChange",
                        json!({"textDocument": {"uri": uri, "version": *version},
                               "contentChanges": [{"text": text}]}),
                    )
                }
                None => {
                    docs.insert(uri.to_string(), (1, text.to_string()));
                    (
                        "textDocument/didOpen",
                        json!({"textDocument": {"uri": uri, "languageId": language_id, "version": 1, "text": text}}),
                    )
                }
            }
        };
        self.notify(method, params).await?;
        Ok(true)
    }

    /// How many times the server pushed diagnostics for `uri`.
    pub fn diag_count(&self, uri: &str) -> u64 {
        lock(&self.diags).get(uri).map_or(0, |d| d.0)
    }

    /// The diagnostics for `uri` once the server has pushed more than
    /// `after` times; `None` if it did not within `wait`.
    pub async fn diagnostics(&self, uri: &str, after: u64, wait: Duration) -> Option<Vec<Value>> {
        let until = Instant::now() + wait;
        loop {
            if let Some((n, list)) = lock(&self.diags).get(uri)
                && *n > after
            {
                return Some(list.clone());
            }
            if Instant::now() >= until {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for Client {
    /// Asks the server to shut down and exit, then kills it if it lingers.
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return; // dropping `child` kills it
        };
        let stdin = self.stdin.clone();
        rt.spawn(async move {
            let ask =
                json!({"jsonrpc": "2.0", "id": 1_000_000, "method": "shutdown", "params": null});
            let exit = json!({"jsonrpc": "2.0", "method": "exit", "params": null});
            let _ = tokio::time::timeout(Duration::from_millis(300), async {
                let _ = send(&stdin, &ask).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
                let _ = send(&stdin, &exit).await;
            })
            .await;
            let _ = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
            let _ = child.kill().await;
        });
    }
}

/// Routes one message from the server.
async fn dispatch(msg: Value, stdin: &Stdin, pending: &Pending, diags: &Diags) {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str);
    match (method, id) {
        // A request from the server: answered so it never waits on us.
        (Some(m), Some(id)) => {
            let result = if m == "workspace/configuration" {
                let n = msg["params"]["items"].as_array().map_or(0, Vec::len);
                Value::Array(vec![Value::Null; n])
            } else {
                Value::Null
            };
            let _ = send(
                stdin,
                &json!({"jsonrpc": "2.0", "id": id, "result": result}),
            )
            .await;
        }
        (Some("textDocument/publishDiagnostics"), None) => {
            let p = &msg["params"];
            if let Some(uri) = p["uri"].as_str() {
                let list = p["diagnostics"].as_array().cloned().unwrap_or_default();
                let mut d = lock(diags);
                let n = d.get(uri).map_or(0, |e| e.0) + 1;
                d.insert(uri.to_string(), (n, list));
            }
        }
        (None, Some(id)) => {
            let Some(tx) = id.as_i64().and_then(|i| lock(pending).remove(&i)) else {
                return;
            };
            let out = match msg.get("error") {
                Some(e) => Err(RpcError::Server {
                    code: e["code"].as_i64().unwrap_or(0),
                    message: e["message"].as_str().unwrap_or("").to_string(),
                }),
                None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = tx.send(out);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_and_split_reads_work() {
        let msg = json!({"jsonrpc": "2.0", "id": 3, "result": {"a": "é"}});
        let mut bytes = frame(&msg);
        bytes.extend(frame(&json!({"method": "x"})));
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(text.starts_with("Content-Length: "));
        let mut r = BufReader::new(&bytes[..]);
        assert_eq!(read_frame(&mut r).await.unwrap(), Some(msg));
        assert_eq!(read_frame(&mut r).await.unwrap().unwrap()["method"], "x");
        assert_eq!(read_frame(&mut r).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_frame_without_a_length_is_an_error() {
        let mut r = BufReader::new(&b"X: 1\r\n\r\n{}"[..]);
        assert!(read_frame(&mut r).await.is_err());
    }
}
