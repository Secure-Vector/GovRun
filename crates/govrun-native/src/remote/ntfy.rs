//! The ntfy channel: our own HTTP calls on `reqwest` against the public
//! ntfy publish and subscribe API (works with ntfy; any server that
//! speaks it, self-hosted included).
//!
//! Posting an ask: `POST <url>` with the headers `Title: GovRun ask`,
//! `Priority: high`, `Tags: lock` and `Actions:` two `http` actions,
//! Approve and Deny, each a `POST <answers_url>` whose body is
//! `allow <id>` or `deny <id>`; the body is `<tool> · <summary>`, the
//! reason and the session's name, one per line.
//!
//! Reading answers: `GET <answers_url>/json?since=<start>`, one JSON
//! object per line, streamed while at least one ask is open; each
//! `message` event's text is read as `<allow|deny> <id>` and anything
//! else is ignored. An id is answered once.
//!
//! The access token `token_env` names is read each time it is used and
//! goes only into `Authorization: Bearer` on GovRun's own requests; it
//! never goes into a notification. The buttons carry only the token
//! `answer_token_env` names (one that can post answers and nothing else),
//! or none. Neither is ever stored. No request goes through a proxy.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use govrun_core::remote::{REMOTE_NTFY_VIA, RemoteSettings};

use super::{AnswerChannel, RemoteAnswer, RemoteAsk, RemoteError, parse_answer};

/// The connect timeout of every request.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The whole time one post may take.
pub const POST_TIMEOUT: Duration = Duration::from_secs(20);
/// A stream that sent nothing this long is opened again.
pub const IDLE_REOPEN: Duration = Duration::from_secs(60);
/// How often the stream checks whether any ask is still open.
const TICK: Duration = Duration::from_millis(250);
/// The pause before a failed stream is opened again.
const RETRY: Duration = Duration::from_secs(3);

/// Reads the token from the variable `token_env` names, at use.
pub type TokenLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What the posting side and the stream share.
struct Shared {
    /// Asks waiting on an answer: the stream runs while one is.
    open: Mutex<HashSet<String>>,
    /// Asks posted and not yet answered from the phone (an ask answered
    /// here stays, so a late answer is still seen and audited).
    posted: Mutex<HashSet<String>>,
    /// Asks closed here (answered or `/remote off`), possibly while their
    /// post was still in flight: never opened afterwards.
    closed: Mutex<HashSet<String>>,
    /// Stream lines dropped: not an answer, or for no ask posted here.
    dropped: AtomicU64,
    streaming: AtomicBool,
    /// `since` for the next stream: the start time, then the last
    /// message id seen.
    since: Mutex<String>,
}

/// The ntfy [`AnswerChannel`].
pub struct NtfyChannel {
    url: String,
    answers_url: String,
    token_env: Option<String>,
    answer_token_env: Option<String>,
    lookup: TokenLookup,
    shared: Arc<Shared>,
    tx: Sender<RemoteAnswer>,
    rx: Mutex<Option<Receiver<RemoteAnswer>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl NtfyChannel {
    /// The channel for `settings`; the token is read from the process
    /// environment each time it is used.
    pub fn new(settings: &RemoteSettings) -> NtfyChannel {
        NtfyChannel::with_lookup(settings, Arc::new(|name| std::env::var(name).ok()))
    }

    /// [`NtfyChannel::new`] with the token read through `lookup` (a test's
    /// stand-in for the environment).
    pub fn with_lookup(settings: &RemoteSettings, lookup: TokenLookup) -> NtfyChannel {
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (tx, rx) = std::sync::mpsc::channel();
        NtfyChannel {
            url: settings.url.clone(),
            answers_url: settings.answers_url.trim_end_matches('/').to_string(),
            token_env: settings.token_env.clone(),
            answer_token_env: settings.answer_token_env.clone(),
            lookup,
            shared: Arc::new(Shared {
                open: Mutex::new(HashSet::new()),
                posted: Mutex::new(HashSet::new()),
                closed: Mutex::new(HashSet::new()),
                dropped: AtomicU64::new(0),
                streaming: AtomicBool::new(false),
                since: Mutex::new(start.to_string()),
            }),
            tx,
            rx: Mutex::new(Some(rx)),
        }
    }

    fn token(&self, var: &Option<String>) -> Result<Option<String>, RemoteError> {
        let Some(name) = var else {
            return Ok(None);
        };
        let Some(t) = (self.lookup)(name).filter(|t| !t.trim().is_empty()) else {
            return Ok(None);
        };
        let t = t.trim().to_string();
        if !t.bytes().all(|b| b.is_ascii_graphic()) || t.contains([',', ';', '"', '\'']) {
            return Err(RemoteError::Setup(format!(
                "the token in {name} holds a character that cannot be sent"
            )));
        }
        Ok(Some(t))
    }

    /// Starts the stream when it is not running.
    fn ensure_stream(&self) {
        if self.shared.streaming.swap(true, Ordering::SeqCst) {
            return;
        }
        let shared = self.shared.clone();
        let tx = self.tx.clone();
        let url = format!("{}/json", self.answers_url);
        let token_env = self.token_env.clone();
        let lookup = self.lookup.clone();
        let spawned = std::thread::Builder::new()
            .name("govrun-remote".into())
            .spawn(move || {
                let token = || {
                    token_env
                        .as_deref()
                        .and_then(|n| lookup(n))
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                };
                stream(&shared, &tx, &url, &token);
            });
        if spawned.is_err() {
            self.shared.streaming.store(false, Ordering::SeqCst);
        }
    }
}

/// The `Actions` header: Approve and Deny, each an `http` action posting
/// its answer to the answers topic (the token header with it when set).
pub fn actions_header(answers_url: &str, id: &str, token: Option<&str>) -> String {
    let one = |label: &str, word: &str| {
        let mut a = format!("http, {label}, {answers_url}, method=POST, body={word} {id}");
        if let Some(t) = token {
            a.push_str(&format!(", headers.Authorization=Bearer {t}"));
        }
        a.push_str(", clear=true");
        a
    };
    format!("{}; {}", one("Approve", "allow"), one("Deny", "deny"))
}

/// The notification's text: `<tool> · <summary>`, the reason, the session.
pub fn body(ask: &RemoteAsk) -> String {
    format!(
        "{} · {}\n{}\n{}",
        ask.tool, ask.summary, ask.reason, ask.session_label
    )
}

fn client(timeout: Option<Duration>) -> Result<reqwest::Client, RemoteError> {
    let mut b = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        // Never through a proxy from the environment: the body and the
        // token go to the server the user named and nowhere else.
        .no_proxy()
        // Never follow a redirect off the server the user chose.
        .redirect(reqwest::redirect::Policy::none());
    if let Some(t) = timeout {
        b = b.timeout(t);
    }
    b.build().map_err(|e| RemoteError::Setup(e.to_string()))
}

/// A runtime of its own for one blocking call: the caller may itself be
/// on a runtime's thread, where `block_on` is not allowed, so the call
/// runs on a fresh thread.
fn on_own_runtime<T: Send>(f: impl std::future::Future<Output = T> + Send) -> Result<T, String> {
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| rt.block_on(f))
                .map_err(|e| e.to_string())
        })
        .join()
        .map_err(|_| "the remote thread stopped".to_string())?
    })
}

impl AnswerChannel for NtfyChannel {
    fn post(&self, ask: &RemoteAsk) -> Result<(), RemoteError> {
        let token = self.token(&self.token_env)?;
        // Only the answers-only token may ride in the buttons, never the
        // one GovRun posts and reads with.
        let answer_token = self.token(&self.answer_token_env)?;
        // The two variables may hold the same value: then the buttons
        // would carry the user's own token. Nothing is sent.
        if answer_token.is_some() && answer_token == token {
            return Err(RemoteError::Setup(
                "answer_token_env holds the same token as token_env: give the buttons a token that can only post answers"
                    .to_string(),
            ));
        }
        let actions = actions_header(&self.answers_url, &ask.id, answer_token.as_deref());
        let text = body(ask);
        let url = self.url.clone();
        let sent = on_own_runtime(async move {
            let mut req = client(Some(POST_TIMEOUT))?
                .post(&url)
                .header("Title", format!("{} ask", govrun_tui::brand::PRODUCT))
                .header("Priority", "high")
                .header("Tags", "lock")
                .header("Actions", actions)
                .body(text);
            if let Some(t) = &token {
                req = req.bearer_auth(t);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| RemoteError::Http(without_url(&e)))?;
            let status = resp.status();
            if status.is_success() {
                Ok(())
            } else {
                Err(RemoteError::Status(status.as_u16()))
            }
        })
        .map_err(RemoteError::Setup)?;
        sent?;
        let opened = {
            let mut open = lock(&self.shared.open);
            lock(&self.shared.posted).insert(ask.id.clone());
            // Closed while the post was in flight: it stays closed, or the
            // stream would wait on it for ever.
            if lock(&self.shared.closed).remove(&ask.id) {
                false
            } else {
                open.insert(ask.id.clone());
                true
            }
        };
        if opened {
            self.ensure_stream();
        }
        Ok(())
    }

    fn answers(&self) -> Receiver<RemoteAnswer> {
        lock(&self.rx)
            .take()
            .unwrap_or_else(|| std::sync::mpsc::channel().1)
    }

    fn close(&self, id: &str) {
        let mut open = lock(&self.shared.open);
        if !open.remove(id) {
            // Not open yet (its post is in flight) or never: remember it.
            let mut closed = lock(&self.shared.closed);
            if closed.len() >= 256 {
                closed.clear();
            }
            closed.insert(id.to_string());
        }
    }

    fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::SeqCst)
    }
}

/// A request error's text without its URL (the topic is a secret).
fn without_url(e: &reqwest::Error) -> String {
    let what = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else {
        "the request failed"
    };
    what.to_string()
}

/// True when the stream should stop: nothing is open. Clears the
/// running flag under the same lock a post inserts under, so a post
/// either sees the stream running or starts a new one.
fn should_stop(shared: &Shared) -> bool {
    let open = lock(&shared.open);
    if open.is_empty() {
        shared.streaming.store(false, Ordering::SeqCst);
        return true;
    }
    false
}

/// Streams the answers topic while an ask is open; re-opens after
/// [`IDLE_REOPEN`] of silence or a dropped connection.
fn stream(
    shared: &Shared,
    tx: &Sender<RemoteAnswer>,
    url: &str,
    token: &dyn Fn() -> Option<String>,
) {
    let run = async {
        let Ok(http) = client(None) else {
            return;
        };
        loop {
            if should_stop(shared) {
                return;
            }
            let since = lock(&shared.since).clone();
            let mut req = http.get(url).query(&[("since", since.as_str())]);
            if let Some(t) = token() {
                req = req.bearer_auth(t);
            }
            let resp = match tokio::time::timeout(CONNECT_TIMEOUT * 2, req.send()).await {
                Ok(Ok(r)) if r.status().is_success() => r,
                _ => {
                    pause(shared, RETRY).await;
                    continue;
                }
            };
            read(shared, tx, resp).await;
        }
    };
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(run),
        Err(_) => shared.streaming.store(false, Ordering::SeqCst),
    }
}

/// Sleeps `d` in ticks, ending early once nothing is open.
async fn pause(shared: &Shared, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if lock(&shared.open).is_empty() {
            return;
        }
        tokio::time::sleep(TICK).await;
    }
}

/// Reads one open stream line by line until it ends, goes idle or no ask
/// is open.
async fn read(shared: &Shared, tx: &Sender<RemoteAnswer>, mut resp: reqwest::Response) {
    let mut buf: Vec<u8> = Vec::new();
    let mut last = Instant::now();
    loop {
        if lock(&shared.open).is_empty() {
            return;
        }
        match tokio::time::timeout(TICK, resp.chunk()).await {
            Err(_) => {
                if last.elapsed() >= IDLE_REOPEN {
                    return;
                }
            }
            Ok(Ok(Some(bytes))) => {
                last = Instant::now();
                buf.extend_from_slice(&bytes);
                // A line longer than any message is dropped whole.
                if buf.len() > 64 * 1024 && !buf.contains(&b'\n') {
                    buf.clear();
                }
                while let Some(at) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=at).collect();
                    if let Ok(text) = std::str::from_utf8(&line) {
                        take_line(shared, tx, text);
                    }
                }
            }
            Ok(Ok(None)) | Ok(Err(_)) => return,
        }
    }
}

/// One stream line: a `message` event whose text answers a posted ask is
/// sent on; anything else is ignored.
fn take_line(shared: &Shared, tx: &Sender<RemoteAnswer>, line: &str) {
    let drop_one = || {
        shared.dropped.fetch_add(1, Ordering::SeqCst);
    };
    if line.trim().is_empty() {
        return;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        drop_one();
        return;
    };
    if v.get("event").and_then(|e| e.as_str()) != Some("message") {
        return;
    }
    if let Some(id) = v.get("id").and_then(|i| i.as_str())
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        *lock(&shared.since) = id.to_string();
    }
    let Some((allow, id)) = v
        .get("message")
        .and_then(|m| m.as_str())
        .and_then(parse_answer)
    else {
        drop_one();
        return;
    };
    // One answer per ask: the first one wins, a repeat is ignored.
    if !lock(&shared.posted).remove(&id) {
        drop_one();
        return;
    }
    lock(&shared.open).remove(&id);
    let _ = tx.send(RemoteAnswer {
        id,
        allow,
        via: REMOTE_NTFY_VIA.to_string(),
        at: SystemTime::now(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_actions_header_has_approve_and_deny_with_the_token_only_when_set() {
        let a = actions_header("https://h/ans", "abc", None);
        assert_eq!(
            a,
            "http, Approve, https://h/ans, method=POST, body=allow abc, clear=true; \
             http, Deny, https://h/ans, method=POST, body=deny abc, clear=true"
        );
        let t = actions_header("https://h/ans", "abc", Some("tk_1"));
        assert_eq!(t.matches("headers.Authorization=Bearer tk_1").count(), 2);
    }

    #[test]
    fn the_body_is_three_lines() {
        let ask = RemoteAsk {
            id: "abc".into(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: "destructive shell".into(),
            session_label: "shop".into(),
        };
        assert_eq!(body(&ask), "bash · rm -rf build\ndestructive shell\nshop");
    }
}
