//! Anthropic Messages API provider: streaming SSE, tool use, prompt caching.
//!
//! Wire format from the public API reference. The API key travels only in the
//! `x-api-key` header and is scrubbed from every error string.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::Provider;
use crate::catalog::{Catalog, ModelInfo, ProviderKind};
use crate::types::{
    Block, Message, ProviderError, Request, Response, Role, StopReason, StreamEvent, StreamSink,
    SystemBlock, Usage,
};

/// Default API endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// `anthropic-version` header value.
pub const DEFAULT_VERSION: &str = "2023-06-01";
/// Time allowed to open a connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest silence allowed while waiting for response headers or the next
/// stream chunk.
pub const READ_TIMEOUT: Duration = Duration::from_secs(90);

/// Connection settings. `Debug` never prints the key.
#[derive(Clone)]
pub struct AnthropicConfig {
    pub api_key: String,
    pub base_url: String,
    pub version: String,
}

impl fmt::Debug for AnthropicConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicConfig")
            .field("api_key", &"[redacted]")
            .field("base_url", &self.base_url)
            .field("version", &self.version)
            .finish()
    }
}

impl AnthropicConfig {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
            version: DEFAULT_VERSION.to_string(),
        }
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Read `ANTHROPIC_API_KEY` and, if set, `ANTHROPIC_BASE_URL`. The
    /// base URL is pinned (see [`AnthropicConfig::pinned`]) with the user
    /// config's `[egress].allow`, never the repository policy's.
    pub fn from_env() -> Result<Self, ProviderError> {
        Self::from_env_allowing(&crate::pin::UserEgressAllow::load())
    }

    /// [`AnthropicConfig::from_env`] with the allow list passed in. It takes a
    /// [`crate::UserEgressAllow`], which only the user config builds: a
    /// repository's `.govrun/policy.toml` cannot widen where the key goes.
    pub fn from_env_allowing(
        egress_allow: &crate::pin::UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        Self::from_vars(
            std::env::var("ANTHROPIC_API_KEY").ok(),
            std::env::var("ANTHROPIC_BASE_URL").ok(),
        )?
        .pinned(egress_allow)
    }

    /// This config when its base URL's host is the catalog's
    /// (`api.anthropic.com`), loopback, or in the user config's `[egress].allow`,
    /// and it uses https unless the host is loopback; otherwise the error
    /// `provider host <h> is not the catalog's host and not in
    /// [egress].allow` (or one naming the scheme).
    pub fn pinned(self, egress_allow: &crate::pin::UserEgressAllow) -> Result<Self, ProviderError> {
        crate::pin::check_provider_host(&self.base_url, DEFAULT_BASE_URL, egress_allow)?;
        Ok(self)
    }

    /// `from_env` with the values passed in (testable without the process env).
    pub fn from_vars(key: Option<String>, base_url: Option<String>) -> Result<Self, ProviderError> {
        let key = key
            .filter(|k| !k.trim().is_empty())
            .ok_or(ProviderError::Auth)?;
        let mut cfg = Self::new(key);
        if let Some(url) = base_url.filter(|u| !u.trim().is_empty()) {
            cfg.base_url = url;
        }
        Ok(cfg)
    }

    fn endpoint(&self) -> String {
        format!("{}/v1/messages", self.base_url.trim_end_matches('/'))
    }

    /// The model list a key check asks.
    fn models_endpoint(&self) -> String {
        format!("{}/v1/models", self.base_url.trim_end_matches('/'))
    }

    /// Remove the key from any text that might leave this module.
    fn scrub(&self, text: &str) -> String {
        if self.api_key.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.api_key, "[redacted]")
        }
    }
}

/// Retry settings for 429, 529 and transport failures.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base: Duration,
    /// Upper bound on any single wait, including a server `retry-after`.
    pub max_wait: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base: Duration::from_millis(250),
            max_wait: Duration::from_secs(60),
        }
    }
}

impl RetryPolicy {
    fn wait(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        let backoff = self.base.saturating_mul(1u32 << attempt.min(16));
        let jitter_cap = (self.base.as_millis() as u64 / 2).max(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        let jitter = Duration::from_millis(nanos % jitter_cap);
        let d = match retry_after {
            Some(ra) => ra,
            None => backoff + jitter,
        };
        d.min(self.max_wait)
    }
}

/// Parse a `retry-after` header given in seconds. Anything that is not a
/// finite, non-negative number of seconds that fits a `Duration` (NaN, huge,
/// negative, an HTTP date) is `None`, so the caller falls back to backoff.
/// The wait is still capped by `RetryPolicy::max_wait`.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let secs = value.trim().parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Duration::try_from_secs_f64(secs).ok()
}

fn is_retryable(e: &ProviderError) -> bool {
    matches!(
        e,
        ProviderError::RateLimited { .. } | ProviderError::Overloaded | ProviderError::Transport(_)
    )
}

/// The Anthropic provider for one model.
#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    cfg: AnthropicConfig,
    model: ModelInfo,
    retry: RetryPolicy,
    read_timeout: Duration,
    /// The whole call's ceiling when set ([`crate::call_deadline`]).
    deadline: Option<Duration>,
    client: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new(cfg: AnthropicConfig, model: ModelInfo) -> Result<Self, ProviderError> {
        if model.api != ProviderKind::Anthropic {
            return Err(ProviderError::BadRequest(format!(
                "model `{}` is not served by Anthropic",
                model.id
            )));
        }
        let client = crate::pin::proxy_rule(reqwest::Client::builder(), &cfg.base_url)
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would carry the key to a host the pin never saw.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ProviderError::Transport(cfg.scrub(&e.to_string())))?;
        Ok(Self {
            cfg,
            model: model.on_wire(ProviderKind::Anthropic),
            retry: RetryPolicy::default(),
            read_timeout: READ_TIMEOUT,
            deadline: None,
            client,
        })
    }

    /// Look the model up in the catalog; a missing model is `UnknownModel`.
    pub fn from_catalog(
        cfg: AnthropicConfig,
        catalog: &Catalog,
        id: &str,
    ) -> Result<Self, ProviderError> {
        Self::new(cfg, catalog.resolve(id)?.clone())
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Override the read timeout (headers and each stream chunk).
    pub fn with_read_timeout(mut self, t: Duration) -> Self {
        self.read_timeout = t;
        self
    }

    /// Override the whole call's ceiling ([`crate::call_deadline`]).
    pub fn with_deadline(mut self, d: Duration) -> Self {
        self.deadline = Some(d);
        self
    }

    /// One attempt, with the key scrubbed from whatever error comes back
    /// (including in-stream `error` events, which carry server text).
    async fn attempt(
        &self,
        body: &Value,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.attempt_inner(body, sink)
            .await
            .map_err(|e| self.scrub_error(e))
    }

    fn scrub_error(&self, e: ProviderError) -> ProviderError {
        match e {
            ProviderError::BadRequest(m) => ProviderError::BadRequest(self.cfg.scrub(&m)),
            ProviderError::Transport(m) => ProviderError::Transport(self.cfg.scrub(&m)),
            ProviderError::UnknownModel(m) => ProviderError::UnknownModel(self.cfg.scrub(&m)),
            other => other,
        }
    }

    /// One HTTP attempt: send, check status, stream the body.
    async fn attempt_inner(
        &self,
        body: &Value,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let resp = self
            .client
            .post(self.cfg.endpoint())
            .header("x-api-key", &self.cfg.api_key)
            .header("anthropic-version", &self.cfg.version)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .json(body)
            .send();
        let resp = tokio::time::timeout(self.read_timeout, resp)
            .await
            .map_err(|_| read_timed_out(self.read_timeout))?
            .map_err(|e| ProviderError::Transport(self.cfg.scrub(&e.to_string())))?;

        let status = resp.status().as_u16();
        if status != 200 {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_retry_after);
            let text = tokio::time::timeout(self.read_timeout, resp.text())
                .await
                .map_err(|_| read_timed_out(self.read_timeout))?
                .unwrap_or_default();
            return Err(self.status_error(status, retry_after, &text));
        }

        let mut asm = Assembler::default();
        let mut sse = SseParser::default();
        let mut stream = resp.bytes_stream();
        let streamed: Result<(), ProviderError> = async {
            loop {
                let chunk = match tokio::time::timeout(self.read_timeout, stream.next()).await {
                    Ok(Some(c)) => c,
                    Ok(None) => break,
                    Err(_) => return Err(read_timed_out(self.read_timeout)),
                };
                let chunk =
                    chunk.map_err(|e| ProviderError::Transport(self.cfg.scrub(&e.to_string())))?;
                for ev in sse.push(&chunk) {
                    if ev.data.len() > crate::transport::MAX_EVENT_BYTES {
                        return Err(crate::transport::bad_stream("event over 2 MiB"));
                    }
                    asm.handle(&ev, sink)?;
                }
                if sse.buffered() > crate::transport::MAX_EVENT_BYTES {
                    return Err(crate::transport::bad_stream("event over 2 MiB"));
                }
            }
            for ev in sse.finish() {
                asm.handle(&ev, sink)?;
            }
            Ok(())
        }
        .await;
        // The stream opened (the vendor may bill it) and then failed.
        if let Err(e) = streamed {
            sink.attempt_failed();
            return Err(e);
        }
        asm.finish(&self.model.id)
    }

    fn status_error(
        &self,
        status: u16,
        retry_after: Option<Duration>,
        body: &str,
    ) -> ProviderError {
        match status {
            401 | 403 => ProviderError::Auth,
            429 => ProviderError::RateLimited { retry_after },
            529 => ProviderError::Overloaded,
            400..=499 => ProviderError::BadRequest(self.cfg.scrub(&api_message(body))),
            _ => ProviderError::Transport(
                self.cfg
                    .scrub(&format!("HTTP {status}: {}", api_message(body))),
            ),
        }
    }
}

fn read_timed_out(t: Duration) -> ProviderError {
    ProviderError::Transport(format!("no data from the API for {} s", t.as_secs_f64()))
}

/// The `error.message` of an API error body, or the body itself, shortened.
fn api_message(body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| body.to_string());
    msg.chars().take(500).collect()
}

#[async_trait::async_trait]
impl Provider for AnthropicProvider {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    fn checks_key(&self) -> bool {
        !self.cfg.api_key.is_empty()
    }

    /// `GET /v1/models` with the call's headers: free, no tokens.
    async fn check_key(&self) -> crate::KeyCheck {
        if !self.checks_key() {
            return crate::KeyCheck::Skipped;
        }
        let rb = self
            .client
            .get(self.cfg.models_endpoint())
            .header("x-api-key", &self.cfg.api_key)
            .header("anthropic-version", &self.cfg.version);
        crate::transport::send_key_check(rb, &self.cfg.api_key).await
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let limit = crate::transport::call_deadline(self.deadline.or(req.deadline), req.max_output);
        crate::transport::within_deadline(limit, async move {
            let body = request_body(&self.model, req);
            let mut attempt = 0;
            loop {
                let mut counted = CountingSink {
                    inner: &mut *sink,
                    n: 0,
                };
                let result = self.attempt(&body, &mut counted).await;
                // A retry after events reached the sink would replay them, so a
                // failure mid-stream is returned as is.
                let emitted = counted.n > 0;
                match result {
                    Ok(r) => return Ok(r),
                    Err(e) if is_retryable(&e) && !emitted && attempt < self.retry.max_retries => {
                        let ra = match &e {
                            ProviderError::RateLimited { retry_after } => *retry_after,
                            _ => None,
                        };
                        let wait = self.retry.wait(attempt, ra);
                        if matches!(e, ProviderError::RateLimited { .. }) {
                            sink.retrying(attempt + 1, self.retry.max_retries, wait);
                        }
                        tokio::time::sleep(wait).await;
                        attempt += 1;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
        .await
    }
}

/// Forwards events and counts them.
struct CountingSink<'a> {
    inner: &'a mut dyn StreamSink,
    n: usize,
}

impl StreamSink for CountingSink<'_> {
    fn event(&mut self, e: StreamEvent) {
        self.n += 1;
        self.inner.event(e);
    }

    fn attempt_failed(&mut self) {
        self.inner.attempt_failed();
    }

    fn retrying(&mut self, retry: u32, of: u32, wait: Duration) {
        self.inner.retrying(retry, of, wait);
    }
}

// ------------------------------------------------------------------ request

fn cache_control() -> Value {
    json!({ "type": "ephemeral" })
}

/// Index of the last element flagged for caching.
pub(crate) fn last_cached<T>(items: &[T], cached: impl Fn(&T) -> bool) -> Option<usize> {
    items.iter().rposition(cached)
}

/// System blocks that get a cache breakpoint. The harness sends L0 as
/// cached blocks and L1 as one final block, flagged cached only when it is
/// large enough to be worth its own breakpoint. So: when the final block
/// is cached and follows a cached block, both ends get one (end of L0, end
/// of L1); otherwise only the last cached block does (end of L0).
pub(crate) fn system_breakpoints(system: &[SystemBlock]) -> Vec<usize> {
    // Tail blocks at the end are placed as if they were not there.
    let n = system.len() - system.iter().rev().take_while(|s| s.tail).count();
    let system = &system[..n];
    if n >= 2 && system[n - 1].cache && system[n - 2].cache {
        return vec![n - 2, n - 1];
    }
    last_cached(system, |s| s.cache).into_iter().collect()
}

/// The block that gets the conversation breakpoint, as (message, block):
/// the last block of the final message, so each step of a tool loop reads
/// everything before it from the cache and the marker never falls outside
/// the provider's lookback. When the final message ends with a text block
/// after other blocks (the harness's notes, which change on their own),
/// the breakpoint goes on the block before it and the tail rides uncached.
/// None for a single-message request (nothing before it to reuse yet).
pub(crate) fn message_breakpoint(messages: &[Message]) -> Option<(usize, usize)> {
    if messages.len() < 2 {
        return None;
    }
    let i = messages.len() - 1;
    let blocks = &messages[i].blocks;
    let last = blocks.len().checked_sub(1)?;
    if last > 0 && matches!(blocks[last], Block::Text(_)) {
        return Some((i, last - 1));
    }
    Some((i, last))
}

/// Build the Messages API body.
///
/// Cache breakpoints (the API allows four; a breakpoint caches everything
/// before it, in the order tools, system, messages): the last cached tool,
/// the end of L0, the end of L1 when L1 is flagged cached, and the last
/// block of the final message (see [`message_breakpoint`]). Every earlier
/// block flagged `cache` is inside one of those prefixes.
pub fn request_body(model: &ModelInfo, req: &Request) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert(
        "max_tokens".into(),
        json!(model.clamp_output(req.max_output)),
    );
    body.insert("stream".into(), json!(true));

    if !req.system.is_empty() {
        let marks = system_breakpoints(&req.system);
        let system: Vec<Value> = req
            .system
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut b = json!({ "type": "text", "text": s.text });
                if marks.contains(&i) {
                    b["cache_control"] = cache_control();
                }
                b
            })
            .collect();
        body.insert("system".into(), Value::Array(system));
    }

    if !req.tools.is_empty() {
        let boundary = last_cached(&req.tools, |t| t.cache);
        let tools: Vec<Value> = req
            .tools
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut b = json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                });
                if Some(i) == boundary {
                    b["cache_control"] = cache_control();
                }
                b
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }

    // Only for a request that caches its prefix at all.
    let caching = req.system.iter().any(|s| s.cache) || req.tools.iter().any(|t| t.cache);
    let mark = message_breakpoint(&req.messages).filter(|_| caching);
    let messages: Vec<Value> = req
        .messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let mut content: Vec<Value> = m.blocks.iter().map(block_json).collect();
            if let Some((mi, bi)) = mark
                && mi == i
                && let Some(b) = content.get_mut(bi)
            {
                b["cache_control"] = cache_control();
            }
            json!({ "role": role, "content": content })
        })
        .collect();
    body.insert("messages".into(), Value::Array(messages));
    // Effort rides in `output_config`, outside every cached block, so the
    // cache prefix is the same at every level. Never a `thinking` field.
    if let Some(level) = req.effort
        && let Some((key, value)) = model.effort_param(level)
    {
        body.insert(key.into(), value);
    }
    Value::Object(body)
}

fn block_json(b: &Block) -> Value {
    match b {
        Block::Text(t) => json!({ "type": "text", "text": t }),
        Block::ToolUse { id, name, input } => {
            json!({ "type": "tool_use", "id": id, "name": name, "input": input })
        }
        Block::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => json!({
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": content,
            "is_error": is_error,
        }),
        Block::Image(img) => json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": img.media.mime(),
                "data": img.base64(),
            },
        }),
    }
}

// ------------------------------------------------------------------ SSE

/// One server-sent event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

/// Incremental SSE parser: feed byte chunks, get complete events.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    /// Bytes of `buf` already scanned without finding a separator.
    scanned: usize,
}

impl SseParser {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        // A separator can straddle the old and new bytes: back up 3.
        let mut from = self.scanned.saturating_sub(3);
        while let Some((end, sep)) = find_event_end(&self.buf, from) {
            let raw: Vec<u8> = self.buf.drain(..end + sep).collect();
            if let Some(ev) = parse_event(&raw[..end]) {
                out.push(ev);
            }
            from = 0;
        }
        self.scanned = self.buf.len();
        out
    }

    /// Bytes buffered while waiting for the end of an event. Callers cap it
    /// so a stream that never sends a separator cannot grow without bound.
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Flush a final event that had no trailing blank line.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let raw = std::mem::take(&mut self.buf);
        self.scanned = 0;
        parse_event(&raw).into_iter().collect()
    }
}

/// Position of the first blank-line separator at or after `from`, and its
/// length. Accepts `\n\n`, `\r\n\r\n` and the mixed `\n\r\n` / `\r\n\n`.
fn find_event_end(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i < buf.len() {
        if buf[i..].starts_with(b"\r\n\r\n") {
            return Some((i, 4));
        }
        // Mixed line endings: LF then CRLF, or CRLF then LF.
        if buf[i..].starts_with(b"\n\r\n") || buf[i..].starts_with(b"\r\n\n") {
            return Some((i, 3));
        }
        if buf[i..].starts_with(b"\n\n") {
            return Some((i, 2));
        }
        i += 1;
    }
    None
}

fn parse_event(raw: &[u8]) -> Option<SseEvent> {
    let text = String::from_utf8_lossy(raw);
    let mut ev = SseEvent::default();
    let mut data: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => ev.event = value.to_string(),
            "data" => data.push(value),
            _ => {}
        }
    }
    if data.is_empty() && ev.event.is_empty() {
        return None;
    }
    ev.data = data.join("\n");
    Some(ev)
}

// ------------------------------------------------------------------ assembly

#[derive(Debug)]
enum Partial {
    Text(String),
    Tool {
        id: String,
        name: String,
        json: String,
    },
    /// Blocks the native harness does not surface (thinking and similar).
    Other,
}

/// Turns Messages API stream events into `StreamEvent`s and a `Response`.
#[derive(Debug, Default)]
pub struct Assembler {
    model: Option<String>,
    usage: Usage,
    stop: Option<StopReason>,
    open: BTreeMap<u64, Partial>,
    done: BTreeMap<u64, Block>,
    finished: bool,
    /// Tool-call ids given out in this response.
    ids: std::collections::HashSet<String>,
    /// Text and tool-argument bytes so far, against the shared caps.
    text_bytes: usize,
    args_bytes: usize,
}

fn u32_at(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

fn bad_stream(what: &str) -> ProviderError {
    ProviderError::Transport(format!("malformed stream: {what}"))
}

impl Assembler {
    fn apply_usage(&mut self, u: &Value) {
        if let Some(n) = u32_at(u, "input_tokens") {
            self.usage.input = n;
        }
        if let Some(n) = u32_at(u, "output_tokens") {
            self.usage.output = n;
        }
        if let Some(n) = u32_at(u, "cache_read_input_tokens") {
            self.usage.cache_read = n;
        }
        if let Some(n) = u32_at(u, "cache_creation_input_tokens") {
            self.usage.cache_write = n;
        }
    }

    /// Process one SSE event.
    pub fn handle(
        &mut self,
        ev: &SseEvent,
        sink: &mut dyn StreamSink,
    ) -> Result<(), ProviderError> {
        if ev.data.is_empty() {
            return Ok(());
        }
        let v: Value =
            serde_json::from_str(&ev.data).map_err(|_| bad_stream("event data is not JSON"))?;
        let kind = v["type"].as_str().unwrap_or(ev.event.as_str());
        match kind {
            "message_start" => {
                let m = &v["message"];
                self.model = m["model"].as_str().map(str::to_string);
                self.apply_usage(&m["usage"]);
            }
            "content_block_start" => {
                let idx = v["index"]
                    .as_u64()
                    .ok_or_else(|| bad_stream("block index"))?;
                let b = &v["content_block"];
                let partial = match b["type"].as_str() {
                    Some("text") => {
                        let t = b["text"].as_str().unwrap_or("");
                        self.text_bytes = self.text_bytes.saturating_add(t.len());
                        if self.text_bytes > crate::transport::MAX_TEXT_BYTES {
                            return Err(crate::transport::text_over());
                        }
                        Partial::Text(t.to_string())
                    }
                    Some("tool_use") => {
                        // A missing, malformed or repeated id gets one of
                        // ours, so every call pairs with its own result.
                        let id = b["id"]
                            .as_str()
                            .filter(|i| {
                                crate::transport::valid_tool_id(i) && !self.ids.contains(*i)
                            })
                            .map_or_else(crate::transport::fallback_id, str::to_string);
                        self.ids.insert(id.clone());
                        let name = b["name"].as_str().unwrap_or("").to_string();
                        sink.event(StreamEvent::ToolUseStart {
                            id: id.clone(),
                            name: name.clone(),
                        });
                        Partial::Tool {
                            id,
                            name,
                            json: String::new(),
                        }
                    }
                    _ => Partial::Other,
                };
                self.open.insert(idx, partial);
            }
            "content_block_delta" => {
                let idx = v["index"]
                    .as_u64()
                    .ok_or_else(|| bad_stream("block index"))?;
                let d = &v["delta"];
                match (self.open.get_mut(&idx), d["type"].as_str()) {
                    (Some(Partial::Text(t)), Some("text_delta")) => {
                        let s = d["text"].as_str().unwrap_or("");
                        self.text_bytes = self.text_bytes.saturating_add(s.len());
                        if self.text_bytes > crate::transport::MAX_TEXT_BYTES {
                            return Err(crate::transport::text_over());
                        }
                        t.push_str(s);
                        sink.event(StreamEvent::TextDelta(s.to_string()));
                    }
                    (Some(Partial::Tool { id, json, .. }), Some("input_json_delta")) => {
                        let s = d["partial_json"].as_str().unwrap_or("");
                        self.args_bytes = self.args_bytes.saturating_add(s.len());
                        if self.args_bytes > crate::transport::MAX_TOOL_ARGS_BYTES {
                            return Err(crate::transport::args_over());
                        }
                        json.push_str(s);
                        sink.event(StreamEvent::ToolUseInputDelta {
                            id: id.clone(),
                            partial_json: s.to_string(),
                        });
                    }
                    (None, _) => return Err(bad_stream("delta for a block that was not started")),
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = v["index"]
                    .as_u64()
                    .ok_or_else(|| bad_stream("block index"))?;
                let partial = self
                    .open
                    .remove(&idx)
                    .ok_or_else(|| bad_stream("stop for a block that was not started"))?;
                let block = match partial {
                    Partial::Text(t) => Some(Block::Text(t)),
                    Partial::Tool { id, name, json } => {
                        let input = if json.trim().is_empty() {
                            Value::Object(Map::new())
                        } else {
                            // Kept as text for the turn loop's one strict
                            // repair (`govrun_tools::repair`); never run as is.
                            serde_json::from_str(&json).unwrap_or(Value::String(json))
                        };
                        Some(Block::ToolUse { id, name, input })
                    }
                    Partial::Other => None,
                };
                if let Some(b) = block {
                    self.done.insert(idx, b);
                    sink.event(StreamEvent::BlockDone);
                }
            }
            "message_delta" => {
                if let Some(s) = v["delta"]["stop_reason"].as_str() {
                    self.stop = Some(StopReason::from_api(s));
                }
                self.apply_usage(&v["usage"]);
            }
            "message_stop" => {
                self.finished = true;
                sink.event(StreamEvent::Done(self.usage));
            }
            "error" => {
                let et = v["error"]["type"].as_str().unwrap_or("");
                let msg = v["error"]["message"].as_str().unwrap_or("").to_string();
                return Err(match et {
                    "overloaded_error" => ProviderError::Overloaded,
                    "rate_limit_error" => ProviderError::RateLimited { retry_after: None },
                    "authentication_error" | "permission_error" => ProviderError::Auth,
                    "invalid_request_error" => ProviderError::BadRequest(msg),
                    _ => ProviderError::Transport(format!("stream error {et}: {msg}")),
                });
            }
            _ => {} // ping and future event types
        }
        Ok(())
    }

    /// The assembled response; errors if the stream ended early.
    pub fn finish(self, fallback_model: &str) -> Result<Response, ProviderError> {
        if !self.finished {
            return Err(bad_stream("stream ended before message_stop"));
        }
        Ok(Response {
            usage_reported: true,
            blocks: self.done.into_values().collect(),
            stop: self.stop.unwrap_or(StopReason::EndTurn),
            usage: self.usage,
            model: self.model.unwrap_or_else(|| fallback_model.to_string()),
        })
    }
}

/// Parse a complete SSE body (used by tests and replay).
pub fn assemble_sse(
    body: &[u8],
    fallback_model: &str,
    sink: &mut dyn StreamSink,
) -> Result<Response, ProviderError> {
    let mut sse = SseParser::default();
    let mut asm = Assembler::default();
    for ev in sse.push(body).into_iter().chain(sse.finish()) {
        asm.handle(&ev, sink)?;
    }
    asm.finish(fallback_model)
}
