//! Sends each finished tool call to the SecureVector app's tool-call audit
//! (`POST /api/tool-permissions/call-audit`, `runtime_kind` "govrun"), the
//! way the guard plugins do. It wraps the local audit sink: the local row
//! is written first and always; the app post is queued on the client's
//! background worker (short timeout, bounded queue), so a slow, hung or
//! absent app never holds up a turn. The command or path summary is run
//! through the secrets redactor and capped before it leaves the process.
//! Model and decision calls go to the app's cost tracking
//! (`POST /api/costs/track`) the same way.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use govrun_app::{AppLink, AuditAction, AuditBody};
use govrun_audit::AuditHealth;
use govrun_core::{Event, EventKind, VerdictKind};
use govrun_govern::AuditSink;

/// Longest `args_preview` sent to the app, in characters.
pub const ARGS_PREVIEW_MAX: usize = 200;

/// `None` once the call's row went out at its refusal.
type Pending = HashMap<String, Option<(VerdictKind, Option<String>)>>;

pub struct AppAuditSink {
    inner: Arc<dyn AuditSink>,
    link: AppLink,
    /// The verdict of a call that was decided but has not finished yet.
    pending: Mutex<Pending>,
}

impl AppAuditSink {
    pub fn new(inner: Arc<dyn AuditSink>, link: AppLink) -> AppAuditSink {
        AppAuditSink {
            inner,
            link,
            pending: Mutex::new(HashMap::new()),
        }
    }

    fn forward(&self, event: &Event) {
        let Some(client) = self.link.client() else {
            return;
        };
        let session = event.task_id.to_string();
        match &event.kind {
            EventKind::TaskStarted { .. } => client.session_open(&session),
            EventKind::TaskFinished { .. } => client.session_close(&session),
            // Each model or decision call is one record on the app's
            // Cost & Tokens page, the same body the observer sends.
            EventKind::ModelCall { .. } => {
                if let Some(record) = govrun_observer::model_cost_record(event) {
                    client.track_cost_queued(record);
                }
            }
            EventKind::Decision { .. } => {
                if let Some(record) = govrun_observer::decision_cost_record(event) {
                    client.track_cost_queued(record);
                }
            }
            // A refused call never finishes, so its row goes out now.
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Deny,
                rule,
                reason,
            } => {
                lock(&self.pending).insert(tool.clone(), None);
                let mut body = AuditBody::new(tool, tool, AuditAction::Block, session);
                body.reason = rule.clone().or_else(|| reason.clone());
                client.record_call_audit(body);
            }
            EventKind::Verdict {
                tool,
                verdict,
                rule,
                reason,
            } => {
                lock(&self.pending).insert(
                    tool.clone(),
                    Some((*verdict, rule.clone().or_else(|| reason.clone()))),
                );
            }
            // The finished call: one row with the decision that let it run.
            EventKind::ToolCall {
                tool,
                command,
                paths,
                ..
            } => {
                let (verdict, reason) = match lock(&self.pending).remove(tool) {
                    Some(Some(v)) => v,
                    // Already posted when it was refused (or only seen
                    // running under observe mode).
                    Some(None) => return,
                    None => (VerdictKind::Allow, None),
                };
                let mut body = AuditBody::new(tool, tool, verdict.into(), session);
                body.reason = reason;
                body.request_id = Some(event.id.to_string());
                body.args_preview = command
                    .as_deref()
                    .or(paths.first().map(String::as_str))
                    .map(|s| truncate(&govrun_observer::redact(s), ARGS_PREVIEW_MAX));
                client.record_call_audit(body);
            }
            _ => {}
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

impl AuditSink for AppAuditSink {
    fn append(&self, event: &Event) -> std::io::Result<()> {
        let r = self.inner.append(event);
        self.forward(event);
        r
    }

    fn health(&self) -> Option<Arc<AuditHealth>> {
        self.inner.health()
    }

    fn location(&self) -> Option<PathBuf> {
        self.inner.location()
    }
}
