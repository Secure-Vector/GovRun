//! `Gate::quiet_read_ok`: whether the harness may read a file for the
//! model with no question (an MCP result's linked file). Every check a
//! real `read` meets says yes, or it is no; nothing is recorded.

use std::sync::Arc;

use govrun_core::VerdictKind;
use govrun_govern::{Gate, GateHooks, Mode, Policy, VecSink};
use govrun_tools::Intent;
use uuid::Uuid;

fn gate(policy: Policy, ws: &std::path::Path) -> (Gate, Arc<VecSink>) {
    let sink = Arc::new(VecSink::default());
    let g = Gate::new(
        policy,
        Mode::Enforce,
        ws,
        Uuid::new_v4(),
        Box::new(sink.clone()),
    );
    (g, sink)
}

fn ws() -> (tempfile::TempDir, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path().canonicalize().unwrap();
    std::fs::write(ws.join("page.yml"), "x").unwrap();
    (d, ws)
}

fn reads(verdict: &str) -> Policy {
    Policy::parse(&format!(
        "[tiers]\nrules = [{{ match = {{ tool = \"read\" }}, verdict = \"{verdict}\" }}]\n"
    ))
    .unwrap()
}

struct DenyAll;
impl GateHooks for DenyAll {
    fn before(&self, _: &Intent) -> Option<govrun_app::Decision> {
        Some(govrun_app::Decision {
            verdict: VerdictKind::Deny,
            reason: Some("no".into()),
        })
    }
}

#[test]
fn a_plain_workspace_file_may_be_read_quietly_and_nothing_is_recorded() {
    let (_d, ws) = ws();
    let (g, sink) = gate(Policy::default(), &ws);
    assert!(g.quiet_read_ok(&ws.join("page.yml")));
    assert!(sink.kinds().is_empty(), "{:?}", sink.kinds());
}

#[test]
fn a_link_to_no_running_app_is_not_an_attached_app() {
    // The session always holds a link (it watches for an app to start);
    // with none answering, the read is decided locally, so it may be
    // read quietly.
    let (_d, ws) = ws();
    let (g, sink) = gate(Policy::default(), &ws);
    let g = g.with_link(govrun_app::AppLink::fixed(
        govrun_app::Connection::NotConnected,
    ));
    assert!(g.quiet_read_ok(&ws.join("page.yml")));
    assert!(sink.kinds().is_empty(), "{:?}", sink.kinds());
}

#[test]
fn every_read_check_that_would_not_allow_says_no() {
    let (_d, ws) = ws();
    let p = ws.join("page.yml");
    for v in ["ask", "deny"] {
        let (g, sink) = gate(reads(v), &ws);
        assert!(!g.quiet_read_ok(&p), "policy {v}");
        assert!(sink.kinds().is_empty());
    }
    // `/permissions read ask`.
    let (g, _) = gate(Policy::default(), &ws);
    g.session_permissions().set("read", Some(VerdictKind::Ask));
    assert!(!g.quiet_read_ok(&p));
    // A before-hook is configured: it is never run quietly, so no.
    let (g, sink) = gate(Policy::default(), &ws);
    let g = g.with_hooks(Box::new(DenyAll));
    assert!(!g.quiet_read_ok(&p));
    assert!(sink.kinds().is_empty());
    // An app is attached (it may deny): no.
    let (g, sink) = gate(Policy::default(), &ws);
    let g = g.with_app(Some(govrun_app::AppClient::new("http://127.0.0.1:9")));
    assert!(!g.quiet_read_ok(&p));
    assert!(sink.kinds().is_empty());
    // A live link to an app that answers: no.
    let (g, _) = gate(Policy::default(), &ws);
    let g = g.with_link(govrun_app::AppLink::fixed(
        govrun_app::Connection::Connected(govrun_app::AppClient::new("http://127.0.0.1:9")),
    ));
    assert!(!g.quiet_read_ok(&p));
    // A credential file: the floor's.
    std::fs::write(ws.join(".env"), "A=1").unwrap();
    let (g, _) = gate(Policy::default(), &ws);
    assert!(!g.quiet_read_ok(&ws.join(".env")));
}
