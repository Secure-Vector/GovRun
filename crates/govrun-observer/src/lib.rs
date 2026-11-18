//! The event observer: every event an agent produces goes through here.
//!
//! Each event is stamped, appended to the local audit log (always),
//! forwarded to the SecureVector app when it is running, and broadcast to
//! in-process subscribers such as the TUI.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use govrun_app::{AppLink, AuditAction, AuditBody, Connection, CostRecord};
use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind, VerdictKind};
use regex::Regex;
use uuid::Uuid;

/// Longest `args_preview` sent to the app, in characters.
pub const ARGS_PREVIEW_MAX: usize = 200;

/// Per-subscriber buffer; events beyond it are dropped and counted.
pub const SUBSCRIBER_CAPACITY: usize = 1024;

struct Inner {
    task_id: Uuid,
    audit: LocalAudit,
    link: AppLink,
    subscribers: Mutex<Vec<SyncSender<Event>>>,
    dropped_events: AtomicU64,
    last_audit_error: Mutex<Option<String>>,
}

/// Records and fans out a task's events. Cheap to clone.
#[derive(Clone)]
pub struct Observer {
    inner: Arc<Inner>,
}

impl Observer {
    pub fn new(task_id: Uuid, audit: LocalAudit, connection: Connection) -> Observer {
        Observer::with_link(task_id, audit, AppLink::fixed(connection))
    }

    /// An observer that follows `link`: events are forwarded to the app
    /// from the moment it answers, and stop when it is lost.
    pub fn with_link(task_id: Uuid, audit: LocalAudit, link: AppLink) -> Observer {
        Observer {
            inner: Arc::new(Inner {
                task_id,
                audit,
                link,
                subscribers: Mutex::new(Vec::new()),
                dropped_events: AtomicU64::new(0),
                last_audit_error: Mutex::new(None),
            }),
        }
    }

    pub fn task_id(&self) -> Uuid {
        self.inner.task_id
    }

    /// True when a running SecureVector app is attached.
    pub fn connected(&self) -> bool {
        self.inner.link.is_connected()
    }

    /// The most recent local audit write failure, if any. Audit failures
    /// never stop the task; they are kept here for the status line.
    pub fn last_audit_error(&self) -> Option<String> {
        lock(&self.inner.last_audit_error).clone()
    }

    /// Stamps, records, forwards and broadcasts one event.
    pub fn emit(&self, kind: EventKind) -> Event {
        let event = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: self.inner.task_id,
            at: Utc::now(),
            kind,
        };
        if let Err(e) = self.inner.audit.append(&event) {
            *lock(&self.inner.last_audit_error) = Some(e.to_string());
        }
        self.forward(&event);
        lock(&self.inner.subscribers).retain(|tx| match tx.try_send(event.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.inner.dropped_events.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        });
        event
    }

    /// Records the single `TaskFinished` for a launched harness that exited
    /// with `exit_code`, then waits up to `deadline` for queued app posts.
    /// Shared by the plain launcher and the governed view so both record a
    /// task's end the same way.
    pub fn finish(&self, exit_code: i32, deadline: Duration) -> Event {
        self.finish_with(
            exit_code,
            govrun_core::FinishReason::from_exit_code(Some(exit_code)),
            deadline,
            None,
        )
    }

    /// [`finish`](Observer::finish) with the reason named by the caller
    /// and, for a failure, its `error` (the first line, redacted and cut to
    /// 80 columns by the caller, see `govrun_native::failure_error`)
    /// (the view knows that a harness which exited 130 took the user's
    /// Ctrl-C twice: `stopped_by_you`, not `interrupted`). The row's
    /// `cost_usd` is the task's spend: the sum of the `model_call` rows
    /// recorded so far, so `govrun agents`, the exit line and the audit
    /// agree.
    pub fn finish_with(
        &self,
        exit_code: i32,
        reason: govrun_core::FinishReason,
        deadline: Duration,
        error: Option<String>,
    ) -> Event {
        let cost_usd = self
            .inner
            .audit
            .read_task(self.task_id())
            .map(|events| model_call_spend(&events))
            .unwrap_or(0.0);
        let event = self.emit(EventKind::TaskFinished {
            cost_usd,
            files_changed: 0,
            flags: 0,
            exit_code: Some(exit_code),
            reason: Some(reason),
            error,
        });
        self.flush(deadline);
        event
    }

    /// Events not delivered to a subscriber because its buffer was full.
    pub fn dropped_events(&self) -> u64 {
        self.inner.dropped_events.load(Ordering::Relaxed)
    }

    /// Waits up to `deadline` for queued app posts to be sent. Returns true
    /// when nothing is left (always true standalone). Short-lived relay
    /// processes call this before exiting.
    pub fn flush(&self, deadline: Duration) -> bool {
        self.inner.link.client().is_none_or(|c| c.flush(deadline))
    }

    /// A new receiver that gets every event emitted from now on, buffered
    /// up to [`SUBSCRIBER_CAPACITY`] events.
    pub fn subscribe(&self) -> Receiver<Event> {
        let (tx, rx) = mpsc::sync_channel(SUBSCRIBER_CAPACITY);
        lock(&self.inner.subscribers).push(tx);
        rx
    }

    /// The app's tool-permission verdict for this call. Standalone (no
    /// app) there is no verdict and the harness defaults apply.
    pub fn verdict(
        &self,
        tool: &str,
        tool_input: &serde_json::Value,
        session_id: &str,
    ) -> Option<(VerdictKind, Option<String>)> {
        // `tool_input` is reserved for egress evaluation, which the
        // integration step wires in; permission rows are keyed by tool only.
        let _ = tool_input;
        let client = self.inner.link.client()?;
        client
            .verdict(tool, session_id)
            .map(|d| (d.verdict, d.reason))
    }

    /// [`Observer::verdict`], telling a fetch failure apart from no rule.
    pub fn verdict_outcome(&self, tool: &str, session_id: &str) -> govrun_core::VerdictOutcome {
        let Some(client) = self.inner.link.client() else {
            return govrun_core::VerdictOutcome::NoRule;
        };
        match client.verdict_checked(tool, session_id) {
            Ok(Some(d)) => govrun_core::VerdictOutcome::Decided(d.verdict, d.reason),
            Ok(None) => govrun_core::VerdictOutcome::NoRule,
            Err(e) => govrun_core::VerdictOutcome::Unavailable(e),
        }
    }

    /// Sends the app-side mapping of an event. `SubagentSpawned`,
    /// `ChangeSet`, `NetworkDestination`, `Flag` and `TaskFinished` stay in
    /// the local audit only for now: their app-side event types land with
    /// the app registration task.
    fn forward(&self, event: &Event) {
        let Some(client) = self.inner.link.client() else {
            return;
        };
        let session_id = event.task_id.to_string();
        match &event.kind {
            EventKind::TaskStarted { .. } => client.session_open(&session_id),
            EventKind::ToolCall {
                tool,
                command,
                paths,
                ..
            } => {
                let mut body = AuditBody::new(tool, tool, AuditAction::Allow, session_id);
                body.args_preview = command
                    .as_deref()
                    .or(paths.first().map(String::as_str))
                    .map(|s| truncate_chars(&redact(s), ARGS_PREVIEW_MAX));
                client.record_call_audit(body);
            }
            EventKind::Verdict {
                tool,
                verdict,
                rule,
                ..
            } => {
                let mut body = AuditBody::new(tool, tool, (*verdict).into(), session_id);
                body.reason = rule.clone();
                client.record_call_audit(body);
            }
            EventKind::ModelCall { .. } => {
                if let Some(record) = model_cost_record(event) {
                    client.track_cost_queued(record);
                }
            }
            // A decision call is a cost record like a model call: the
            // seller (`typesafe`, `openai`) is the route's first word.
            EventKind::Decision { .. } => {
                if let Some(record) = decision_cost_record(event) {
                    client.track_cost_queued(record);
                }
            }
            EventKind::SubagentSpawned { .. }
            | EventKind::ToolCallStarted { .. }
            | EventKind::SensorStarted { .. }
            | EventKind::SensorFinished { .. }
            | EventKind::VerdictUnavailable { .. }
            | EventKind::ChangeSet { .. }
            | EventKind::NetworkDestination { .. }
            | EventKind::Flag { .. }
            | EventKind::TaskFinished { .. }
            | EventKind::GuideApplied { .. }
            | EventKind::ToolCallRepair { .. }
            | EventKind::LessonsApplied { .. }
            | EventKind::SensorRan { .. }
            | EventKind::HookRan { .. }
            | EventKind::Ask { .. }
            | EventKind::AskResolved { .. }
            | EventKind::ContextUsage { .. }
            | EventKind::ModelCallStarted { .. }
            | EventKind::UsageMissing { .. }
            | EventKind::DecisionSlot { .. }
            | EventKind::KeyCheck { .. }
            | EventKind::Interrupted { .. }
            | EventKind::Undo { .. }
            | EventKind::Rewind { .. }
            | EventKind::Saved { .. }
            | EventKind::LimitWait { .. }
            | EventKind::Handover { .. }
            | EventKind::AppLink { .. }
            | EventKind::Image { .. }
            | EventKind::Learning { .. }
            | EventKind::Rating { .. }
            | EventKind::Unknown => {}
        }
    }
}

/// Masks secrets in a command or path before it leaves the process. It
/// covers URL credentials, `Authorization` headers, `Bearer` tokens,
/// secret-named flags (`--token x`), `curl -u user:pass`, and secret-named
/// assignments (`SECRET_X=v`, `KEY="a b"`, `KEY='a b'`).
/// The app's cost record for a `Decision` row: the seller (`typesafe`,
/// `openai`) is the route's first word, the model `decision:<id>`, so a
/// decision call is never priced or merged as the LLM that shares its id
/// (`gpt-6-luna`). `None` for any other event.
pub fn decision_cost_record(event: &Event) -> Option<CostRecord> {
    let EventKind::Decision {
        model,
        route,
        input_tokens,
        output_tokens,
        ..
    } = &event.kind
    else {
        return None;
    };
    Some(CostRecord {
        agent_id: COST_AGENT_ID.to_string(),
        provider: route
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string(),
        model_id: format!("decision:{model}"),
        input_tokens: *input_tokens,
        output_tokens: *output_tokens,
        session_id: Some(event.task_id.to_string()),
        request_id: Some(event.id.to_string()),
        ..CostRecord::default()
    })
}

/// The agent every GovRun cost record is filed under in the app: one agent
/// per harness, as the app shows other harnesses (`opencode`); the task is
/// the record's `session_id`.
pub const COST_AGENT_ID: &str = govrun_app::RUNTIME_KIND;

/// The app's cost record for a `ModelCall` row, the same from the native
/// harness and the wrapped-engine observer: agent `govrun`, the app's
/// provider name ([`govrun_app::app_provider`]), session the task id and
/// request id the event id (the app's dedupe key). The row's
/// `input_tokens` counts cache reads and writes; the record sends the
/// uncached part with the cache counts apart and `input_includes_cached`
/// false, the Anthropic API's convention. `None` for any other event.
pub fn model_cost_record(event: &Event) -> Option<CostRecord> {
    let EventKind::ModelCall {
        provider,
        model,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        ..
    } = &event.kind
    else {
        return None;
    };
    Some(CostRecord {
        agent_id: COST_AGENT_ID.to_string(),
        provider: govrun_app::app_provider(provider),
        model_id: model.clone(),
        input_tokens: input_tokens
            .saturating_sub(*cache_read_tokens)
            .saturating_sub(*cache_write_tokens),
        output_tokens: *output_tokens,
        input_cached_tokens: *cache_read_tokens,
        input_cache_write_tokens: *cache_write_tokens,
        input_includes_cached: Some(false),
        session_id: Some(event.task_id.to_string()),
        request_id: Some(event.id.to_string()),
    })
}

/// A task's spend in dollars: the sum of its `model_call` and `decision`
/// rows' `cost_usd` (finite, positive ones), the figure its
/// `task_finished` row carries so the audit, `govrun agents` and the exit
/// line agree.
pub fn model_call_spend(events: &[Event]) -> f64 {
    events
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::ModelCall { cost_usd, .. } | EventKind::Decision { cost_usd, .. }
                if cost_usd.is_finite() && cost_usd > 0.0 =>
            {
                Some(cost_usd)
            }
            _ => None,
        })
        // An empty f64 sum is -0.0; `+ 0.0` writes a plain 0.0.
        .sum::<f64>()
        + 0.0
}

pub fn redact(s: &str) -> String {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            (r"://[^\s/@:]+:[^\s/@]+@", "://<redacted>@"),
            (
                r"(?i)\b(Authorization:\s*[^\s\x22']+)\s+[^\s\x22']+",
                "${1} <redacted>",
            ),
            (r"(?i)\bBearer\s+[^\s\x22']+", "Bearer <redacted>"),
            (
                r"(?i)(--?(?:password|passwd|pwd|token|secret|api[-_]?key))\s+\S+",
                "${1} <redacted>",
            ),
            (r"(^|\s)-u\s+\S+", "${1}-u <redacted>"),
            (
                r#"(?i)((?:secret|token|key|password|passwd|pwd)[A-Za-z0-9_-]*)\s*[=:]\s*(?:"[^"]*"|'[^']*'|\S+)"#,
                "${1}=<redacted>",
            ),
        ]
        .into_iter()
        .map(|(re, with)| (Regex::new(re).expect("valid regex"), with))
        .collect()
    });
    let mut out = s.to_string();
    for (re, with) in rules {
        out = re.replace_all(&out, *with).into_owned();
    }
    out
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_app::AppClient;

    #[test]
    fn a_decision_cost_record_is_never_the_llm_that_shares_its_id() {
        let ev = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::nil(),
            at: chrono::Utc::now(),
            kind: EventKind::Decision {
                model: "gpt-6-luna".into(),
                route: "openai decisions".into(),
                question_ids: vec!["is_ok".into()],
                answers: vec![],
                input_tokens: 100,
                output_tokens: 0,
                cost_usd: 0.00001,
                cost_unknown: false,
                latency_ms: 5,
                purpose: "decision test".into(),
            },
        };
        let r = decision_cost_record(&ev).unwrap();
        assert_eq!(r.model_id, "decision:gpt-6-luna");
        assert_eq!(r.provider, "openai");
        assert_eq!((r.input_tokens, r.output_tokens), (100, 0));
        // And the task's spend counts it.
        assert!((model_call_spend(std::slice::from_ref(&ev)) - 0.00001).abs() < 1e-12);
    }

    #[test]
    fn a_model_call_cost_record_sends_uncached_input_and_the_cache_apart() {
        let ev = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind: EventKind::ModelCall {
                provider: "bedrock".into(),
                model: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
                // 100 uncached + 3000 read + 500 written.
                input_tokens: 3600,
                output_tokens: 40,
                cost_usd: 0.002,
                latency_ms: 9,
                context_files: vec![],
                route: None,
                cache_read_tokens: 3000,
                cache_write_tokens: 500,
            },
        };
        let r = model_cost_record(&ev).unwrap();
        assert_eq!(r.agent_id, "govrun");
        assert_eq!(r.provider, "bedrock");
        assert_eq!(r.model_id, "us.anthropic.claude-haiku-4-5-20251001-v1:0");
        assert_eq!(
            (
                r.input_tokens,
                r.input_cached_tokens,
                r.input_cache_write_tokens
            ),
            (100, 3000, 500)
        );
        assert_eq!(r.output_tokens, 40);
        assert_eq!(r.input_includes_cached, Some(false));
        assert_eq!(r.session_id, Some(ev.task_id.to_string()));
        assert_eq!(r.request_id, Some(ev.id.to_string()));
        let mut google = ev.clone();
        if let EventKind::ModelCall { provider, .. } = &mut google.kind {
            *provider = "google".into();
        }
        assert_eq!(model_cost_record(&google).unwrap().provider, "gemini");
        assert!(decision_cost_record(&ev).is_none());
    }

    #[test]
    fn a_finish_with_no_priced_call_writes_a_plain_zero() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let task_id = Uuid::new_v4();
        assert!(model_call_spend(&[]).is_sign_positive());
        let obs = Observer::new(task_id, audit.clone(), Connection::NotConnected);
        obs.finish(130, Duration::from_millis(10));
        let text = std::fs::read_to_string(audit.task_file(task_id)).unwrap();
        assert!(text.contains("\"cost_usd\":0.0"), "{text}");
        assert!(!text.contains("-0.0"), "{text}");
    }
    use govrun_core::EngineId;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn the_finish_row_carries_the_sum_of_the_model_calls_and_the_named_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let obs = Observer::new(Uuid::new_v4(), audit.clone(), Connection::NotConnected);
        for cost in [0.00042, 0.00074, f64::NAN] {
            obs.emit(EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "p".into(),
                route: None,
                model: "m".into(),
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: cost,
                latency_ms: 1,
                context_files: vec![],
            });
        }
        let finished = obs.finish(0, Duration::from_millis(10));
        let EventKind::TaskFinished {
            cost_usd, reason, ..
        } = finished.kind
        else {
            panic!("{finished:?}");
        };
        assert!((cost_usd - 0.00116).abs() < 1e-9, "{cost_usd}");
        assert_eq!(reason, Some(govrun_core::FinishReason::Completed));
        assert_eq!(govrun_core::money::usd_text_f64(cost_usd), "$0.0012");
        let evs = audit.read_task(obs.task_id()).expect("read");
        assert_eq!(model_call_spend(&evs), cost_usd);
        // The caller names the reason: a harness that took Ctrl-C twice.
        let named = obs.finish_with(
            130,
            govrun_core::FinishReason::StoppedByYou,
            Duration::from_millis(10),
            None,
        );
        assert!(matches!(
            named.kind,
            EventKind::TaskFinished {
                exit_code: Some(130),
                reason: Some(govrun_core::FinishReason::StoppedByYou),
                ..
            }
        ));
    }

    /// A tiny in-process HTTP responder that answers `{}` and sends each
    /// request's line and body on the returned channel.
    fn responder() -> (u16, mpsc::Receiver<(String, String)>) {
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
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                );
                let _ = tx.send((
                    line.trim().to_string(),
                    String::from_utf8_lossy(&body).to_string(),
                ));
            }
        });
        (port, rx)
    }

    fn tool_call(command: &str) -> EventKind {
        EventKind::ToolCall {
            tool: "bash".to_string(),
            command: Some(command.to_string()),
            paths: vec![],
            exit_code: Some(0),
            bytes_returned: 3,
            error: None,
        }
    }

    #[test]
    fn standalone_records_broadcasts_and_has_no_verdict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = LocalAudit::open(dir.path()).expect("audit");
        let task_id = Uuid::new_v4();
        let obs = Observer::new(task_id, audit, Connection::NotConnected);
        let rx_a = obs.subscribe();
        let rx_b = obs.clone().subscribe();

        let emitted = [
            obs.emit(EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "m".to_string(),
                cwd: "/tmp".to_string(),
                pid: None,
                enforced: None,
                rules: None,
                name: None,
                session: None,
                continues: None,
            }),
            obs.emit(tool_call("ls")),
            obs.emit(EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: None,
                reason: None,
                error: None,
            }),
        ];

        let reread = LocalAudit::open(dir.path())
            .expect("audit")
            .read_task(task_id)
            .expect("read");
        assert_eq!(reread.len(), 3);
        for (got, want) in reread.iter().zip(&emitted) {
            assert_eq!(got.id, want.id);
            assert_eq!(got.task_id, task_id);
        }
        let raw =
            std::fs::read_to_string(dir.path().join(format!("{task_id}.jsonl"))).expect("file");
        assert_eq!(raw.lines().count(), 3);

        for rx in [rx_a, rx_b] {
            let got: Vec<Uuid> = rx.try_iter().map(|e| e.id).collect();
            let want: Vec<Uuid> = emitted.iter().map(|e| e.id).collect();
            assert_eq!(got, want);
        }

        assert!(!obs.connected());
        assert_eq!(obs.task_id(), task_id);
        assert_eq!(
            obs.verdict("bash", &serde_json::json!({"command": "ls"}), "s"),
            None
        );
        assert_eq!(obs.last_audit_error(), None);
    }

    #[test]
    fn dropped_subscribers_are_pruned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let obs = Observer::new(
            Uuid::new_v4(),
            LocalAudit::open(dir.path()).expect("audit"),
            Connection::NotConnected,
        );
        drop(obs.subscribe());
        let rx = obs.subscribe();
        obs.emit(tool_call("pwd"));
        assert_eq!(lock(&obs.inner.subscribers).len(), 1);
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn connected_tool_call_posts_a_call_audit() {
        let (port, rx) = responder();
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let dir = tempfile::tempdir().expect("tempdir");
        let task_id = Uuid::new_v4();
        let obs = Observer::new(
            task_id,
            LocalAudit::open(dir.path()).expect("audit"),
            Connection::Connected(client),
        );
        assert!(obs.connected());

        let long = "x".repeat(500);
        obs.emit(tool_call(&long));
        let (line, body) = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("call-audit request");
        assert!(line.starts_with("POST /api/tool-permissions/call-audit "));
        assert!(body.contains(r#""runtime_kind":"govrun""#), "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["action"], "allow");
        assert_eq!(v["function_name"], "bash");
        assert_eq!(v["session_id"], task_id.to_string());
        assert_eq!(
            v["args_preview"].as_str().map(|s| s.chars().count()),
            Some(ARGS_PREVIEW_MAX)
        );
    }

    #[test]
    fn events_are_forwarded_from_the_moment_the_app_is_found() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (port, rx) = responder();
        let found = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&found);
        let link = govrun_app::AppLink::with_parts(
            Connection::NotConnected,
            move || {
                if flag.load(Ordering::Relaxed) {
                    Connection::Connected(AppClient::with_api_key(
                        format!("http://127.0.0.1:{port}"),
                        None,
                    ))
                } else {
                    Connection::NotConnected
                }
            },
            || true,
            Duration::from_millis(20),
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let obs = Observer::with_link(
            Uuid::new_v4(),
            LocalAudit::open(dir.path()).expect("audit"),
            link.clone(),
        );
        // Before the app is found nothing is sent.
        obs.emit(tool_call("pwd"));
        assert!(!obs.connected());
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        found.store(true, Ordering::Relaxed);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !obs.connected() {
            assert!(std::time::Instant::now() < until, "never found");
            std::thread::sleep(Duration::from_millis(10));
        }
        obs.emit(tool_call("ls"));
        // Other requests the client makes once connected (the health
        // check, a probe that sends nothing, the synced overrides) may
        // come first: the
        // call-audit is waited for, with a deadline.
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let (line, _) = rx.recv_timeout(left).expect("call-audit request");
            if line.starts_with("POST /api/tool-permissions/call-audit ") {
                break;
            }
            assert!(
                line.is_empty()
                    || line.starts_with("GET /health ")
                    || line.starts_with("GET /api/")
                    || line.starts_with("POST /api/"),
                "an unexpected request: {line}"
            );
        }
        link.stop();
    }

    #[test]
    fn redacts_secret_assignments_and_bearer_tokens() {
        assert_eq!(
            redact("export AWS_SECRET_ACCESS_KEY=abc123"),
            "export AWS_SECRET_ACCESS_KEY=<redacted>"
        );
        let curl = r#"curl -H "Authorization: Bearer sk-live-1" https://api.example.com"#;
        let out = redact(curl);
        assert!(!out.contains("sk-live-1"), "{out}");
        assert!(out.contains("Bearer <redacted>"), "{out}");
        assert_eq!(
            redact("GITHUB_TOKEN: ghp_x ls"),
            "GITHUB_TOKEN=<redacted> ls"
        );
        assert_eq!(redact("cargo test -p govrun"), "cargo test -p govrun");
    }

    #[test]
    fn redacts_url_credentials() {
        assert_eq!(
            redact("git clone https://bob:hunter2@git.example.com/r.git"),
            "git clone https://<redacted>@git.example.com/r.git"
        );
    }

    #[test]
    fn redacts_secret_flags_with_spaced_values() {
        assert_eq!(
            redact("mysql --password hunter2 -h db"),
            "mysql --password <redacted> -h db"
        );
        assert_eq!(
            redact("tool --api-key abc run"),
            "tool --api-key <redacted> run"
        );
        assert_eq!(redact("gh --token ghp_1"), "gh --token <redacted>");
    }

    #[test]
    fn redacts_curl_user() {
        assert_eq!(
            redact("curl -u admin:s3cret https://x.example"),
            "curl -u <redacted> https://x.example"
        );
    }

    #[test]
    fn redacts_authorization_headers() {
        let out = redact(r#"curl -H "Authorization: Basic dXNlcjpwYXNz" https://x.example"#);
        assert!(!out.contains("dXNlcjpwYXNz"), "{out}");
        assert!(out.contains("Authorization: Basic <redacted>"), "{out}");
        let out = redact("Authorization: token ghp_abc");
        assert_eq!(out, "Authorization: token <redacted>");
    }

    #[test]
    fn redacts_quoted_secret_values() {
        assert_eq!(
            redact(r#"DB_PASSWORD="a b" ./run"#),
            "DB_PASSWORD=<redacted> ./run"
        );
        assert_eq!(
            redact("API_TOKEN='a b' ./run"),
            "API_TOKEN=<redacted> ./run"
        );
    }

    #[test]
    fn full_subscribers_count_drops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let obs = Observer::new(
            Uuid::new_v4(),
            LocalAudit::open(dir.path()).expect("audit"),
            Connection::NotConnected,
        );
        let rx = obs.subscribe();
        for _ in 0..(SUBSCRIBER_CAPACITY + 3) {
            obs.emit(tool_call("true"));
        }
        assert_eq!(obs.dropped_events(), 3);
        assert_eq!(rx.try_iter().count(), SUBSCRIBER_CAPACITY);
        assert!(obs.flush(Duration::from_millis(10)));
    }

    #[test]
    fn connected_emit_then_flush_delivers_in_order() {
        let (port, rx) = responder();
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let dir = tempfile::tempdir().expect("tempdir");
        let obs = Observer::new(
            Uuid::new_v4(),
            LocalAudit::open(dir.path()).expect("audit"),
            Connection::Connected(client),
        );
        obs.emit(EventKind::TaskStarted {
            engine: EngineId::Native,
            model: "m".to_string(),
            cwd: "/tmp".to_string(),
            pid: None,
            enforced: None,
            rules: None,
            name: None,
            session: None,
            continues: None,
        });
        // The secret uses letters outside hex, so the session UUID in the
        // same body can never carry it by chance.
        obs.emit(tool_call("export API_TOKEN=zqsecretwk && ls"));
        assert!(obs.flush(Duration::from_secs(3)));
        let first = rx.recv_timeout(Duration::from_secs(1)).expect("sentinel");
        assert!(first.1.contains("__session_start__"));
        let second = rx.recv_timeout(Duration::from_secs(1)).expect("tool call");
        assert!(second.1.contains("API_TOKEN=<redacted>"), "{}", second.1);
        assert!(!second.1.contains("zqsecretwk"), "{}", second.1);
        let body: serde_json::Value = serde_json::from_str(&second.1).expect("json");
        assert_eq!(
            body["args_preview"], "export API_TOKEN=<redacted> && ls",
            "{}",
            second.1
        );
    }

    #[test]
    fn connected_emit_then_immediate_drop_does_not_panic() {
        let (port, _rx) = responder();
        let client = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
        let dir = tempfile::tempdir().expect("tempdir");
        let obs = Observer::new(
            Uuid::new_v4(),
            LocalAudit::open(dir.path()).expect("audit"),
            Connection::Connected(client),
        );
        obs.emit(tool_call("ls"));
        drop(obs);
    }
}
