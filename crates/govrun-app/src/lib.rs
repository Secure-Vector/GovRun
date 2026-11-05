//! A loopback client for the local SecureVector app.
//!
//! When govrun is not connected to the app (`Connection::NotConnected`),
//! there is no threat or leak detection and no tool-permission verdicts:
//! govrun runs standalone and records only its local audit log.
//!
//! Every call is fail-open with a bounded timeout. Callers treat any error
//! as "no verdict" and fall back to the harness defaults. The client only
//! ever talks to a loopback address.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use govrun_core::{AppConfig, Error, Result, VerdictKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The port the app listens on when nothing else says otherwise.
pub const DEFAULT_PORT: u16 = 8741;

/// The runtime kind govrun reports to the app.
pub const RUNTIME_KIND: &str = "govrun";

/// Environment variable carrying an optional bearer key for the app.
pub const API_KEY_ENV: &str = "SECUREVECTOR_API_KEY";

/// Environment variable the parent harness sets to the connected app URL.
pub const APP_URL_ENV: &str = "GOVRUN_APP_URL";

/// Capacity of the background post queue; posts beyond it are dropped.
pub const POST_QUEUE_CAPACITY: usize = 256;

const HEALTH_TIMEOUT: Duration = Duration::from_millis(300);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(50);
const OVERRIDES_TIMEOUT: Duration = Duration::from_millis(100);
const OVERRIDES_TTL: Duration = Duration::from_secs(1);
const OVERRIDES_CACHE_MAX: usize = 32;
const SENTINEL_WAIT: Duration = Duration::from_millis(200);
/// How long `session_close` waits for its row to leave.
const SESSION_END_WAIT: Duration = Duration::from_secs(1);
const AUDIT_TIMEOUT: Duration = Duration::from_millis(2000);
const EGRESS_TIMEOUT: Duration = Duration::from_millis(400);
const JIT_TIMEOUT: Duration = Duration::from_millis(1000);
const COST_TIMEOUT: Duration = Duration::from_millis(2000);

pub mod link;
pub use link::{AppLink, AppState, AppStatus, LinkEvent, RETRY_EVERY};

const CALL_AUDIT_PATH: &str = "/api/tool-permissions/call-audit";
const COST_PATH: &str = "/api/costs/track";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The HTTP half of the client, cloned into the post worker.
#[derive(Clone)]
struct Http {
    base_url: String,
    api_key: Option<String>,
    agent: ureq::Agent,
}

impl Http {
    fn request(&self, method: &str, path: &str, timeout: Duration) -> ureq::Request {
        let req = self
            .agent
            .request(method, &format!("{}{}", self.base_url, path))
            .timeout(timeout);
        match &self.api_key {
            Some(key) => req.set("Authorization", &format!("Bearer {key}")),
            None => req,
        }
    }

    fn post_json(&self, path: &str, body: &Value, timeout: Duration) -> Result<String> {
        let resp = self
            .request("POST", path, timeout)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        read_ok(resp, path)
    }
}

/// Accepts only a 2xx answer and returns its body. Redirects are never
/// followed, so a 3xx is an error too.
fn read_ok(resp: std::result::Result<ureq::Response, ureq::Error>, path: &str) -> Result<String> {
    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => {
            return Err(Error::Config(format!("app returned {code} for {path}")));
        }
        Err(ureq::Error::Transport(_)) => return Err(Error::NotConnected),
    };
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(Error::Config(format!("app returned {status} for {path}")));
    }
    resp.into_string().map_err(|_| Error::NotConnected)
}

struct Job {
    path: &'static str,
    body: Value,
    timeout: Duration,
}

type Pending = Arc<(Mutex<usize>, Condvar)>;

/// One background worker per client, fed in FIFO order.
struct PostQueue {
    tx: SyncSender<Job>,
    pending: Pending,
}

struct Shared {
    http: Http,
    warning: Option<String>,
    overrides_cache: Mutex<HashMap<String, (Instant, Vec<Override>)>>,
    queue: OnceLock<PostQueue>,
    dropped_posts: AtomicU64,
    /// Events sent to the app this session (queued posts, egress and
    /// cost reports).
    forwarded: AtomicU64,
    /// Queued posts in a row that found no app (reset by any answer).
    post_failures: Arc<AtomicU32>,
    /// Per-request timeout of a queued call-audit post ([`AUDIT_TIMEOUT`];
    /// tests set a longer one to hold the worker still).
    audit_timeout: Duration,
}

/// A client for talking to a running SecureVector app instance. Cheap to
/// clone; clones share one post worker and one overrides cache.
#[derive(Clone)]
pub struct AppClient {
    shared: Arc<Shared>,
}

/// Whether govrun is connected to a running SecureVector app.
#[derive(Clone)]
pub enum Connection {
    Connected(AppClient),
    NotConnected,
}

static DISCOVERY_WARNING: Mutex<Option<String>> = Mutex::new(None);

impl Connection {
    /// True when a running app answered the health check.
    pub fn is_connected(&self) -> bool {
        matches!(self, Connection::Connected(_))
    }

    /// The client, when connected.
    pub fn client(&self) -> Option<&AppClient> {
        match self {
            Connection::Connected(c) => Some(c),
            Connection::NotConnected => None,
        }
    }

    /// A configuration warning from discovery, for example a non-loopback
    /// host that was replaced with 127.0.0.1.
    pub fn warning(&self) -> Option<String> {
        match self {
            Connection::Connected(c) => c.warning().map(str::to_string),
            Connection::NotConnected => lock(&DISCOVERY_WARNING).clone(),
        }
    }

    /// Builds a connection from `GOVRUN_APP_URL` without a health call.
    /// Used by short-lived relay processes whose parent already connected.
    pub fn from_env() -> Connection {
        match AppClient::from_env() {
            Some(c) => Connection::Connected(c),
            None => Connection::NotConnected,
        }
    }
}

/// One synced tool-permission row from the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    pub tool_id: String,
    pub effect: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requestable: Option<bool>,
}

/// The synced-overrides response body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OverridesResponse {
    #[serde(default)]
    pub synced: Vec<Override>,
    #[serde(default)]
    pub total: u32,
}

/// The app's decision for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub verdict: VerdictKind,
    pub reason: Option<String>,
}

/// The action recorded in a call-audit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    Block,
    Allow,
    LogOnly,
}

impl From<VerdictKind> for AuditAction {
    fn from(v: VerdictKind) -> Self {
        match v {
            VerdictKind::Deny => AuditAction::Block,
            VerdictKind::Ask => AuditAction::LogOnly,
            VerdictKind::Allow => AuditAction::Allow,
        }
    }
}

/// One call-audit row. `runtime_kind` and `is_essential` are filled in by
/// the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditBody {
    pub tool_id: String,
    pub function_name: String,
    pub action: AuditAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args_preview: Option<String>,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

impl AuditBody {
    /// A minimal row with only the required fields set.
    pub fn new(
        tool_id: impl Into<String>,
        function_name: impl Into<String>,
        action: AuditAction,
        session_id: impl Into<String>,
    ) -> AuditBody {
        AuditBody {
            tool_id: tool_id.into(),
            function_name: function_name.into(),
            action,
            risk: None,
            reason: None,
            args_preview: None,
            session_id: session_id.into(),
            request_id: None,
        }
    }
}

/// One rule verdict inside an egress evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EgressRuleVerdict {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub remediation: Option<String>,
}

/// The app's egress evaluation for one tool call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EgressVerdict {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub verdicts: Vec<EgressRuleVerdict>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl EgressVerdict {
    /// True when the app says to block the call.
    pub fn is_block(&self) -> bool {
        self.action.eq_ignore_ascii_case("block")
    }
}

/// A just-in-time permission request. Agents can only create these; a
/// human approves them in the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JitRequest {
    pub tool_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function_name: Option<String>,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub justification: Option<String>,
}

/// One model call's token usage for cost tracking
/// (`POST /api/costs/track`). The fields added after `input_cached_tokens`
/// are left out of the body when unset, so an older app sees the body it
/// always did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CostRecord {
    pub agent_id: String,
    pub provider: String,
    pub model_id: String,
    /// Uncached input tokens unless `input_includes_cached` says otherwise.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Tokens read from the prompt cache.
    pub input_cached_tokens: u64,
    /// Tokens written to the prompt cache.
    #[serde(skip_serializing_if = "is_zero")]
    pub input_cache_write_tokens: u64,
    /// Whether `input_tokens` already counts the cache reads and writes;
    /// `None` leaves it to the app's per-provider convention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_includes_cached: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The sender's id for this call: the app records a repeat for the
    /// same agent once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The app's provider name (its pricing table's `provider` key) for a
/// GovRun provider id: `google` is `gemini`, `xai` is `grok`; every other
/// id (`anthropic`, `bedrock`, `openai`, `ollama`, `mistral`, ...) is the
/// same word, lower-cased.
pub fn app_provider(provider: &str) -> String {
    let p = provider.trim().to_ascii_lowercase();
    match p.as_str() {
        "google" => "gemini".to_string(),
        "xai" => "grok".to_string(),
        _ => p,
    }
}

fn effect_verdict(effect: &str) -> Option<VerdictKind> {
    match effect.trim().to_ascii_lowercase().as_str() {
        "allow" => Some(VerdictKind::Allow),
        "deny" => Some(VerdictKind::Deny),
        "prompt" => Some(VerdictKind::Ask),
        _ => None,
    }
}

fn strictness(v: VerdictKind) -> u8 {
    match v {
        VerdictKind::Deny => 2,
        VerdictKind::Ask => 1,
        VerdictKind::Allow => 0,
    }
}

/// Decides a tool call against synced override rows.
///
/// Tiers, highest first; the first tier with a matching row decides:
/// 1. per-run rules: `*` rows whose `session_id` equals the caller's;
/// 2. session-scoped rows for this tool (JIT grants for this session);
/// 3. plain rows for this tool;
/// 4. global defaults: `*` rows without a `session_id`.
///
/// Rows scoped to another session never apply. Tool matching is
/// case-insensitive. Within a tier, deny beats prompt beats allow; among
/// equals the first row wins. Rows with an unknown effect are skipped. No
/// match returns `None`, so the harness defaults apply.
pub fn decide(overrides: &[Override], tool_id: &str, session_id: &str) -> Option<Decision> {
    fn scope(o: &Override) -> Option<&str> {
        o.session_id.as_deref().filter(|s| !s.is_empty())
    }
    let is_star = |o: &Override| o.tool_id.trim() == "*";
    let tool_matches = |o: &Override| o.tool_id.trim().eq_ignore_ascii_case(tool_id.trim());

    let tier = |o: &Override| -> Option<u8> {
        match (is_star(o), scope(o)) {
            (_, Some(s)) if s != session_id => None,
            (true, Some(_)) => Some(0),
            (false, Some(_)) if tool_matches(o) => Some(1),
            (false, None) if tool_matches(o) => Some(2),
            (true, None) => Some(3),
            _ => None,
        }
    };

    let mut best: Option<(u8, u8, &Override, VerdictKind)> = None;
    for o in overrides {
        let (Some(t), Some(v)) = (tier(o), effect_verdict(&o.effect)) else {
            continue;
        };
        let s = strictness(v);
        let better = match best {
            None => true,
            Some((bt, bs, _, _)) => t < bt || (t == bt && s > bs),
        };
        if better {
            best = Some((t, s, o, v));
        }
    }
    best.map(|(_, _, o, verdict)| Decision {
        verdict,
        reason: o.reason.clone(),
    })
}

/// Resolves the app port: the configured port, else `web_port` from the
/// app's `runtime.json` contents, else [`DEFAULT_PORT`].
pub fn resolve_port(cfg: &AppConfig, runtime_json: Option<&str>) -> u16 {
    if let Some(port) = cfg.port {
        return port;
    }
    runtime_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.get("web_port").and_then(Value::as_u64))
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_PORT)
}

/// Resolves the configured host to a loopback address. Anything that is
/// not a loopback IP literal becomes 127.0.0.1, with a warning.
pub fn loopback_host(host: &str) -> (IpAddr, Option<String>) {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    let fallback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return (fallback, None);
    }
    match host.parse::<IpAddr>() {
        Ok(ip) if ip.is_loopback() => (ip, None),
        _ => (
            fallback,
            Some(format!(
                "app host {host:?} is not a loopback address; using 127.0.0.1"
            )),
        ),
    }
}

/// Splits `http://host:port[/...]` and forces the host onto loopback.
/// Returns the base URL and a warning when the input was not a loopback
/// `http://` URL.
fn loopback_base(url: &str) -> (String, Option<String>) {
    let fallback = || {
        format!(
            "http://{}",
            SocketAddr::new(Ipv4Addr::LOCALHOST.into(), DEFAULT_PORT)
        )
    };
    let Some(rest) = url.trim().strip_prefix("http://") else {
        return (
            fallback(),
            Some("app URL is not a loopback http URL; using 127.0.0.1".to_string()),
        );
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !p.contains(']') => (h, p.parse::<u16>().ok()),
        _ => (authority, None),
    };
    let Some(port) = port.filter(|p| *p != 0) else {
        return (
            fallback(),
            Some("app URL has no valid port; using 127.0.0.1".to_string()),
        );
    };
    let (ip, warning) = loopback_host(host);
    (format!("http://{}", SocketAddr::new(ip, port)), warning)
}

/// Where the app writes its runtime file: `~/.securevector/runtime.json`.
pub fn runtime_json_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".securevector").join("runtime.json"))
}

/// The address discovery tries, for display: the explicit app URL when
/// given, else the configured host with the resolved port.
pub fn discovery_address(cfg: &AppConfig, app_url: Option<&str>) -> String {
    if let Some(url) = app_url.map(str::trim).filter(|u| !u.is_empty()) {
        return loopback_base(url).0;
    }
    let runtime = (runtime_file_state() == RuntimeFile::Trusted)
        .then(|| runtime_json_path().and_then(|p| std::fs::read_to_string(p).ok()))
        .flatten();
    let port = resolve_port(cfg, runtime.as_deref());
    let (ip, _) = loopback_host(&cfg.host);
    format!("http://{}", SocketAddr::new(ip, port))
}

/// What the app's runtime file says about whether to look for the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeFile {
    /// No runtime file: the app was never run here.
    Missing,
    /// Owned by this user and not writable by group or others.
    Trusted,
    /// There, but owned by someone else or writable by group or others.
    Untrusted,
}

/// The muted reason shown when the runtime file is not trusted.
pub const RUNTIME_NOT_TRUSTED: &str = "runtime file not trusted";

/// [`RuntimeFile`] for `path`. Off Unix every existing file is trusted.
pub fn runtime_file_state_at(path: &std::path::Path) -> RuntimeFile {
    let Ok(meta) = std::fs::metadata(path) else {
        return RuntimeFile::Missing;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me || meta.mode() & 0o022 != 0 {
            return RuntimeFile::Untrusted;
        }
    }
    let _ = meta;
    RuntimeFile::Trusted
}

/// [`RuntimeFile`] for `~/.securevector/runtime.json`.
pub fn runtime_file_state() -> RuntimeFile {
    runtime_json_path().map_or(RuntimeFile::Missing, |p| runtime_file_state_at(&p))
}

fn env_api_key() -> Option<String> {
    std::env::var(API_KEY_ENV).ok().filter(|k| !k.is_empty())
}

impl AppClient {
    /// A client for `base_url`, using `SECUREVECTOR_API_KEY` when set.
    pub fn new(base_url: impl Into<String>) -> AppClient {
        AppClient::with_api_key(base_url, env_api_key())
    }

    /// A client for `base_url` with an explicit bearer key (or none). The
    /// URL is forced onto a loopback address; a replaced host is reported
    /// through [`AppClient::warning`].
    pub fn with_api_key(base_url: impl Into<String>, api_key: Option<String>) -> AppClient {
        let (base, warning) = loopback_base(&base_url.into());
        AppClient::build(base, api_key, warning)
    }

    fn build(base_url: String, api_key: Option<String>, warning: Option<String>) -> AppClient {
        AppClient::build_with(base_url, api_key, warning, CONNECT_TIMEOUT, AUDIT_TIMEOUT)
    }

    /// [`AppClient::build`] with explicit connect and call-audit timeouts.
    fn build_with(
        base_url: String,
        api_key: Option<String>,
        warning: Option<String>,
        connect_timeout: Duration,
        audit_timeout: Duration,
    ) -> AppClient {
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(connect_timeout)
            .build();
        AppClient {
            shared: Arc::new(Shared {
                http: Http {
                    base_url: base_url.trim_end_matches('/').to_string(),
                    api_key,
                    agent,
                },
                warning,
                overrides_cache: Mutex::new(HashMap::new()),
                queue: OnceLock::new(),
                dropped_posts: AtomicU64::new(0),
                forwarded: AtomicU64::new(0),
                post_failures: Arc::new(AtomicU32::new(0)),
                audit_timeout,
            }),
        }
    }

    /// A loopback client whose call-audit posts and connects take up to the
    /// given timeouts: tests hold the post worker still on one post that
    /// outlasts the test.
    #[cfg(test)]
    fn with_timeouts_for_tests(
        base_url: &str,
        connect_timeout: Duration,
        audit_timeout: Duration,
    ) -> AppClient {
        let (base, warning) = loopback_base(base_url);
        AppClient::build_with(base, None, warning, connect_timeout, audit_timeout)
    }

    /// A client for a loopback `http://<ip>:<port>` URL, with no health
    /// call. Returns `None` for anything else.
    pub fn from_url(url: &str, api_key: Option<String>) -> Option<AppClient> {
        let (base, warning) = loopback_base(url);
        if warning.is_some() {
            return None;
        }
        Some(AppClient::build(base, api_key, None))
    }

    /// A client from `GOVRUN_APP_URL` (set by the parent harness when it is
    /// connected), with no health call. `None` when unset or not loopback.
    pub fn from_env() -> Option<AppClient> {
        let url = std::env::var(APP_URL_ENV).ok()?;
        AppClient::from_url(&url, env_api_key())
    }

    pub fn base_url(&self) -> &str {
        &self.shared.http.base_url
    }

    /// The discovery warning attached to this client, if any.
    pub fn warning(&self) -> Option<&str> {
        self.shared.warning.as_deref()
    }

    /// Discovers a running app. When `GOVRUN_APP_URL` is set, that address
    /// alone is tried (see [`AppClient::discover_url`]); otherwise the port
    /// is resolved from config and the runtime file. Either way `GET
    /// /health` must answer 2xx within 300 ms.
    pub fn discover(cfg: &AppConfig) -> Connection {
        AppClient::discover_from(cfg, std::env::var(APP_URL_ENV).ok().as_deref())
    }

    /// [`AppClient::discover`] with the `GOVRUN_APP_URL` value passed in.
    pub fn discover_from(cfg: &AppConfig, app_url: Option<&str>) -> Connection {
        if let Some(conn) = AppClient::discover_url(app_url) {
            return conn;
        }
        match runtime_file_state() {
            RuntimeFile::Untrusted => {
                *lock(&DISCOVERY_WARNING) = Some(RUNTIME_NOT_TRUSTED.to_string());
                Connection::NotConnected
            }
            _ => {
                let runtime = runtime_json_path().and_then(|p| std::fs::read_to_string(p).ok());
                AppClient::discover_with(cfg, runtime.as_deref(), env_api_key())
            }
        }
    }

    /// Discovery again, after startup: with no explicit `GOVRUN_APP_URL`
    /// it looks only when the runtime file is trusted, so a listener that
    /// merely takes the configured port is never adopted later.
    pub fn rediscover(cfg: &AppConfig) -> Connection {
        let explicit = std::env::var(APP_URL_ENV).is_ok_and(|u| !u.trim().is_empty());
        if explicit || runtime_file_state() == RuntimeFile::Trusted {
            AppClient::discover(cfg)
        } else {
            Connection::NotConnected
        }
    }

    /// The connection for an explicit app URL (`GOVRUN_APP_URL`): `None`
    /// when unset or blank, so the caller discovers as usual; otherwise
    /// connected only when that loopback address answers `/health`. The
    /// configured port is never tried in its place.
    pub fn discover_url(url: Option<&str>) -> Option<Connection> {
        let url = url.map(str::trim).filter(|u| !u.is_empty())?;
        Some(match AppClient::from_url(url, env_api_key()) {
            Some(c) if c.health() => Connection::Connected(c),
            _ => Connection::NotConnected,
        })
    }

    /// [`AppClient::discover`] with the runtime file contents and the
    /// bearer key passed in explicitly.
    pub fn discover_with(
        cfg: &AppConfig,
        runtime_json: Option<&str>,
        api_key: Option<String>,
    ) -> Connection {
        let port = resolve_port(cfg, runtime_json);
        let (ip, warning) = loopback_host(&cfg.host);
        *lock(&DISCOVERY_WARNING) = warning.clone();
        let addr = SocketAddr::new(ip, port);
        let client = AppClient::build(format!("http://{addr}"), api_key, warning);
        if client.health() {
            Connection::Connected(client)
        } else {
            Connection::NotConnected
        }
    }

    /// True when `GET /health` answers 2xx within 300 ms.
    pub fn health(&self) -> bool {
        // The bearer key is never sent here: whatever listens on the port
        // can answer /health, so the key must not go to it.
        let resp = self
            .shared
            .http
            .agent
            .request("GET", &format!("{}/health", self.shared.http.base_url))
            .timeout(HEALTH_TIMEOUT)
            .call();
        read_ok(resp, "/health").is_ok()
    }

    /// Fetches the synced tool-permission rows for this session.
    pub fn synced_overrides(&self, session_id: &str) -> Result<Vec<Override>> {
        self.synced_overrides_response(session_id).map(|r| r.synced)
    }

    /// Fetches the full synced-overrides body, including `total`.
    pub fn synced_overrides_response(&self, session_id: &str) -> Result<OverridesResponse> {
        let path = "/api/tool-permissions/synced-overrides";
        let resp = self
            .shared
            .http
            .request("GET", path, OVERRIDES_TIMEOUT)
            .query("runtime", RUNTIME_KIND)
            .query("session_id", session_id)
            .call();
        let raw = read_ok(resp, path)?;
        serde_json::from_str(&raw)
            .map_err(|e| Error::Config(format!("bad synced-overrides response: {e}")))
    }

    /// Synced rows through a 1 s cache keyed by session.
    fn cached_overrides(&self, session_id: &str) -> Result<Vec<Override>> {
        if let Some((at, rows)) = lock(&self.shared.overrides_cache).get(session_id)
            && at.elapsed() < OVERRIDES_TTL
        {
            return Ok(rows.clone());
        }
        let rows = self.synced_overrides(session_id)?;
        let mut cache = lock(&self.shared.overrides_cache);
        cache.retain(|_, (at, _)| at.elapsed() < OVERRIDES_TTL);
        while cache.len() >= OVERRIDES_CACHE_MAX {
            let oldest = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => cache.remove(&k),
                None => break,
            };
        }
        cache.insert(session_id.to_string(), (Instant::now(), rows.clone()));
        Ok(rows)
    }

    /// The app's verdict for a tool call, or `None` when the app has no
    /// matching rule or cannot be reached in time (fail-open).
    pub fn verdict(&self, tool_id: &str, session_id: &str) -> Option<Decision> {
        self.verdict_checked(tool_id, session_id).ok().flatten()
    }

    /// [`AppClient::verdict`] that tells the two `None`s apart: `Ok(None)`
    /// is no matching rule, `Err` is rules that could not be fetched.
    pub fn verdict_checked(
        &self,
        tool_id: &str,
        session_id: &str,
    ) -> std::result::Result<Option<Decision>, String> {
        let overrides = self
            .cached_overrides(session_id)
            .map_err(|e| e.to_string())?;
        Ok(decide(&overrides, tool_id, session_id))
    }

    /// How many tool-permission rules apply to `session_id`, or `None`
    /// when they cannot be fetched.
    pub fn rule_count(&self, session_id: &str) -> Option<usize> {
        self.cached_overrides(session_id).ok().map(|r| r.len())
    }

    fn queue(&self) -> &PostQueue {
        self.shared.queue.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Job>(POST_QUEUE_CAPACITY);
            let pending: Pending = Arc::new((Mutex::new(0), Condvar::new()));
            let http = self.shared.http.clone();
            let worker_pending = Arc::clone(&pending);
            let failures = Arc::clone(&self.shared.post_failures);
            std::thread::spawn(move || {
                for job in rx {
                    match http.post_json(job.path, &job.body, job.timeout) {
                        Err(Error::NotConnected) => {
                            failures.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => failures.store(0, Ordering::Relaxed),
                    }
                    let (count, cv) = &*worker_pending;
                    let mut n = lock(count);
                    *n = n.saturating_sub(1);
                    cv.notify_all();
                }
            });
            PostQueue { tx, pending }
        })
    }

    /// Queues one post for the background worker, in FIFO order. When the
    /// queue is full the post is dropped and counted, unless `wait` is set:
    /// then it retries for up to that long first.
    fn enqueue(&self, path: &'static str, body: Value, timeout: Duration, wait: Option<Duration>) {
        let queue = self.queue();
        let (count, _) = &*queue.pending;
        *lock(count) += 1;
        let mut job = Job {
            path,
            body,
            timeout,
        };
        let until = wait.map(|w| Instant::now() + w);
        let sent = loop {
            match queue.tx.try_send(job) {
                Ok(()) => break true,
                Err(TrySendError::Full(back)) if until.is_some_and(|u| Instant::now() < u) => {
                    job = back;
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => break false,
            }
        };
        match sent {
            true => {
                self.shared.forwarded.fetch_add(1, Ordering::Relaxed);
            }
            false => {
                let mut n = lock(count);
                *n = n.saturating_sub(1);
                self.shared.dropped_posts.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Blocks until every queued post has been sent or `deadline` passes.
    /// Returns true when the queue drained.
    pub fn flush(&self, deadline: Duration) -> bool {
        let Some(queue) = self.shared.queue.get() else {
            return true;
        };
        let until = Instant::now() + deadline;
        let (count, cv) = &*queue.pending;
        let mut n = lock(count);
        while *n > 0 {
            let now = Instant::now();
            if now >= until {
                return false;
            }
            n = match cv.wait_timeout(n, until - now) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        true
    }

    /// Events sent to the app by this client (queued posts, egress and
    /// cost reports).
    pub fn forwarded(&self) -> u64 {
        self.shared.forwarded.load(Ordering::Relaxed)
    }

    /// Forgets the failed posts in a row (a health check just passed).
    pub fn reset_post_failures(&self) {
        self.shared.post_failures.store(0, Ordering::Relaxed);
    }

    /// Queued posts in a row that found no app.
    pub fn post_failures(&self) -> u32 {
        self.shared.post_failures.load(Ordering::Relaxed)
    }

    /// Posts dropped because the queue was full.
    pub fn dropped_posts(&self) -> u64 {
        self.shared.dropped_posts.load(Ordering::Relaxed)
    }

    /// Records a call-audit row on the background worker. Never blocks.
    pub fn record_call_audit(&self, body: AuditBody) {
        self.enqueue(
            CALL_AUDIT_PATH,
            audit_wire(&body),
            self.shared.audit_timeout,
            None,
        );
    }

    /// Announces a session to the app with the session-start sentinel.
    /// Queued like any call-audit row, so it precedes later rows. If the
    /// queue is full it waits up to 200 ms for room before giving up.
    pub fn session_open(&self, session_id: &str) {
        let body = AuditBody::new(
            "__session_start__",
            "session_start",
            AuditAction::Allow,
            session_id,
        );
        self.enqueue(
            CALL_AUDIT_PATH,
            audit_wire(&body),
            self.shared.audit_timeout,
            Some(SENTINEL_WAIT),
        );
    }

    /// Tells the app the session is over (the session-end sentinel). Waits
    /// up to 1 s for the queue to drain so the row leaves before the
    /// process exits.
    pub fn session_close(&self, session_id: &str) {
        self.marker("__session_end__", "session_end", session_id);
        self.flush(SESSION_END_WAIT);
    }

    /// Marks the end of one turn in the session (the turn-end sentinel).
    pub fn turn_end(&self, session_id: &str) {
        self.marker("__turn_end__", "turn_end", session_id);
    }

    fn marker(&self, tool_id: &str, function: &str, session_id: &str) {
        let body = AuditBody::new(tool_id, function, AuditAction::Allow, session_id);
        self.enqueue(
            CALL_AUDIT_PATH,
            audit_wire(&body),
            self.shared.audit_timeout,
            Some(SENTINEL_WAIT),
        );
    }

    /// Asks the app to evaluate a tool call for egress.
    pub fn evaluate_egress(
        &self,
        tool_name: &str,
        tool_input: &Value,
        session_id: &str,
    ) -> Result<EgressVerdict> {
        let body = serde_json::json!({
            "tool_name": tool_name,
            "tool_input": tool_input,
            "runtime_kind": RUNTIME_KIND,
            "session_id": session_id,
        });
        self.shared.forwarded.fetch_add(1, Ordering::Relaxed);
        let raw = self
            .shared
            .http
            .post_json("/api/egress/evaluate", &body, EGRESS_TIMEOUT)?;
        serde_json::from_str(&raw).map_err(|e| Error::Config(format!("bad egress response: {e}")))
    }

    /// Creates a just-in-time permission request for a human to review.
    pub fn request_jit(&self, req: JitRequest) -> Result<()> {
        let mut body = serde_json::to_value(&req)?;
        body["runtime_kind"] = Value::from(RUNTIME_KIND);
        self.shared.forwarded.fetch_add(1, Ordering::Relaxed);
        self.shared
            .http
            .post_json("/api/jit/requests", &body, JIT_TIMEOUT)
            .map(|_| ())
    }

    /// Reports one model call's token usage and waits for the answer.
    pub fn track_cost(&self, record: CostRecord) -> Result<()> {
        let body = serde_json::to_value(&record)?;
        self.shared.forwarded.fetch_add(1, Ordering::Relaxed);
        self.shared
            .http
            .post_json(COST_PATH, &body, COST_TIMEOUT)
            .map(|_| ())
    }

    /// Queues one model call's token usage on the background worker.
    pub fn track_cost_queued(&self, record: CostRecord) {
        if let Ok(body) = serde_json::to_value(&record) {
            self.enqueue(COST_PATH, body, COST_TIMEOUT, None);
        }
    }
}

fn audit_wire(body: &AuditBody) -> Value {
    let mut wire = serde_json::to_value(body).unwrap_or_else(|_| Value::Object(Default::default()));
    wire["is_essential"] = Value::Bool(false);
    wire["runtime_kind"] = Value::from(RUNTIME_KIND);
    wire
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Instant;

    /// One request the test responder saw: request line, raw headers, body.
    struct Seen {
        line: String,
        headers: String,
        body: String,
    }

    /// A tiny in-process HTTP responder. `route` maps a request line to a
    /// status and body. Every request is also sent on the returned channel.
    fn responder(
        route: impl Fn(&str) -> (u16, String) + Send + 'static,
    ) -> (u16, mpsc::Receiver<Seen>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut headers = String::new();
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    headers.push_str(&h);
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let (status, payload) = route(line.trim());
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nLocation: /elsewhere\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = tx.send(Seen {
                    line: line.trim().to_string(),
                    headers,
                    body: String::from_utf8_lossy(&body).to_string(),
                });
            }
        });
        (port, rx)
    }

    /// A listener that accepts connections, never answers, and reports
    /// each accepted connection on the returned channel.
    fn holding_listener() -> (u16, mpsc::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
                if tx.send(()).is_err() {
                    break;
                }
            }
        });
        (port, rx)
    }

    /// A listener that accepts connections and never answers.
    fn silent_listener() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        port
    }

    fn row(tool: &str, effect: &str, session: Option<&str>) -> Override {
        Override {
            tool_id: tool.to_string(),
            effect: effect.to_string(),
            reason: Some(format!("{tool}:{effect}")),
            source: None,
            session_id: session.map(str::to_string),
            requestable: None,
        }
    }

    fn cfg(port: Option<u16>) -> AppConfig {
        AppConfig {
            host: "127.0.0.1".to_string(),
            port,
        }
    }

    const OVERRIDES: &str = r#"{"synced":[
        {"tool_id":"Bash","effect":"deny","reason":"no shell","source":"user"},
        {"tool_id":"read","effect":"allow","requestable":true}
    ],"total":2}"#;

    #[test]
    fn decide_is_case_insensitive() {
        let rows = vec![row("Bash", "deny", None)];
        let d = decide(&rows, "bash", "s1").expect("decision");
        assert_eq!(d.verdict, VerdictKind::Deny);
        assert_eq!(d.reason.as_deref(), Some("Bash:deny"));
    }

    #[test]
    fn decide_global_star_ranks_last() {
        let rows = vec![row("*", "allow", None), row("bash", "deny", None)];
        let d = decide(&rows, "bash", "s1").expect("decision");
        assert_eq!(d.verdict, VerdictKind::Deny);
        assert_eq!(
            decide(&rows, "read", "s1").map(|d| d.verdict),
            Some(VerdictKind::Allow)
        );
    }

    #[test]
    fn decide_per_run_star_ranks_first_for_its_session() {
        let rows = vec![row("*", "deny", Some("s1")), row("bash", "allow", None)];
        assert_eq!(
            decide(&rows, "bash", "s1").map(|d| d.verdict),
            Some(VerdictKind::Deny)
        );
        assert_eq!(
            decide(&rows, "bash", "s2").map(|d| d.verdict),
            Some(VerdictKind::Allow)
        );
    }

    #[test]
    fn decide_strictest_wins_within_a_tier() {
        let rows = vec![
            row("bash", "allow", None),
            row("bash", "prompt", None),
            row("BASH", "deny", None),
        ];
        assert_eq!(
            decide(&rows, "bash", "s1").map(|d| d.verdict),
            Some(VerdictKind::Deny)
        );
        let rows = vec![row("bash", "allow", None), row("bash", "prompt", None)];
        assert_eq!(
            decide(&rows, "bash", "s1").map(|d| d.verdict),
            Some(VerdictKind::Ask)
        );
    }

    #[test]
    fn loopback_host_rejects_non_loopback() {
        for bad in ["evil.example", "10.0.0.5", "0.0.0.0"] {
            let (ip, warning) = loopback_host(bad);
            assert_eq!(ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
            assert!(warning.is_some(), "{bad}");
        }
        assert_eq!(loopback_host("::1").0, "::1".parse::<IpAddr>().expect("ip"));
        assert_eq!(loopback_host("127.0.0.1").1, None);
        assert_eq!(
            loopback_host("LocalHost"),
            (IpAddr::V4(Ipv4Addr::LOCALHOST), None)
        );
    }

    #[test]
    fn discover_forces_loopback_for_remote_hosts() {
        let (port, _rx) = responder(|_| (200, "{}".to_string()));
        for host in ["evil.example", "10.0.0.5"] {
            let cfg = AppConfig {
                host: host.to_string(),
                port: Some(port),
            };
            let conn = AppClient::discover_with(&cfg, None, None);
            let client = conn.client().expect("connected");
            assert_eq!(client.base_url(), format!("http://127.0.0.1:{port}"));
            assert!(conn.warning().is_some_and(|w| w.contains("loopback")));
        }
    }

    #[test]
    fn with_api_key_forces_loopback() {
        let c = AppClient::with_api_key("http://10.0.0.5:9000/x", None);
        assert_eq!(c.base_url(), "http://127.0.0.1:9000");
        assert!(c.warning().is_some());
        let c = AppClient::with_api_key("http://localhost:9000", None);
        assert_eq!(c.base_url(), "http://127.0.0.1:9000");
        assert_eq!(c.warning(), None);
        let c = AppClient::with_api_key("http://[::1]:9000", None);
        assert_eq!(c.base_url(), "http://[::1]:9000");
        assert_eq!(c.warning(), None);
        let c = AppClient::with_api_key("ftp://example.com", None);
        assert_eq!(c.base_url(), format!("http://127.0.0.1:{DEFAULT_PORT}"));
        assert!(c.warning().is_some());
    }

    #[test]
    fn overrides_cache_is_capped() {
        let (port, _rx) = responder(|_| (200, OVERRIDES.to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        for i in 0..(OVERRIDES_CACHE_MAX + 8) {
            assert!(client.verdict("bash", &format!("s{i}")).is_some());
        }
        assert!(lock(&client.shared.overrides_cache).len() <= OVERRIDES_CACHE_MAX);
    }

    #[test]
    fn from_url_accepts_only_loopback() {
        let c = AppClient::from_url("http://127.0.0.1:8741/", None).expect("client");
        assert_eq!(c.base_url(), "http://127.0.0.1:8741");
        assert!(AppClient::from_url("http://10.0.0.5:8741", None).is_none());
        assert!(AppClient::from_url("https://127.0.0.1:8741", None).is_none());
        let local = AppClient::from_url("http://localhost:8741", None).expect("localhost");
        assert_eq!(local.base_url(), "http://127.0.0.1:8741");
        assert!(AppClient::from_url("http://127.0.0.1", None).is_none());
        assert!(AppClient::from_url("garbage", None).is_none());
    }

    #[test]
    fn redirects_are_not_followed() {
        let (port, rx) = responder(|_| (302, "{}".to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        match client.synced_overrides("s") {
            Err(Error::Config(msg)) => {
                assert_eq!(
                    msg,
                    "app returned 302 for /api/tool-permissions/synced-overrides"
                )
            }
            other => panic!("expected a config error, got {other:?}"),
        }
        assert_eq!(client.verdict("bash", "s"), None);
        assert!(!client.health());
        // One request per call above, none of them followed to /elsewhere.
        let seen: Vec<Seen> =
            std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(300)).ok()).collect();
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|s| !s.line.contains("/elsewhere")));
    }

    #[test]
    fn verdict_uses_the_overrides_cache() {
        let (port, rx) = responder(|_| (200, OVERRIDES.to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        assert!(client.verdict("bash", "s1").is_some());
        assert!(client.verdict("read", "s1").is_some());
        rx.recv_timeout(Duration::from_millis(500))
            .expect("first fetch");
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        // A different session is fetched afresh.
        assert!(client.verdict("bash", "s2").is_some());
        rx.recv_timeout(Duration::from_millis(500))
            .expect("second fetch");
    }

    #[test]
    fn overrides_total_parses() {
        let parsed: OverridesResponse = serde_json::from_str(OVERRIDES).expect("json");
        assert_eq!((parsed.total, parsed.synced.len()), (2, 2));
        let bare: OverridesResponse = serde_json::from_str(r#"{"synced":[]}"#).expect("json");
        assert_eq!(bare.total, 0);
    }

    #[test]
    fn posts_are_fifo_and_flush_drains() {
        let (port, rx) = responder(|_| (200, "{}".to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        client.session_open("s1");
        for i in 0..5 {
            client.record_call_audit(AuditBody::new(
                format!("t{i}"),
                "f",
                AuditAction::Allow,
                "s1",
            ));
        }
        assert!(client.flush(Duration::from_secs(3)));
        let ids: Vec<String> = (0..6)
            .map(|_| {
                let seen = rx.recv_timeout(Duration::from_secs(1)).expect("post");
                let v: Value = serde_json::from_str(&seen.body).expect("json");
                v["tool_id"].as_str().unwrap_or_default().to_string()
            })
            .collect();
        assert_eq!(ids, ["__session_start__", "t0", "t1", "t2", "t3", "t4"]);
        assert_eq!(client.dropped_posts(), 0);
    }

    #[test]
    fn flush_times_out_and_full_queue_drops() {
        // The worker is held still for the whole test: its first post goes
        // to a listener that accepts and never answers, with connect and
        // post timeouts far longer than the test, so nothing it does can
        // free a slot while the checks below run.
        let (port, accepted) = holding_listener();
        let hold = Duration::from_secs(60);
        let client =
            AppClient::with_timeouts_for_tests(&format!("http://127.0.0.1:{port}"), hold, hold);
        for _ in 0..(POST_QUEUE_CAPACITY + 20) {
            client.record_call_audit(AuditBody::new("t", "f", AuditAction::Allow, "s"));
        }
        assert!(client.dropped_posts() > 0);
        // The worker has taken its one job once its connection arrives;
        // from here on it is inside that post until the end of the test.
        accepted
            .recv_timeout(Duration::from_secs(10))
            .expect("the worker connected");
        // The job it took may have left one free slot: fill it, so the
        // queue is full and stays full.
        let before = client.dropped_posts();
        client.record_call_audit(AuditBody::new("t", "f", AuditAction::Allow, "s"));
        client.record_call_audit(AuditBody::new("t", "f", AuditAction::Allow, "s"));
        assert!(client.dropped_posts() > before, "queue is full");
        let before = client.dropped_posts();
        client.record_call_audit(AuditBody::new("t", "f", AuditAction::Allow, "s"));
        assert_eq!(client.dropped_posts(), before + 1, "queue stays full");
        // The sentinel waits for room (up to 200 ms) before it is dropped.
        let before = client.dropped_posts();
        let started = Instant::now();
        client.session_open("s");
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert_eq!(client.dropped_posts(), before + 1);
        // Flush gives up at its deadline instead of waiting for the backlog
        // (hundreds of posts, a held worker) to drain.
        let started = Instant::now();
        assert!(!client.flush(Duration::from_millis(150)));
        assert!(started.elapsed() < Duration::from_secs(5));
        // Dropping with posts still queued must not panic.
        drop(client);
    }

    #[test]
    fn flush_without_posts_is_immediate() {
        let client = AppClient::with_api_key("http://127.0.0.1:9", None);
        assert!(client.flush(Duration::from_millis(10)));
    }

    #[test]
    fn decide_applies_session_rows_only_to_their_session() {
        let rows = vec![row("bash", "deny", None), row("bash", "allow", Some("s1"))];
        assert_eq!(
            decide(&rows, "bash", "s1").map(|d| d.verdict),
            Some(VerdictKind::Allow)
        );
        assert_eq!(
            decide(&rows, "bash", "s2").map(|d| d.verdict),
            Some(VerdictKind::Deny)
        );
    }

    #[test]
    fn decide_maps_prompt_to_ask() {
        let rows = vec![row("edit", "prompt", None)];
        assert_eq!(
            decide(&rows, "edit", "s1").map(|d| d.verdict),
            Some(VerdictKind::Ask)
        );
    }

    #[test]
    fn decide_without_rows_is_none() {
        assert_eq!(decide(&[], "bash", "s1"), None);
        let rows = vec![row("read", "allow", None)];
        assert_eq!(decide(&rows, "bash", "s1"), None);
    }

    #[test]
    fn resolve_port_prefers_config_then_runtime_then_default() {
        let rt = r#"{"web_port": 9001, "proxy_port": 9002}"#;
        assert_eq!(resolve_port(&cfg(Some(7000)), Some(rt)), 7000);
        assert_eq!(resolve_port(&cfg(None), Some(rt)), 9001);
        assert_eq!(resolve_port(&cfg(None), Some("not json")), DEFAULT_PORT);
        assert_eq!(
            resolve_port(&cfg(None), Some(r#"{"web_port":70000}"#)),
            DEFAULT_PORT
        );
        assert_eq!(resolve_port(&cfg(None), None), DEFAULT_PORT);
    }

    #[test]
    fn discover_connects_when_health_answers() {
        let (port, _rx) = responder(|_| (200, r#"{"status":"healthy"}"#.to_string()));
        match AppClient::discover_with(&cfg(Some(port)), None, None) {
            Connection::Connected(c) => {
                assert_eq!(c.base_url(), format!("http://127.0.0.1:{port}"));
            }
            Connection::NotConnected => panic!("expected a connection"),
        }
    }

    #[test]
    fn discover_is_not_connected_when_health_fails() {
        let (port, _rx) = responder(|_| (503, "{}".to_string()));
        assert!(!AppClient::discover_with(&cfg(Some(port)), None, None).is_connected());
        // Nothing listening at all.
        let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("addr").port();
        drop(closed);
        assert!(!AppClient::discover_with(&cfg(Some(port)), None, None).is_connected());
    }

    #[test]
    fn the_health_request_carries_no_authorization_header() {
        let (port, rx) = responder(|_| (200, "{}".to_string()));
        let client = AppClient::with_api_key(
            format!("http://127.0.0.1:{port}"),
            Some("secret-key".to_string()),
        );
        assert!(client.health());
        let seen = rx.recv().expect("request");
        assert!(seen.line.starts_with("GET /health "));
        assert!(
            !seen.headers.to_ascii_lowercase().contains("authorization"),
            "{}",
            seen.headers
        );
        assert!(!seen.headers.contains("secret-key"));
    }

    #[cfg(unix)]
    #[test]
    fn a_world_writable_runtime_file_is_ignored() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("govrun-rt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("runtime.json");
        assert_eq!(runtime_file_state_at(&file), RuntimeFile::Missing);
        std::fs::write(&file, "{}").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(runtime_file_state_at(&file), RuntimeFile::Trusted);
        for mode in [0o666, 0o620, 0o602] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(
                runtime_file_state_at(&file),
                RuntimeFile::Untrusted,
                "{mode:o}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn synced_overrides_parse_and_verdict() {
        let (port, rx) = responder(|_| (200, OVERRIDES.to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let rows = client.synced_overrides("sess-1").expect("overrides");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].source.as_deref(), Some("user"));
        assert_eq!(rows[1].requestable, Some(true));
        let seen = rx.recv().expect("request");
        assert!(seen.line.starts_with(
            "GET /api/tool-permissions/synced-overrides?runtime=govrun&session_id=sess-1 "
        ));
        assert!(!seen.headers.to_ascii_lowercase().contains("authorization"));

        let d = client.verdict("BASH", "sess-1").expect("verdict");
        assert_eq!(d.verdict, VerdictKind::Deny);
        assert_eq!(d.reason.as_deref(), Some("no shell"));
        assert_eq!(client.verdict("write", "sess-1"), None);
    }

    #[test]
    fn bearer_header_is_sent_when_a_key_is_set() {
        let (port, rx) = responder(|_| (200, OVERRIDES.to_string()));
        let client =
            AppClient::with_api_key(format!("http://127.0.0.1:{port}"), Some("k-123".into()));
        client.synced_overrides("s").expect("overrides");
        let seen = rx.recv().expect("request");
        assert!(seen.headers.contains("Bearer k-123"), "{}", seen.headers);
    }

    #[test]
    fn verdict_fails_open_on_timeout() {
        let port = silent_listener();
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let started = Instant::now();
        assert_eq!(client.verdict("bash", "s"), None);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn verdict_fails_open_on_bad_json() {
        let (port, _rx) = responder(|_| (200, "not json".to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        assert!(matches!(
            client.synced_overrides("s"),
            Err(Error::Config(_))
        ));
        assert_eq!(client.verdict("bash", "s"), None);
    }

    #[test]
    fn call_audit_posts_the_wire_body() {
        let (port, rx) = responder(|_| (200, "{}".to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let mut body = AuditBody::new("bash", "bash", VerdictKind::Deny.into(), "s1");
        body.reason = Some("no shell".into());
        client.record_call_audit(body);
        let seen = rx.recv_timeout(Duration::from_secs(3)).expect("request");
        assert!(
            seen.line
                .starts_with("POST /api/tool-permissions/call-audit ")
        );
        let v: Value = serde_json::from_str(&seen.body).expect("json");
        assert_eq!(v["action"], "block");
        assert_eq!(v["runtime_kind"], "govrun");
        assert_eq!(v["is_essential"], false);
        assert_eq!(v["reason"], "no shell");
        assert!(v.get("risk").is_none());
    }

    #[test]
    fn session_open_sends_the_sentinel() {
        let (port, rx) = responder(|_| (200, "{}".to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        client.session_open("s9");
        let seen = rx.recv_timeout(Duration::from_secs(3)).expect("request");
        let v: Value = serde_json::from_str(&seen.body).expect("json");
        assert_eq!(v["tool_id"], "__session_start__");
        assert_eq!(v["function_name"], "session_start");
        assert_eq!(v["action"], "allow");
        assert_eq!(v["session_id"], "s9");
    }

    #[test]
    fn session_close_and_turn_end_post_their_marker_rows() {
        let (port, rx) = responder(|_| (200, "{}".to_string()));
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        client.turn_end("s9");
        client.session_close("s9");
        let mut rows = Vec::new();
        for _ in 0..2 {
            let seen = rx.recv_timeout(Duration::from_secs(3)).expect("request");
            rows.push(serde_json::from_str::<Value>(&seen.body).expect("json"));
        }
        assert_eq!(rows[0]["tool_id"], "__turn_end__");
        assert_eq!(rows[0]["function_name"], "turn_end");
        assert_eq!(rows[1]["tool_id"], "__session_end__");
        assert_eq!(rows[1]["function_name"], "session_end");
        assert_eq!(rows[1]["session_id"], "s9");
    }

    #[test]
    fn egress_jit_and_cost_round_trip() {
        let (port, rx) = responder(|line| {
            if line.contains("/api/egress/evaluate") {
                (
                    200,
                    r#"{"action":"block","verdicts":[{"action":"block","reason":"secret","remediation":"redact"}]}"#
                        .to_string(),
                )
            } else {
                (200, r#"{"ok":true}"#.to_string())
            }
        });
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let input = serde_json::json!({"command": "curl example.com"});
        let v = client
            .evaluate_egress("bash", &input, "s1")
            .expect("egress");
        assert!(v.is_block());
        assert_eq!(v.verdicts[0].remediation.as_deref(), Some("redact"));
        let seen = rx.recv().expect("egress request");
        let body: Value = serde_json::from_str(&seen.body).expect("json");
        assert_eq!(body["tool_input"]["command"], "curl example.com");
        assert_eq!(body["runtime_kind"], "govrun");

        client
            .request_jit(JitRequest {
                tool_id: "bash".into(),
                function_name: None,
                session_id: "s1".into(),
                justification: Some("run tests".into()),
            })
            .expect("jit");
        let seen = rx.recv().expect("jit request");
        assert!(seen.line.starts_with("POST /api/jit/requests "));
        let body: Value = serde_json::from_str(&seen.body).expect("json");
        assert_eq!(body["runtime_kind"], "govrun");
        assert!(body.get("function_name").is_none());

        client
            .track_cost(CostRecord {
                agent_id: "t1".into(),
                provider: "anthropic".into(),
                model_id: "m".into(),
                input_tokens: 10,
                output_tokens: 5,
                input_cached_tokens: 0,
                ..Default::default()
            })
            .expect("cost");
        let seen = rx.recv().expect("cost request");
        assert!(seen.line.starts_with("POST /api/costs/track "));
    }

    #[test]
    fn a_cost_record_body_carries_the_cache_and_ids_and_an_old_one_is_unchanged() {
        let full = CostRecord {
            agent_id: "govrun".into(),
            provider: "bedrock".into(),
            model_id: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
            input_tokens: 100,
            output_tokens: 40,
            input_cached_tokens: 3000,
            input_cache_write_tokens: 500,
            input_includes_cached: Some(false),
            session_id: Some("t1".into()),
            request_id: Some("e1".into()),
        };
        assert_eq!(
            serde_json::to_string(&full).unwrap(),
            r#"{"agent_id":"govrun","provider":"bedrock","model_id":"us.anthropic.claude-haiku-4-5-20251001-v1:0","input_tokens":100,"output_tokens":40,"input_cached_tokens":3000,"input_cache_write_tokens":500,"input_includes_cached":false,"session_id":"t1","request_id":"e1"}"#
        );
        let old = CostRecord {
            agent_id: "a".into(),
            provider: "anthropic".into(),
            model_id: "m".into(),
            input_tokens: 1,
            output_tokens: 2,
            input_cached_tokens: 0,
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&old).unwrap(),
            r#"{"agent_id":"a","provider":"anthropic","model_id":"m","input_tokens":1,"output_tokens":2,"input_cached_tokens":0}"#
        );
        assert_eq!(app_provider("Bedrock"), "bedrock");
        assert_eq!(app_provider("google"), "gemini");
        assert_eq!(app_provider("xai"), "grok");
        assert_eq!(app_provider("openai"), "openai");
    }

    /// Runs against a real local app on the default port. Ignored by
    /// default: `cargo test -p govrun-app -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_app_synced_overrides() {
        match AppClient::discover(&AppConfig::default()) {
            Connection::Connected(c) => {
                println!("connected: {}", c.base_url());
                println!("overrides: {:?}", c.synced_overrides("govrun-live-probe"));
                println!(
                    "verdict(bash): {:?}",
                    c.verdict("bash", "govrun-live-probe")
                );
            }
            Connection::NotConnected => println!("not connected: detection off"),
        }
    }

    #[test]
    fn an_explicit_app_url_is_the_only_address_tried() {
        use std::time::Duration;
        assert!(AppClient::discover_url(None).is_none());
        assert!(AppClient::discover_url(Some("  ")).is_none());
        // A healthy app answers on the configured port, so falling back
        // to it would both connect and show up as a request here.
        let (port, configured) = responder(|_| (200, r#"{"status":"healthy"}"#.to_string()));
        let conf = cfg(Some(port));
        // Control: without the URL, discovery reaches the configured port.
        match AppClient::discover_from(&conf, None) {
            Connection::Connected(c) => {
                assert_eq!(c.base_url(), format!("http://127.0.0.1:{port}"));
            }
            Connection::NotConnected => panic!("the control never reached the configured port"),
        }
        let seen = configured
            .recv_timeout(Duration::from_secs(5))
            .expect("control request");
        assert!(seen.line.starts_with("GET /health "));
        // The URL points at a closed port: not connected, and the healthy
        // configured port is never tried in its place.
        assert!(!AppClient::discover_from(&conf, Some("http://127.0.0.1:9")).is_connected());
        // A non-loopback URL is refused outright, again without fallback.
        assert!(!AppClient::discover_from(&conf, Some("http://example.com:8741")).is_connected());
        assert!(
            configured.try_recv().is_err(),
            "the configured port was probed despite GOVRUN_APP_URL"
        );
        // The URL's own address is the one connected to.
        let (explicit, _rx) = responder(|_| (200, r#"{"status":"healthy"}"#.to_string()));
        let url = format!("http://127.0.0.1:{explicit}");
        match AppClient::discover_from(&conf, Some(&url)) {
            Connection::Connected(c) => assert_eq!(c.base_url(), url),
            Connection::NotConnected => panic!("the explicit URL was not used"),
        }
        assert!(configured.try_recv().is_err());
    }
}
