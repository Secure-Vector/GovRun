//! Work outside a turn: `/learn deep` through the agent (its audit rows
//! reach the gate's sink on success and on a failed call), and the
//! `gc-on-exit` lines at session end.

#![cfg_attr(not(unix), allow(unused_imports, dead_code))]

mod common;

use common::*;
use govrun_core::EventKind;
use govrun_learn::{DEEP_PATH, DEEP_SOURCE, Finding, FindingKind, Proposal, Report, learn_deep};
use govrun_provider::ProviderError;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn report() -> Report {
    Report {
        findings: vec![Finding {
            kind: FindingKind::WasteByTool,
            title: "src/big.rs read whole 4×".into(),
            evidence: vec!["session a turn 3".into()],
            saving_tokens: 12_000,
            proposal: Proposal::BriefRule("read src/big.rs with a range".into()),
        }],
        totals: govrun_learn::Totals {
            sessions: 3,
            ..Default::default()
        },
        ..Report::default()
    }
}

fn audited(rig: &Rig) -> Vec<EventKind> {
    rig.audit
        .kinds()
        .into_iter()
        .filter(|k| {
            matches!(
                k,
                EventKind::ModelCall { .. } | EventKind::GuideApplied { .. }
            )
        })
        .collect()
}

#[tokio::test]
async fn learn_deep_sends_its_model_call_and_guide_rows_to_the_audit_sink() {
    let rig = Rig::new(vec![Ok(text("1. accept finding 1: range reads save 12k."))]);
    let agent = rig.agent(Setup::default());
    let d = learn_deep(&agent, &report()).await.unwrap();
    assert!(d.summary.starts_with("1. accept finding 1"));
    assert_eq!(d.cost_micro_usd(), d.cost.total());
    assert!(rig.ws.join(DEEP_PATH).is_file());
    let rows = audited(&rig);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        matches!(&rows[0], EventKind::ModelCall { model, context_files, .. }
            if model == MODEL && context_files == &vec![DEEP_PATH.to_string()]),
        "{rows:?}"
    );
    assert!(
        matches!(&rows[1], EventKind::GuideApplied { source, .. } if source == DEEP_SOURCE),
        "{rows:?}"
    );
    assert_eq!(format!("{:?}", rows[0]), format!("{:?}", d.events[0]));
}

#[tokio::test]
async fn a_failed_learn_deep_call_is_still_audited() {
    let rig = Rig::new(vec![Err(ProviderError::Overloaded)]);
    let agent = rig.agent(Setup::default());
    let e = learn_deep(&agent, &report()).await.unwrap_err();
    assert!(
        e.message.starts_with("learn deep: the model call failed"),
        "{e}"
    );
    assert_eq!(e.cost_micro_usd(), 0);
    assert!(!rig.ws.join(DEEP_PATH).exists());
    let rows = audited(&rig);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        matches!(
            &rows[0],
            EventKind::ModelCall {
                input_tokens: 0,
                output_tokens: 0,
                cost_usd,
                ..
            } if *cost_usd == 0.0
        ),
        "{rows:?}"
    );
}

#[tokio::test]
async fn an_empty_learn_deep_reply_still_returns_its_audited_cost() {
    let mut reply = text("   ");
    reply.usage = govrun_provider::Usage {
        input: 40_000,
        output: 1_500,
        cache_read: 0,
        cache_write: 0,
    };
    let rig = Rig::new(vec![Ok(reply)]);
    let agent = rig.agent(Setup::default());
    let e = learn_deep(&agent, &report()).await.unwrap_err();
    assert!(e.message.contains("no text"), "{e}");
    assert!(!rig.ws.join(DEEP_PATH).exists());
    let rows = audited(&rig);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let EventKind::ModelCall { cost_usd, .. } = &rows[0] else {
        panic!("{rows:?}")
    };
    assert!(e.cost_micro_usd() > 0, "{e:?}");
    assert_eq!(e.cost_micro_usd() as f64 / 1_000_000.0, *cost_usd);
    let spend = std::sync::atomic::AtomicU64::new(7);
    let line = e.clone().charge(&spend);
    assert_eq!(line, e.message);
    assert_eq!(
        spend.load(std::sync::atomic::Ordering::Relaxed),
        7 + e.cost_micro_usd()
    );
}

#[tokio::test]
async fn an_empty_report_makes_no_call_and_no_row() {
    let rig = Rig::new(vec![]);
    let agent = rig.agent(Setup::default());
    assert!(learn_deep(&agent, &Report::default()).await.is_err());
    assert!(rig.provider.requests().is_empty());
    assert!(audited(&rig).is_empty());
}

fn edit(id: &'static str, from: &str, to: &str) -> govrun_provider::Response {
    tools(
        "",
        &[(
            id,
            "edit",
            json!({"path": "app.py", "old": from, "new": to}),
        )],
    )
}

/// A workspace whose lint always reports the same ruff rule, with
/// `gc-on-exit: true`.
fn gc_brief(rig: &Rig, lint: bool) {
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    let commands = if lint {
        "## Commands\nlint: sh lint.sh\n"
    } else {
        ""
    };
    rig.file(
        ".govrun/brief.md",
        &format!(
            "# Brief\n## Rules\n- keep imports tidy\n{commands}## Options\ngc-on-exit: true\n"
        ),
    );
    rig.file(
        "lint.sh",
        "echo 'app.py:1:1: F401 [*] `os` imported but unused'\nexit 1\n",
    );
    rig.file("app.py", "x = 1\n");
}

#[cfg(unix)]
#[tokio::test]
async fn gc_on_exit_lines_show_a_red_sensor_of_the_session() {
    let rig = Rig::new(vec![
        Ok(edit("e1", "x = 1", "x = 2")),
        Ok(edit("e2", "x = 2", "x = 3")),
        Ok(text("done")),
    ]);
    gc_brief(&rig, true);
    let mut agent = rig.agent(Setup::default());
    agent
        .run_turn("tidy app.py", CancellationToken::new())
        .await
        .unwrap();
    let lines = agent.gc_on_exit_lines().expect("a red sensor yields lines");
    assert!(lines[0].starts_with("gc · 1 item"), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("proposal · F401 fired 2 times")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn gc_on_exit_lines_are_nothing_without_a_red_sensor() {
    let rig = Rig::new(vec![Ok(text("nothing to edit"))]);
    gc_brief(&rig, false);
    let mut agent = rig.agent(Setup::default());
    agent
        .run_turn("look around", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(agent.gc_on_exit_lines(), None);
}
