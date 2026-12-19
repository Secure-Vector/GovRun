//! A read outside the workspace asks (every mode, never auto-approved)
//! whether its folder may be read this session; the never-offered
//! folders are refused without asking; grants live with the session.

#![cfg(unix)]

mod common;

use common::*;
use govrun_core::EventKind;
use govrun_govern::{Mode, READ_GRANT_RULE};
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

/// Runs one turn that reads `path`, answering its ask with `answer`
/// (None: expect no ask). The result text the model got, and whether an
/// ask showed.
async fn read_outside(
    rig: &Rig,
    setup: Setup,
    path: &std::path::Path,
    answer: Option<bool>,
) -> (String, bool, govrun_agent::Agent) {
    let mut agent = rig.agent(setup);
    let handle = agent.ask_handle();
    let p = path.display().to_string();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("go", go()).await;
        (agent, r)
    });
    let mut asked = false;
    if let Some(yes) = answer {
        let ask = rig.next_ask("outside").await;
        assert!(
            ask.reason
                .as_deref()
                .unwrap_or("")
                .contains("read outside the workspace"),
            "{ask:?}"
        );
        asked = true;
        assert!(handle.answer(&ask.ask_id, yes));
    }
    let (agent, r) = turn.await.unwrap();
    r.unwrap();
    let reqs = rig.provider.requests();
    let res = last_user_results(&reqs[1])[0].1.clone();
    let _ = p;
    (res, asked || !rig.observer.asks().is_empty(), agent)
}

fn script(
    path: &std::path::Path,
) -> Vec<Result<govrun_provider::Response, govrun_provider::ProviderError>> {
    vec![
        Ok(tools("", &[read("r1", leak(&path.display().to_string()))])),
        Ok(text("done")),
    ]
}

#[tokio::test]
async fn an_outside_read_asks_and_a_yes_reads_it_and_records_the_grant() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("notes.txt");
    std::fs::write(&f, "outside text").unwrap();
    let rig = Rig::new(script(&f));
    let (res, asked, agent) = read_outside(&rig, Setup::default(), &f, Some(true)).await;
    assert!(asked);
    assert!(res.contains("outside text"), "{res}");
    let kinds = rig.audit.kinds();
    assert!(kinds.iter().any(|k| matches!(k, EventKind::Ask { .. })));
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::AskResolved { answer, .. } if answer == "allow"))
    );
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::Flag { rule, .. } if rule == READ_GRANT_RULE))
    );
    drop(agent);

    // A new session starts without the grant: it asks again.
    let rig = Rig::new(script(&f));
    let (res, asked, _) = read_outside(&rig, Setup::default(), &f, Some(false)).await;
    assert!(asked);
    assert!(res.contains("refused"), "{res}");
    assert!(!res.contains("outside text"));
}

#[tokio::test]
async fn auto_approve_and_enforce_still_ask() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("a.txt");
    std::fs::write(&f, "x").unwrap();
    let rig = Rig::new(script(&f));
    let policy = govrun_govern::Policy::parse("[gate]\nauto_approve = true\n").unwrap();
    let (_, asked, _) = read_outside(
        &rig,
        Setup {
            policy,
            mode: Mode::Enforce,
            ..Setup::default()
        },
        &f,
        Some(false),
    )
    .await;
    assert!(asked, "auto-approve answered a read grant");
}

#[tokio::test]
async fn a_never_offered_folder_is_refused_without_asking() {
    let outside = tempfile::tempdir().unwrap();
    let ssh = outside.path().join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::write(ssh.join("config"), "Host x").unwrap();
    // A symlink into it is judged where it points.
    let link = outside.path().join("plain");
    std::os::unix::fs::symlink(&ssh, &link).unwrap();
    for target in [ssh.join("config"), link.join("config")] {
        let rig = Rig::new(script(&target));
        let (res, asked, _) = read_outside(&rig, Setup::default(), &target, None).await;
        assert!(!asked);
        assert!(res.contains("not offered"), "{res}");
        assert!(!res.contains("Host x"));
    }
}

// ---- writes outside the workspace (2 November 2026) ----------------------------

fn write_script(
    path: &std::path::Path,
) -> Vec<Result<govrun_provider::Response, govrun_provider::ProviderError>> {
    vec![
        Ok(tools(
            "",
            &[(
                "w1",
                "write",
                serde_json::json!({ "path": path.display().to_string(), "content": "made" }),
            )],
        )),
        Ok(text("done")),
    ]
}

/// Runs one turn that writes `path`, answering its ask with `answer`
/// (None: expect no ask). The result text, and the asks shown.
async fn write_outside(rig: &Rig, setup: Setup, answer: Option<bool>) -> (String, usize) {
    let mut agent = rig.agent(setup);
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("go", go()).await;
        (agent, r)
    });
    if let Some(yes) = answer {
        let ask = rig.next_ask("outside").await;
        assert!(
            ask.reason
                .as_deref()
                .unwrap_or("")
                .contains("write outside the workspace"),
            "{ask:?}"
        );
        assert!(handle.answer(&ask.ask_id, yes));
    }
    let (_agent, r) = turn.await.unwrap();
    r.unwrap();
    let reqs = rig.provider.requests();
    let res = last_user_results(&reqs[1])[0].1.clone();
    (res, rig.observer.asks().len())
}

#[tokio::test]
async fn a_write_outside_asks_a_yes_writes_and_a_no_writes_nothing() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("new-app").join("index.js");
    let rig = Rig::new(write_script(&f));
    let (res, _) = write_outside(&rig, Setup::default(), Some(false)).await;
    assert!(res.contains("refused"), "{res}");
    assert!(!f.exists(), "a no wrote the file");

    let rig = Rig::new(write_script(&f));
    let (res, _) = write_outside(&rig, Setup::default(), Some(true)).await;
    assert!(!res.starts_with("error"), "{res}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "made");
    assert!(rig.audit.kinds().iter().any(|k| matches!(
        k,
        EventKind::Flag { rule, what, .. }
            if rule == govrun_govern::PERMISSION_RULE && what.starts_with("user · session · write grant")
    )));
}

#[tokio::test]
async fn auto_approve_writes_outside_without_asking_and_records_auto() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("new-app").join("index.js");
    let rig = Rig::new(write_script(&f));
    let policy = govrun_govern::Policy::parse("[gate]\nauto_approve = true\n").unwrap();
    let (res, asks) = write_outside(
        &rig,
        Setup {
            policy,
            mode: Mode::Enforce,
            ..Setup::default()
        },
        None,
    )
    .await;
    assert_eq!(asks, 0, "auto-approve asked");
    assert!(!res.starts_with("error"), "{res}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "made");
    let kinds = rig.audit.kinds();
    assert!(kinds.iter().any(|k| matches!(
        k,
        EventKind::Verdict { rule: Some(r), .. } if r == govrun_govern::AUTO_RULE
    )));
    assert!(kinds.iter().any(|k| matches!(
        k,
        EventKind::Flag { what, .. } if what.starts_with("auto · session · write grant")
    )));
}

#[tokio::test]
async fn a_protected_write_outside_is_refused_without_asking() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("repo/.git")).unwrap();
    for f in [
        outside.path().join("repo/.git/config"),
        outside.path().join("app/.env"),
    ] {
        let rig = Rig::new(write_script(&f));
        let policy = govrun_govern::Policy::parse("[gate]\nauto_approve = true\n").unwrap();
        let (res, asks) = write_outside(
            &rig,
            Setup {
                policy,
                mode: Mode::Enforce,
                ..Setup::default()
            },
            None,
        )
        .await;
        assert_eq!(asks, 0);
        assert!(res.contains("the harness never writes there"), "{res}");
        assert!(!f.exists());
    }
}

async fn nth_ask(rig: &Rig, n: usize) -> govrun_agent::observer::AskView {
    rig.nth_ask(n, "outside").await
}

#[tokio::test]
async fn a_rule_ask_never_opens_the_folder_a_fresh_pane_ask_does() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("new-app").join("index.js");
    let rig = Rig::new(write_script(&f));
    let policy = govrun_govern::Policy::parse(
        "[tiers]\nrules = [ { match = { tool = \"write\" }, verdict = \"ask\" } ]\n",
    )
    .unwrap();
    let mut agent = rig.agent(Setup {
        policy,
        mode: Mode::Enforce,
        ..Setup::default()
    });
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("go", go()).await;
        (agent, r)
    });
    // The policy rule's own ask: answered once, it grants nothing.
    let first = nth_ask(&rig, 1).await;
    assert!(handle.answer(&first.ask_id, true));
    // Then the folder's own ask, a different one.
    let second = nth_ask(&rig, 2).await;
    assert_ne!(second.ask_id, first.ask_id);
    assert!(
        second
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("write outside the workspace"),
        "{second:?}"
    );
    assert!(handle.answer(&second.ask_id, false));
    let (_agent, r) = turn.await.unwrap();
    r.unwrap();
    assert!(!f.exists(), "the rule's yes opened the folder");
}

// ---- named destinations of a call the fence refused (egress) ---------------

/// The named destination rows in the audit.
fn named_rows(rig: &Rig) -> usize {
    rig.audit
        .kinds()
        .iter()
        .filter(|k| {
            matches!(
                k,
                EventKind::NetworkDestination { source, .. } if source.is_named()
            )
        })
        .count()
}

#[tokio::test]
async fn a_fence_refused_bash_call_records_no_named_destination() {
    let call = serde_json::json!({
        "command": "curl https://example.com/",
        "cwd": ".git/logs",
    });
    // Observe and enforce under auto-approve: the gate lets the refused
    // intent through, and the fence still refuses the call.
    let auto = govrun_govern::Policy::parse("[gate]\nauto_approve = true\n").unwrap();
    for setup in [
        Setup::default(),
        Setup {
            policy: auto,
            mode: Mode::Enforce,
            ..Setup::default()
        },
    ] {
        let rig = Rig::new(vec![
            Ok(tools("", &[("b1", "bash", call.clone())])),
            Ok(text("done")),
        ]);
        std::fs::create_dir_all(rig.ws.join(".git/logs")).unwrap();
        let mut agent = rig.agent(setup);
        agent.run_turn("go", go()).await.unwrap();
        let res = last_user_results(&rig.provider.requests()[1])[0].1.clone();
        assert!(res.contains(".git"), "{res}");
        assert_eq!(named_rows(&rig), 0, "{:?}", rig.audit.kinds());
        assert_eq!(agent.gate().named_pending(), 0);
    }
}
