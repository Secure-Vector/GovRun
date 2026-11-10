//! HTTP helpers shared by the OpenAI-compatible and Ollama providers:
//! retry timing, key scrubbing, timeouts and a counting sink.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::anthropic::RetryPolicy;
use crate::types::{KEY_CHECK_DEADLINE, KeyCheck, ProviderError, StreamEvent, StreamSink};

/// Wait before retry number `attempt` (0-based): the server's `retry-after`
/// when given, else exponential backoff with a little jitter; never more
/// than `max_wait`.
pub(crate) fn backoff(p: &RetryPolicy, attempt: u32, retry_after: Option<Duration>) -> Duration {
    let d = match retry_after {
        Some(ra) => ra,
        None => {
            let exp = p.base.saturating_mul(1u32 << attempt.min(16));
            let spread = (p.base.as_millis() as u64 / 2).max(1);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| u64::from(d.subsec_nanos()))
                .unwrap_or(0);
            exp + Duration::from_millis(nanos % spread)
        }
    };
    d.min(p.max_wait)
}

/// 429, overload and transport failures are worth another try.
pub(crate) fn retryable(e: &ProviderError) -> bool {
    matches!(
        e,
        ProviderError::RateLimited { .. } | ProviderError::Overloaded | ProviderError::Transport(_)
    )
}

/// Largest single SSE event or NDJSON line accepted (2 MiB).
pub(crate) const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
/// Largest accumulated tool-call argument text of one response, all calls
/// together, on every provider (8 MiB).
pub(crate) const MAX_TOOL_ARGS_BYTES: usize = 8 * 1024 * 1024;
/// Largest accumulated text of one response on every provider (8 MiB).
pub(crate) const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
/// The shortest ceiling on one provider call, retries included (20
/// minutes). A call that stops sending ends sooner, at the read timeout
/// (no event for 90 s); the ceiling only ends one that keeps sending past
/// any real answer. Dropping the call's future (the turn's cancel) still
/// ends it at once.
pub const CALL_DEADLINE: Duration = Duration::from_secs(20 * 60);
/// The longest ceiling the request's size can raise it to (6 hours).
pub const CALL_DEADLINE_MAX: Duration = Duration::from_secs(6 * 3600);
/// The slowest output rate the ceiling allows for (a local model on a
/// CPU): 2 tokens a second.
const SLOWEST_TOKENS_PER_S: u64 = 2;

/// The ceiling on one call: `configured` (`[limits] call_deadline_s`, a
/// policy may lower it) when set, else the time `max_output` tokens take
/// at the slowest rate, at least [`CALL_DEADLINE`] and at most
/// [`CALL_DEADLINE_MAX`].
pub fn call_deadline(configured: Option<Duration>, max_output: u32) -> Duration {
    configured.unwrap_or_else(|| {
        Duration::from_secs(u64::from(max_output) / SLOWEST_TOKENS_PER_S)
            .clamp(CALL_DEADLINE, CALL_DEADLINE_MAX)
    })
}

/// The response's tool arguments went over [`MAX_TOOL_ARGS_BYTES`].
pub(crate) fn args_over() -> ProviderError {
    bad_stream("tool arguments over 8 MiB")
}

/// The response's text went over [`MAX_TEXT_BYTES`].
pub(crate) fn text_over() -> ProviderError {
    bad_stream("text over 8 MiB")
}

/// `call` bounded by `deadline`: past it, a clean timeout error.
pub(crate) async fn within_deadline<T>(
    deadline: Duration,
    call: impl std::future::Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    match tokio::time::timeout(deadline, call).await {
        Ok(r) => r,
        Err(_) => Err(ProviderError::Transport(format!(
            "the call ran past its {} deadline",
            span(deadline)
        ))),
    }
}

/// `20 min`, `90 s`, `400 ms`.
fn span(d: Duration) -> String {
    if d.as_secs() >= 60 && d.as_secs() % 60 == 0 {
        format!("{} min", d.as_secs() / 60)
    } else if d.as_millis() >= 1000 {
        format!("{} s", d.as_secs())
    } else {
        format!("{} ms", d.as_millis())
    }
}

pub(crate) fn bad_stream(what: &str) -> ProviderError {
    ProviderError::Transport(format!("malformed stream: {what}"))
}

/// `text` with every occurrence of `secret` replaced, and any `user:pass@`
/// credentials inside URLs removed.
pub(crate) fn scrub(text: &str, secret: &str) -> String {
    let text = strip_url_credentials(text);
    if secret.is_empty() {
        text
    } else {
        text.replace(secret, "[redacted]")
    }
}

/// Removes the userinfo part (`user:pass@`) of every URL in `text`.
pub(crate) fn strip_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        // The authority ends at the first `/`, `?`, `#` or whitespace.
        let end = tail
            .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => out.push_str(&authority[at + 1..]),
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// A tool-call id for providers that send none (or a bad one): a random
/// per-process part and a counter, so a resumed session's new calls never
/// reuse the id of a call replayed from an earlier process.
pub(crate) fn fallback_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "call_gr{}_{}",
        process_tag(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Eight hex digits drawn once per process.
fn process_tag() -> &'static str {
    use std::hash::{BuildHasher, Hasher};
    static TAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TAG.get_or_init(|| {
        // std's RandomState is seeded from the OS's randomness.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        h.write_u128(nanos);
        format!("{:08x}", h.finish() as u32)
    })
}

/// A tool-call id providers accept: `^[a-zA-Z0-9_-]{1,64}$`.
pub fn valid_tool_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The error with `secret` removed from any text it carries.
pub(crate) fn scrub_error(e: ProviderError, secret: &str) -> ProviderError {
    match e {
        ProviderError::BadRequest(m) => ProviderError::BadRequest(scrub(&m, secret)),
        ProviderError::Transport(m) => ProviderError::Transport(scrub(&m, secret)),
        ProviderError::UnknownModel(m) => ProviderError::UnknownModel(scrub(&m, secret)),
        ProviderError::LocalModel(m) => ProviderError::LocalModel(scrub(&m, secret)),
        other => other,
    }
}

/// The error with every credential removed, for providers that sign with
/// AWS credentials and so hold no single key: each of `known` (the secret
/// access key and session token, when the environment has them) is
/// replaced, URL userinfo is dropped, and every pattern
/// [`govrun_core::secrets::redact`] knows (`AKIA`/`ASIA` key ids, session
/// tokens) is masked.
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
pub(crate) fn scrub_aws_error(e: ProviderError, known: &[&str]) -> ProviderError {
    let clean = |m: String| {
        let mut m = strip_url_credentials(&m);
        for k in known.iter().filter(|k| !k.is_empty()) {
            m = m.replace(k, "[redacted]");
        }
        govrun_core::secrets::redact(&m).0
    };
    match e {
        ProviderError::BadRequest(m) => ProviderError::BadRequest(clean(m)),
        ProviderError::Transport(m) => ProviderError::Transport(clean(m)),
        ProviderError::UnknownModel(m) => ProviderError::UnknownModel(clean(m)),
        ProviderError::LocalModel(m) => ProviderError::LocalModel(clean(m)),
        other => other,
    }
}

pub(crate) fn timed_out(t: Duration) -> ProviderError {
    ProviderError::Transport(format!("no data from the server for {} s", t.as_secs_f64()))
}

/// The message of an error body (`{"error":{"message":..}}` or
/// `{"error":".."}`), or the body itself, shortened.
pub(crate) fn error_message(body: &str) -> String {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let msg = parsed
        .as_ref()
        .and_then(|v| match &v["error"] {
            Value::String(s) => Some(s.clone()),
            e => e["message"].as_str().map(str::to_string),
        })
        .unwrap_or_else(|| body.to_string());
    msg.chars().take(500).collect()
}

/// Seconds in a `retry-after` header, if it is a sane number.
pub(crate) fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(crate::anthropic::parse_retry_after)
}

/// Forwards events and counts them, so a failure after output started is
/// not retried (a retry would replay the events).
pub(crate) struct Counting<'a> {
    pub(crate) inner: &'a mut dyn StreamSink,
    pub(crate) n: usize,
}

impl StreamSink for Counting<'_> {
    fn event(&mut self, e: StreamEvent) {
        self.n += 1;
        self.inner.event(e);
    }

    fn attempt_failed(&mut self) {
        self.inner.attempt_failed();
    }
}

/// Splits a byte stream into lines (for NDJSON), keeping a partial tail.
#[derive(Debug, Default)]
pub(crate) struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    /// Complete lines so far. A line longer than [`MAX_EVENT_BYTES`], or a
    /// tail that grows past it with no newline, is an error.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, ProviderError> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            if i > MAX_EVENT_BYTES {
                return Err(bad_stream("line over 2 MiB"));
            }
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let s = String::from_utf8_lossy(&line).trim().to_string();
            if !s.is_empty() {
                out.push(s);
            }
        }
        if self.buf.len() > MAX_EVENT_BYTES {
            return Err(bad_stream("line over 2 MiB"));
        }
        Ok(out)
    }

    pub(crate) fn finish(&mut self) -> Option<String> {
        let s = String::from_utf8_lossy(&std::mem::take(&mut self.buf))
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Sends a key check's request (a model list) within
/// [`KEY_CHECK_DEADLINE`]: the status decides ([`KeyCheck::of_status`]);
/// no answer is [`KeyCheck::Unknown`] with the reason, `secret` scrubbed.
pub(crate) async fn send_key_check(rb: reqwest::RequestBuilder, secret: &str) -> KeyCheck {
    match tokio::time::timeout(KEY_CHECK_DEADLINE, rb.send()).await {
        Err(_) => KeyCheck::Unknown(format!("no answer in {} s", KEY_CHECK_DEADLINE.as_secs())),
        Ok(Err(e)) => KeyCheck::Unknown(scrub(&e.to_string(), secret)),
        Ok(Ok(resp)) => KeyCheck::of_status(resp.status().as_u16()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sentinel AWS credentials (fake, shaped like real ones) in every
    /// error kind that carries text: none survives the AWS scrub.
    #[test]
    fn aws_credentials_never_survive_an_error() {
        let key_id = "AKIAGOVRUNSENTINEL01";
        let temp_id = "ASIAGOVRUNSENTINEL02";
        let secret = "govrunSentinelSecret/AccessKey+0123456789ab";
        let token = format!("IQoJb3JpZ2luX2VjGOVRUNSENTINEL{}", "Zm9v".repeat(10));
        let text = format!(
            "signature mismatch for {key_id} / {temp_id} secret {secret} \
             X-Amz-Security-Token: {token} at https://u:p@bedrock-runtime.us-east-1.amazonaws.com/x"
        );
        for e in [
            ProviderError::BadRequest(text.clone()),
            ProviderError::Transport(text.clone()),
            ProviderError::UnknownModel(text.clone()),
            ProviderError::LocalModel(text.clone()),
        ] {
            let out = scrub_aws_error(e, &[secret, token.as_str()]).to_string();
            for s in [key_id, temp_id, secret, token.as_str(), "u:p@"] {
                assert!(!out.contains(s), "{s} survived: {out}");
            }
            assert!(
                out.contains("bedrock-runtime.us-east-1.amazonaws.com"),
                "{out}"
            );
        }
        // Empty known secrets (nothing in the environment): patterns only.
        let out = scrub_aws_error(ProviderError::Transport(format!("id {key_id}")), &["", ""]);
        assert!(!out.to_string().contains(key_id));
        assert_eq!(
            scrub_aws_error(ProviderError::Auth, &[]),
            ProviderError::Auth
        );
    }

    #[test]
    fn backoff_is_capped_and_honours_retry_after() {
        let p = RetryPolicy {
            max_retries: 3,
            base: Duration::from_millis(100),
            max_wait: Duration::from_secs(1),
        };
        assert_eq!(
            backoff(&p, 0, Some(Duration::from_secs(9))),
            Duration::from_secs(1)
        );
        assert!(backoff(&p, 20, None) <= Duration::from_secs(1));
        assert!(backoff(&p, 0, None) >= Duration::from_millis(100));
    }

    #[test]
    fn error_message_shapes() {
        assert_eq!(error_message(r#"{"error":{"message":"bad"}}"#), "bad");
        assert_eq!(error_message(r#"{"error":"missing"}"#), "missing");
        assert_eq!(error_message("plain"), "plain");
    }

    #[test]
    fn lines_split_across_chunks() {
        let mut l = Lines::default();
        assert!(l.push(b"{\"a\":").unwrap().is_empty());
        assert_eq!(l.push(b"1}\n{\"b\"").unwrap(), vec!["{\"a\":1}"]);
        assert_eq!(l.push(b":2}\n\n").unwrap(), vec!["{\"b\":2}"]);
        assert_eq!(l.finish(), None);
    }

    #[test]
    fn lines_trickle_without_newline_errors() {
        let mut l = Lines::default();
        let chunk = vec![b'x'; 64 * 1024];
        let mut failed = false;
        for _ in 0..40 {
            if l.push(&chunk).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed);
        assert!(l.buf.len() <= MAX_EVENT_BYTES + chunk.len());
    }

    #[test]
    fn url_credentials_are_stripped() {
        assert_eq!(
            strip_url_credentials("error sending to https://bob:hunter2@gw.example/v1/chat (x)"),
            "error sending to https://gw.example/v1/chat (x)"
        );
        assert_eq!(
            strip_url_credentials("http://h:1/a b://c"),
            "http://h:1/a b://c"
        );
        assert_eq!(
            scrub("k=SECRET at http://u:p@h", "SECRET"),
            "k=[redacted] at http://h"
        );
    }

    #[test]
    fn fallback_ids_are_unique() {
        assert_ne!(fallback_id(), fallback_id());
    }

    #[test]
    fn fallback_ids_carry_a_per_process_prefix() {
        // A bare counter restarts at `call_gr1` in every process, so a
        // resumed session's new call would reuse a replayed call's id.
        let id = fallback_id();
        let rest = id.strip_prefix("call_gr").expect("prefix");
        assert!(
            !rest.chars().all(|c| c.is_ascii_digit()),
            "no per-process part: {id}"
        );
        assert!(id.len() <= 64);
        assert!(
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
    }
}
