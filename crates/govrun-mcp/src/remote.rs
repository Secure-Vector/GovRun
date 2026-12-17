//! A remote MCP server over Streamable HTTP (the MCP transport of
//! 2025-03-26): every message is a POST to the server's one URL, the
//! answer comes back as one JSON object or as a server-sent event stream,
//! and the `Mcp-Session-Id` the server hands out at `initialize` rides on
//! every later request. A server that refuses the POST with a 4xx is
//! tried once more the older way (HTTP+SSE of 2024-11-05): a GET opens an
//! event stream whose first `endpoint` event names where to POST, and the
//! answers arrive on that stream.
//!
//! Hardening: https only unless the host is loopback; TLS checked as
//! always (never turned off); redirects never followed; the host's address
//! resolved once at start and pinned for the server's life; the older
//! transport's POST address must be on the same origin. Headers come only
//! from the variables `headers_env` names ([`govrun_core::ext::header_for`])
//! and are never shown: errors name the host and a status, nothing more.
//! The HTTP runs on a thread of its own with a small runtime, so the
//! callers (plain threads and `spawn_blocking`) never block a runtime.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use govrun_core::ext::{McpDef, header_for, remote_url_check};
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::client::{MAX_BYTES, MAX_LINE, PROTOCOL, Rpc, START_TIMEOUT, WRITE_TIMEOUT, clip};

/// The header the server's session id travels in.
pub const SESSION_HEADER: &str = "mcp-session-id";
/// The header naming the negotiated protocol revision.
pub const PROTOCOL_HEADER: &str = "mcp-protocol-version";
/// How long a request waits before it is tried again after the server
/// could not be reached.
pub const RETRY_PAUSE: Duration = Duration::from_millis(500);
/// How often a running request looks at its stop flag.
const TICK: Duration = Duration::from_millis(25);
/// Marks an error after which the connection is kept.
const KEEP: &str = "keep: ";

enum Job {
    Request {
        method: String,
        params: Value,
        timeout: Duration,
        stop: Option<Arc<AtomicBool>>,
        reply: Sender<Result<Value, String>>,
    },
    Notify {
        method: String,
        params: Value,
    },
}

/// A running remote server: the jobs go to its HTTP thread.
pub struct Remote {
    jobs: Option<Sender<Job>>,
    host: String,
    port: u16,
    /// `http` (Streamable HTTP) or `sse` (the older transport).
    mode: String,
    closed: Option<String>,
    /// Set while a call runs: once true, the request is cancelled.
    stop: Option<Arc<AtomicBool>>,
}

impl Remote {
    /// Checks the definition, reads the header variables, pins the host's
    /// address, and runs the `initialize` handshake.
    pub fn start(def: &McpDef, client_name: &str) -> Result<Remote, String> {
        let raw = def.url.as_deref().ok_or("no url")?;
        remote_url_check(raw)?;
        let url = Url::parse(raw.trim()).map_err(|_| "the url does not parse".to_string())?;
        let host = def.host().ok_or("the url has no host")?;
        let port = url.port_or_known_default().unwrap_or(443);
        let mut headers = HeaderMap::new();
        for name in &def.headers_env {
            let value = std::env::var(name)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| format!("`{name}` is not set"))?;
            let (h, v) = header_for(name, value.trim());
            let h = HeaderName::from_bytes(h.as_bytes())
                .map_err(|_| format!("`{name}` cannot name a header"))?;
            let mut v = HeaderValue::from_str(&v)
                .map_err(|_| format!("`{name}` holds characters a header cannot carry"))?;
            v.set_sensitive(true);
            headers.insert(h, v);
        }
        let (tx, rx) = channel::<Job>();
        let (ready_tx, ready_rx) = channel::<Result<String, String>>();
        let loopback = govrun_core::config::is_loopback_host(&host);
        let (h2, name) = (host.clone(), client_name.to_string());
        std::thread::Builder::new()
            .name(format!("mcp-http-{host}"))
            .spawn(move || worker(url, h2, port, loopback, headers, name, rx, ready_tx))
            .map_err(|_| "cannot start the HTTP thread".to_string())?;
        let mode = match ready_rx.recv_timeout(START_TIMEOUT + Duration::from_secs(5)) {
            Ok(Ok(mode)) => mode,
            Ok(Err(why)) => return Err(why.trim_start_matches("server: ").to_string()),
            Err(_) => return Err(format!("{host}: timed out")),
        };
        Ok(Remote {
            jobs: Some(tx),
            host,
            port,
            mode,
            closed: None,
            stop: None,
        })
    }

    /// The flag that cancels the running request once it is set.
    pub fn set_stop(&mut self, stop: Option<Arc<AtomicBool>>) {
        self.stop = stop;
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// `http` or `sse`.
    pub fn mode(&self) -> &str {
        &self.mode
    }

    /// Why the server closed, once it did.
    pub fn closed(&self) -> Option<&str> {
        self.closed.as_deref()
    }

    fn close(&mut self, why: String) -> String {
        self.jobs = None;
        self.closed = Some(why.clone());
        why
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let Some(jobs) = &self.jobs else {
            return Err(self.closed.clone().unwrap_or_default());
        };
        jobs.send(Job::Notify {
            method: method.to_string(),
            params,
        })
        .map_err(|_| "the server closed".to_string())
    }
}

impl Rpc for Remote {
    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let Some(jobs) = &self.jobs else {
            return Err(self.closed.clone().unwrap_or_default());
        };
        let (reply, answer) = channel();
        if jobs
            .send(Job::Request {
                method: method.to_string(),
                params,
                timeout,
                stop: self.stop.clone(),
                reply,
            })
            .is_err()
        {
            return Err(self.close("the server closed".into()));
        }
        match answer.recv_timeout(timeout + Duration::from_secs(2)) {
            Ok(Ok(v)) => Ok(v),
            // An error the server answered keeps the connection.
            Ok(Err(why)) if why.starts_with("server: ") => {
                Err(why.trim_start_matches("server: ").to_string())
            }
            // Cancelled, or a dropped connection: the next call opens a
            // new one.
            Ok(Err(why)) if why.starts_with(KEEP) => Err(why.trim_start_matches(KEEP).to_string()),
            Ok(Err(why)) => Err(self.close(why)),
            Err(_) => Err(self.close(format!("{}: timed out", self.host))),
        }
    }
}

/// One server-sent event stream, parsed as bytes come.
#[derive(Default)]
pub struct Sse {
    buf: Vec<u8>,
    event: String,
    data: String,
    seen: u64,
}

impl Sse {
    /// The events `chunk` completes: `(event name, data)`, the name
    /// `message` when the server gave none.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<(String, String)>, String> {
        self.seen += chunk.len() as u64;
        if self.seen > MAX_BYTES {
            return Err("too much output".into());
        }
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let line = String::from_utf8_lossy(&line[..line.len() - 1]);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                if !self.data.is_empty() {
                    let name = if self.event.is_empty() {
                        "message".to_string()
                    } else {
                        std::mem::take(&mut self.event)
                    };
                    out.push((name, std::mem::take(&mut self.data)));
                }
                self.event.clear();
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => self.event = value.to_string(),
                "data" => {
                    if !self.data.is_empty() {
                        self.data.push('\n');
                    }
                    self.data.push_str(value);
                    if self.data.len() > MAX_LINE {
                        return Err("reply too large".into());
                    }
                }
                _ => {}
            }
        }
        if self.buf.len() > MAX_LINE {
            return Err("reply too large".into());
        }
        Ok(out)
    }
}

/// What the older transport's stream carries to the caller.
enum Ev {
    Endpoint(String),
    Msg(Value),
    Bad(String),
}

struct Wire {
    http: reqwest::Client,
    url: Url,
    host: String,
    headers: HeaderMap,
    session: Option<String>,
    protocol: Option<String>,
    next_id: u64,
    /// The `initialize` parameters, sent again when the session ends.
    init: Value,
    /// The id of the caller's request in flight (not a renewal's).
    inflight: u64,
    /// The older transport: where to POST, and the stream's messages.
    legacy: Option<(Url, tokio::sync::mpsc::Receiver<Ev>)>,
}

#[allow(clippy::too_many_arguments)]
fn worker(
    url: Url,
    host: String,
    port: u16,
    loopback: bool,
    headers: HeaderMap,
    client_name: String,
    jobs: Receiver<Job>,
    ready: Sender<Result<String, String>>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            let _ = ready.send(Err("cannot start the HTTP runtime".into()));
            return;
        }
    };
    let started = rt.block_on(async {
        let http = build_client(&url, &host, port, loopback).await?;
        let params = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": client_name, "version": env!("CARGO_PKG_VERSION") },
        });
        let mut w = Wire {
            http,
            url,
            host: host.clone(),
            headers,
            session: None,
            protocol: None,
            next_id: 1,
            init: params.clone(),
            inflight: 0,
            legacy: None,
        };
        let r = tokio::time::timeout(START_TIMEOUT, w.initialize(params))
            .await
            .map_err(|_| format!("{host}: timed out"))??;
        w.protocol = r
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| v.len() <= 32 && v.bytes().all(|b| b.is_ascii_graphic()))
            .map(str::to_string);
        w.notify("notifications/initialized", json!({})).await?;
        Ok::<Wire, String>(w)
    });
    let mut w = match started {
        Ok(w) => {
            let mode = if w.legacy.is_some() { "sse" } else { "http" };
            if ready.send(Ok(mode.to_string())).is_err() {
                return;
            }
            w
        }
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    while let Ok(job) = jobs.recv() {
        match job {
            Job::Request {
                method,
                params,
                timeout,
                stop,
                reply,
            } => {
                let host = w.host.clone();
                let stopped = || stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed));
                let r = rt.block_on(async {
                    let run = tokio::time::timeout(timeout, w.request(&method, params));
                    let mut run = std::pin::pin!(run);
                    loop {
                        match tokio::time::timeout(TICK, &mut run).await {
                            Ok(r) => break r.unwrap_or_else(|_| Err(format!("{host}: timed out"))),
                            Err(_) if stopped() => break Err(format!("{KEEP}cancelled")),
                            Err(_) => {}
                        }
                    }
                });
                if stopped() && r.is_err() {
                    let id = w.inflight;
                    let note = json!({ "requestId": id, "reason": "cancelled by the user" });
                    let _ = rt.block_on(async {
                        tokio::time::timeout(
                            WRITE_TIMEOUT,
                            w.notify("notifications/cancelled", note),
                        )
                        .await
                    });
                }
                let failed =
                    matches!(&r, Err(e) if !e.starts_with("server: ") && !e.starts_with(KEEP));
                let _ = reply.send(r);
                if failed {
                    break;
                }
            }
            Job::Notify { method, params } => {
                let _ = rt.block_on(async {
                    tokio::time::timeout(WRITE_TIMEOUT, w.notify(&method, params)).await
                });
            }
        }
    }
    // The sender is gone (the server was stopped): end the session.
    if w.legacy.is_none() && w.session.is_some() {
        rt.block_on(async {
            let req = w.with_headers(w.http.delete(w.url.clone()));
            let _ = tokio::time::timeout(Duration::from_secs(2), req.send()).await;
        });
    }
}

/// The client for one server: no redirects, https only unless loopback,
/// the host's address resolved now and pinned, no proxy to a loopback
/// host.
async fn build_client(
    url: &Url,
    host: &str,
    port: u16,
    loopback: bool,
) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(WRITE_TIMEOUT)
        .https_only(!loopback);
    if loopback {
        b = b.no_proxy();
    }
    if let Some(domain) = url.domain() {
        let addr: SocketAddr =
            tokio::time::timeout(START_TIMEOUT, tokio::net::lookup_host((domain, port)))
                .await
                .map_err(|_| format!("{host}: resolving the name timed out"))?
                .map_err(|_| format!("{host}: the name does not resolve"))?
                .next()
                .ok_or_else(|| format!("{host}: the name does not resolve"))?;
        pinned_ok(host, loopback, addr)?;
        b = b.resolve(domain, addr);
    }
    b.build()
        .map_err(|_| "cannot build the HTTP client".to_string())
}

/// The address a server's name resolved to may be pinned: a host let
/// through plain http as loopback (`localhost`) must resolve to this
/// machine, or the server is refused.
pub fn pinned_ok(host: &str, loopback: bool, addr: SocketAddr) -> Result<(), String> {
    if loopback && !addr.ip().is_loopback() {
        return Err(format!(
            "{host}: named as this machine but resolves to {}; refused",
            addr.ip()
        ));
    }
    Ok(())
}

/// A failed request as shown: the host and what went wrong, never the
/// URL's query or a header.
fn net_error(host: &str, e: &reqwest::Error) -> String {
    let what = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "cannot connect"
    } else if e.is_redirect() {
        "redirects are not followed"
    } else {
        "the request failed"
    };
    format!("{host}: {what}")
}

impl Wire {
    fn with_headers(&self, mut r: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        r = r.headers(self.headers.clone());
        if let Some(s) = &self.session {
            r = r.header(SESSION_HEADER, s);
        }
        if let Some(p) = &self.protocol {
            r = r.header(PROTOCOL_HEADER, p);
        }
        r
    }

    /// `initialize` over Streamable HTTP; on a 4xx, over the older
    /// transport.
    async fn initialize(&mut self, params: Value) -> Result<Value, String> {
        let id = self.take_id();
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": "initialize", "params": params });
        match self.post(&msg, Some(id)).await {
            Err(Post::Status(code)) if (400..500).contains(&code) => {
                self.open_legacy().await?;
                let id = self.take_id();
                let msg =
                    json!({ "jsonrpc": "2.0", "id": id, "method": "initialize", "params": params });
                self.legacy_request(&msg, id).await
            }
            r => r.map_err(|e| e.text(&self.host)),
        }
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if self.legacy.is_some() {
            let id = self.take_id();
            self.inflight = id;
            let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            return self.legacy_request(&msg, id).await;
        }
        let (mut renewed, mut paused) = (false, false);
        loop {
            let id = self.take_id();
            self.inflight = id;
            let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            match self.post(&msg, Some(id)).await {
                // The server ended the session: one new one, the request
                // once more (a 404 means it was not taken).
                Err(Post::Status(404)) if self.session.is_some() && !renewed => {
                    renewed = true;
                    self.renew().await?;
                }
                // Never reached: once more after a short pause.
                Err(Post::Connect(_)) if !paused => {
                    paused = true;
                    tokio::time::sleep(RETRY_PAUSE).await;
                }
                Err(Post::Dropped(why)) => {
                    return Err(format!(
                        "{KEEP}{why} · the connection dropped · call the tool again"
                    ));
                }
                r => return r.map_err(|e| e.text(&self.host)),
            }
        }
    }

    /// A new session after the server ended the old one.
    async fn renew(&mut self) -> Result<(), String> {
        self.session = None;
        let id = self.take_id();
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": "initialize", "params": self.init.clone() });
        self.post(&msg, Some(id))
            .await
            .map_err(|e| e.text(&self.host))?;
        self.post(
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} }),
            None,
        )
        .await
        .map(|_| ())
        .map_err(|e| e.text(&self.host))
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        if let Some((to, _)) = &self.legacy {
            let r = self.with_headers(self.http.post(to.clone()).json(&msg));
            let resp = r.send().await.map_err(|e| net_error(&self.host, &e))?;
            return ok_status(&self.host, resp.status().as_u16()).map(|_| ());
        }
        self.post(&msg, None)
            .await
            .map(|_| ())
            .map_err(|e| e.text(&self.host))
    }

    /// One POST. `want` is the id of the answer to wait for; `None` for a
    /// notification (202 and no body).
    async fn post(&mut self, msg: &Value, want: Option<u64>) -> Result<Value, Post> {
        let r = self.with_headers(
            self.http
                .post(self.url.clone())
                .header("accept", "application/json, text/event-stream")
                .json(msg),
        );
        let mut resp = r.send().await.map_err(|e| {
            let text = net_error(&self.host, &e);
            if e.is_connect() {
                Post::Connect(text)
            } else if e.is_timeout() {
                Post::Net(text)
            } else {
                Post::Dropped(text)
            }
        })?;
        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            return Err(Post::Status(code));
        }
        if self.session.is_none()
            && let Some(s) = resp
                .headers()
                .get(SESSION_HEADER)
                .and_then(|v| v.to_str().ok())
                .filter(|s| {
                    !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| (0x21..=0x7e).contains(&b))
                })
        {
            self.session = Some(s.to_string());
        }
        let Some(want) = want else {
            return Ok(Value::Null);
        };
        let kind = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if kind.starts_with("text/event-stream") {
            let mut sse = Sse::default();
            loop {
                let chunk = resp
                    .chunk()
                    .await
                    .map_err(|e| Post::Net(net_error(&self.host, &e)))?;
                let Some(chunk) = chunk else {
                    return Err(Post::Net(format!(
                        "{}: the stream ended without an answer",
                        self.host
                    )));
                };
                for (_, data) in sse.push(&chunk).map_err(Post::Net)? {
                    let Ok(v) = serde_json::from_str::<Value>(&data) else {
                        return Err(Post::Net("malformed reply".into()));
                    };
                    for m in messages(v) {
                        if let Some(done) = self.answer(&m, want).await {
                            return done.map_err(Post::Rpc);
                        }
                    }
                }
            }
        }
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Post::Net(net_error(&self.host, &e)))?
        {
            body.extend_from_slice(&chunk);
            if body.len() as u64 > MAX_BYTES {
                return Err(Post::Net("too much output".into()));
            }
        }
        let v: Value =
            serde_json::from_slice(&body).map_err(|_| Post::Net("malformed reply".into()))?;
        for m in messages(v) {
            if let Some(done) = self.answer(&m, want).await {
                return done.map_err(Post::Rpc);
            }
        }
        Err(Post::Net(format!(
            "{}: no answer to the request",
            self.host
        )))
    }

    /// `Some` when `m` is the answer to `want`; a request from the server
    /// is refused (this client offers nothing back) and passed over.
    async fn answer(&mut self, m: &Value, want: u64) -> Option<Result<Value, String>> {
        if m.get("method").is_some() {
            if let Some(rid) = m.get("id").cloned() {
                let refusal = json!({
                    "jsonrpc": "2.0",
                    "id": rid,
                    "error": { "code": -32601, "message": "not supported" },
                });
                let to = match &self.legacy {
                    Some((to, _)) => to.clone(),
                    None => self.url.clone(),
                };
                let r = self.with_headers(self.http.post(to).json(&refusal));
                let _ = tokio::time::timeout(WRITE_TIMEOUT, r.send()).await;
            }
            return None;
        }
        if m.get("id").and_then(Value::as_u64) != Some(want) {
            return None;
        }
        if let Some(err) = m.get("error") {
            let text = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("error");
            return Some(Err(clip(&govrun_core::secrets::redact(text).0, 200)));
        }
        Some(Ok(m.get("result").cloned().unwrap_or(Value::Null)))
    }

    /// The older transport: GET the URL for an event stream whose first
    /// event names the POST address (same origin only).
    async fn open_legacy(&mut self) -> Result<(), String> {
        let host = self.host.clone();
        let r = self.with_headers(
            self.http
                .get(self.url.clone())
                .header("accept", "text/event-stream"),
        );
        let mut resp = r.send().await.map_err(|e| net_error(&host, &e))?;
        ok_status(&host, resp.status().as_u16())?;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Ev>(16);
        tokio::spawn(async move {
            let mut sse = Sse::default();
            loop {
                let chunk = match resp.chunk().await {
                    Ok(Some(c)) => c,
                    Ok(None) | Err(_) => {
                        let _ = tx.send(Ev::Bad("the event stream ended".into())).await;
                        return;
                    }
                };
                let events = match sse.push(&chunk) {
                    Ok(e) => e,
                    Err(why) => {
                        let _ = tx.send(Ev::Bad(why)).await;
                        return;
                    }
                };
                for (name, data) in events {
                    let ev = if name == "endpoint" {
                        Ev::Endpoint(data)
                    } else {
                        match serde_json::from_str::<Value>(&data) {
                            Ok(v) => Ev::Msg(v),
                            Err(_) => Ev::Bad("malformed reply".into()),
                        }
                    };
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
            }
        });
        let first = tokio::time::timeout(START_TIMEOUT, rx.recv())
            .await
            .map_err(|_| format!("{host}: timed out"))?;
        let Some(Ev::Endpoint(at)) = first else {
            return Err(format!(
                "{host}: refused the POST and offered no event stream"
            ));
        };
        let to = self
            .url
            .join(at.trim())
            .map_err(|_| format!("{host}: a bad endpoint"))?;
        if to.scheme() != self.url.scheme()
            || to.host_str() != self.url.host_str()
            || to.port_or_known_default() != self.url.port_or_known_default()
        {
            return Err(format!(
                "{host}: the event stream named another origin; refused"
            ));
        }
        self.legacy = Some((to, rx));
        Ok(())
    }

    async fn legacy_request(&mut self, msg: &Value, want: u64) -> Result<Value, String> {
        let host = self.host.clone();
        let Some((to, _)) = &self.legacy else {
            return Err("no stream".into());
        };
        let r = self.with_headers(self.http.post(to.clone()).json(msg));
        let resp = r.send().await.map_err(|e| net_error(&host, &e))?;
        ok_status(&host, resp.status().as_u16())?;
        loop {
            let ev = match &mut self.legacy {
                Some((_, rx)) => rx.recv().await,
                None => None,
            };
            match ev {
                Some(Ev::Msg(v)) => {
                    for m in messages(v) {
                        if let Some(done) = self.answer(&m, want).await {
                            return done.map_err(|e| format!("server: {e}"));
                        }
                    }
                }
                Some(Ev::Endpoint(_)) => {}
                Some(Ev::Bad(why)) => return Err(format!("{host}: {why}")),
                None => return Err(format!("{host}: the event stream ended")),
            }
        }
    }
}

/// A POST's failure.
enum Post {
    /// An HTTP status outside 2xx.
    Status(u16),
    /// The connection, the size or the shape of the reply.
    Net(String),
    /// The server could not be reached: nothing was sent.
    Connect(String),
    /// The connection broke with no answer: the request may have been
    /// taken, so it is not sent again; the next call opens a new one.
    Dropped(String),
    /// The server answered with a JSON-RPC error: the connection stays.
    Rpc(String),
}

impl Post {
    fn text(self, host: &str) -> String {
        match self {
            Post::Status(code) => status_text(host, code),
            Post::Net(s) | Post::Connect(s) | Post::Dropped(s) => s,
            Post::Rpc(s) => format!("server: {s}"),
        }
    }
}

fn status_text(host: &str, code: u16) -> String {
    if (300..400).contains(&code) {
        format!("{host}: http {code} · redirects are not followed")
    } else if code == 404 {
        format!("{host}: http 404 · the session ended or the url is wrong")
    } else {
        format!("{host}: http {code}")
    }
}

fn ok_status(host: &str, code: u16) -> Result<u16, String> {
    if (200..300).contains(&code) {
        Ok(code)
    } else {
        Err(status_text(host, code))
    }
}

/// One message, or each of a batch.
fn messages(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.into_iter().filter(Value::is_object).collect(),
        v if v.is_object() => vec![v],
        _ => Vec::new(),
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // Dropping the sender ends the HTTP thread, which ends the session.
        self.jobs = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_split_across_chunks_and_carry_their_names() {
        let mut s = Sse::default();
        assert!(s.push(b"event: endpoint\r\nda").unwrap().is_empty());
        let ev = s
            .push(b"ta: /messages?s=1\r\n\r\n: ping\n\ndata: {\"a\":1}\n\n")
            .unwrap();
        assert_eq!(
            ev,
            vec![
                ("endpoint".to_string(), "/messages?s=1".to_string()),
                ("message".to_string(), "{\"a\":1}".to_string()),
            ]
        );
    }

    #[test]
    fn localhost_that_resolves_elsewhere_is_refused() {
        let away: SocketAddr = "203.0.113.7:8080".parse().unwrap();
        let home: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let six: SocketAddr = "[::1]:8080".parse().unwrap();
        let e = pinned_ok("localhost", true, away).unwrap_err();
        assert!(e.contains("resolves to 203.0.113.7; refused"), "{e}");
        assert!(pinned_ok("localhost", true, home).is_ok());
        assert!(pinned_ok("localhost", true, six).is_ok());
        // An https host may resolve anywhere.
        assert!(pinned_ok("mcp.example.com", false, away).is_ok());
    }

    #[test]
    fn statuses_never_show_more_than_the_host() {
        assert_eq!(
            status_text("example.com", 302),
            "example.com: http 302 · redirects are not followed"
        );
    }
}
