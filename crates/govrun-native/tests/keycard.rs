//! The "key needed" card on a real harness: `/model <id>` for a
//! model whose key is not set saves the pick and opens the card; a pasted
//! key is kept for the session and is nowhere on disk afterwards (session
//! log, audit, policy, receipt). Scripted provider, no network.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use govrun_audit::LocalAudit;
use govrun_native::pane::PaneAction;
use govrun_native::{HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};

const SENTINEL: &str = "sk-test-SENTINEL-93";
const MODEL: &str = "deepseek-v4-pro";
const VAR: &str = "DEEPSEEK_API_KEY";

struct Scripted(ModelInfo);

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.0
    }

    async fn complete(
        &self,
        _req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let usage = Usage {
            input: 100,
            output: 5,
            cache_read: 0,
            cache_write: 0,
        };
        sink.event(StreamEvent::TextDelta("Done.".into()));
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("Done.".into())],
            stop: StopReason::EndTurn,
            usage,
            model: self.0.id.clone(),
        })
    }
}

fn factory() -> ProviderFactory {
    Arc::new(|info: &ModelInfo| Ok(Arc::new(Scripted(info.clone())) as Arc<dyn Provider>))
}

fn files_holding(root: &std::path::Path, needle: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if std::fs::read(&p)
                .map(|b| String::from_utf8_lossy(&b).contains(needle))
                .unwrap_or(false)
            {
                hits.push(p.display().to_string());
            }
        }
    }
    hits
}

#[test]
fn a_pasted_key_is_not_in_the_session_log_audit_config_or_transcript() {
    if std::env::var(VAR).is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!("{VAR} is set in this environment: no card to test");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let setup = Setup {
        args: HarnessArgs {
            cwd: ws.clone(),
            ..HarnessArgs::default()
        },
        audit: audit.clone(),
        providers: factory(),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone: true,
        color: false,
        mascot: false,
        animate: false,
        launcher: false,
        version: "0.1.0".to_string(),
        sink: None,
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        opening_note: None,
        grow: None,
        budget: Some(Default::default()),
        limit_wait: Some(Default::default()),
        idle_limit: Some(None),
        remote: None,
        remote_channel: None,
        decisions: None,
        user_config: Some(ws.parent().unwrap().join("config.toml")),
        images: Some(Default::default()),
        notifier: None,
    };
    let wait = std::time::Duration::from_secs(10);
    let mut h = govrun_native::prepare(setup).unwrap();

    // `/model <id>` without the key: the pick is saved, the card opens.
    h.act(PaneAction::Slash(format!("/model {MODEL}")));
    h.settle(wait);
    let card = h.pane.key_card.as_ref().expect("the key card");
    assert_eq!(card.title(), format!("key needed · {VAR}"));
    let policy = std::fs::read_to_string(ws.join(".govrun/policy.toml")).unwrap();
    assert!(policy.contains(&format!("model = \"{MODEL}\"")), "{policy}");
    assert_ne!(
        h.pane.totals.model, MODEL,
        "the live model waits for the key"
    );

    // Typed on the card, then kept: the switch happens.
    for c in SENTINEL.chars() {
        let a = h
            .pane
            .on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        h.act(a);
    }
    assert!(h.pane.input.is_empty());
    let a = h
        .pane
        .on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(a, PaneAction::SessionKey { .. }), "{a:?}");
    h.act(a);
    h.settle(wait);
    assert!(h.pane.key_card.is_none());
    assert_eq!(h.pane.totals.model, MODEL);
    // A notice under the status line, not a transcript line.
    let said = h.pane.notices.iter().any(|n| {
        n.text.starts_with(&format!("model {MODEL} · window "))
            && n.text
                .ends_with(&format!(" · {VAR} for this session, not saved"))
    });
    assert!(said, "{:#?}", h.pane.notices);
    assert_eq!(
        govrun_core::session_keys::env_var(VAR).as_deref(),
        Some(SENTINEL)
    );
    assert!(std::env::var(VAR).is_err(), "never in the environment");

    // A turn on the new model, then the session ends: receipt and log written.
    h.act(PaneAction::Submit("hello".into()));
    h.settle(wait);
    assert!(
        !format!("{:?}", h.pane.items).contains(SENTINEL),
        "transcript items"
    );
    let task = h.task_id;
    let _ = h.finish_with_receipt(govrun_native::Finish::Completed, wait);
    assert!(
        !audit.read_task(task).unwrap().is_empty(),
        "audit rows written"
    );
    assert!(
        std::fs::read_dir(ws.join(".govrun/sessions"))
            .map(|d| d.count() > 0)
            .unwrap_or(false),
        "a session log was written"
    );
    let hits = files_holding(dir.path(), SENTINEL);
    assert!(hits.is_empty(), "{hits:#?}");
}

// ---- `key_command` ------------------------------------------

/// A harness on a temp workspace with the scripted provider, its audit
/// beside it.
#[cfg(unix)]
fn prepared(dir: &std::path::Path) -> (govrun_native::Harness, std::path::PathBuf, LocalAudit) {
    let ws = dir.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.join("audit")).unwrap();
    let setup = Setup {
        args: HarnessArgs {
            cwd: ws.clone(),
            ..HarnessArgs::default()
        },
        audit: audit.clone(),
        providers: factory(),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone: true,
        color: false,
        mascot: false,
        animate: false,
        launcher: false,
        version: "0.1.0".to_string(),
        sink: None,
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        opening_note: None,
        grow: None,
        budget: Some(Default::default()),
        limit_wait: Some(Default::default()),
        idle_limit: Some(None),
        remote: None,
        remote_channel: None,
        decisions: None,
        user_config: Some(ws.parent().unwrap().join("config.toml")),
        images: Some(Default::default()),
        notifier: None,
    };
    (govrun_native::prepare(setup).unwrap(), ws, audit)
}

/// A `key_command` that prints text and exits 3: the key card opens with
/// `key_command gave no key (exit 3)`; neither the card nor the
/// transcript holds what it printed.
#[cfg(unix)]
#[test]
fn a_failing_key_command_shows_exit_code_not_output() {
    const VAR: &str = "MISTRAL_API_KEY";
    const MODEL: &str = "mistral-large-4-0";
    if std::env::var(VAR).is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!("{VAR} is set in this environment: no card to test");
        return;
    }
    assert!(govrun_core::session_keys::set_command(
        VAR,
        "printf sk-leak; exit 3"
    ));
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _ws, _audit) = prepared(dir.path());
    let wait = std::time::Duration::from_secs(10);
    h.act(PaneAction::Slash(format!("/model {MODEL}")));
    h.settle(wait);
    let card = h.pane.key_card.as_ref().expect("the key card");
    let lines = format!("{:?}", card.lines());
    assert!(
        lines.contains("key_command gave no key (exit 3)"),
        "{lines}"
    );
    assert!(!lines.contains("sk-leak"), "{lines}");
    assert!(!format!("{:?}", h.pane.items).contains("sk-leak"));
    assert_ne!(h.pane.totals.model, MODEL, "no key, no switch");
    // Esc: the cancel line, still nothing of the output.
    let a = h
        .pane
        .on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    h.act(a);
    assert!(h.pane.key_card.is_none());
    assert!(!format!("{:?}", h.pane.items).contains("sk-leak"));
    let hits = files_holding(dir.path(), "sk-leak");
    assert!(hits.is_empty(), "{hits:#?}");
}

/// A key printed by `key_command` switches the model at once (no card),
/// and is nowhere afterwards: not in a `!env` the agent's shell runs, the
/// transcript, the session log, the audit or any file under the temp home.
#[cfg(unix)]
#[test]
fn a_key_from_key_command_is_absent_from_disk_and_bash_env() {
    const VAR: &str = "GROQ_API_KEY";
    const MODEL: &str = "openai/gpt-oss-120b";
    const SENTINEL: &str = "sk-test-SENTINEL-94-disk";
    if std::env::var(VAR).is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!("{VAR} is set in this environment: nothing to test");
        return;
    }
    assert!(govrun_core::session_keys::set_command(
        VAR,
        &format!("printf {SENTINEL}")
    ));
    let dir = tempfile::tempdir().unwrap();
    let (mut h, ws, audit) = prepared(dir.path());
    let wait = std::time::Duration::from_secs(10);
    h.act(PaneAction::Slash(format!("/model {MODEL}")));
    h.settle(wait);
    assert!(h.pane.key_card.is_none(), "the command gave the key");
    assert!(
        format!("{:?}", h.pane.notices).contains(&format!("running key_command for {VAR}")),
        "{:?}",
        h.pane.notices
    );
    assert_eq!(h.pane.totals.model, MODEL);
    assert_eq!(
        govrun_core::session_keys::source(VAR),
        Some("key: key_command")
    );
    assert!(std::env::var(VAR).is_err(), "never in the environment");

    // `!env` through the agent's shell, its output kept in the workspace.
    h.act(PaneAction::Run("env > env-dump.txt".into()));
    h.settle(wait);
    let dump = std::fs::read_to_string(ws.join("env-dump.txt")).unwrap_or_default();
    assert!(dump.contains("PATH="), "the !env ran: {:?}", h.pane.items);
    assert!(!dump.contains(SENTINEL), "not in the child env");
    assert!(!dump.contains(VAR), "the variable is not in the child env");
    assert!(!format!("{:?}", h.pane.items).contains(SENTINEL));

    h.act(PaneAction::Submit("hello".into()));
    h.settle(wait);
    assert!(!format!("{:?}", h.pane.items).contains(SENTINEL));
    let task = h.task_id;
    let _ = h.finish_with_receipt(govrun_native::Finish::Completed, wait);
    assert!(!audit.read_task(task).unwrap().is_empty());
    assert!(
        std::fs::read_dir(ws.join(".govrun/sessions"))
            .map(|d| d.count() > 0)
            .unwrap_or(false),
        "a session log was written"
    );
    let hits = files_holding(dir.path(), SENTINEL);
    assert!(hits.is_empty(), "{hits:#?}");
}

#[cfg(unix)]
#[test]
fn tests_never_write_the_real_user_config() {
    // A key of its own: the session store is shared by this binary's tests,
    // and the paste test keeps a `DEEPSEEK_API_KEY`, which would leave no
    // key to ask for when it runs first.
    const VAR: &str = "MOONSHOT_API_KEY";
    const MODEL: &str = "kimi-k3";
    if std::env::var(VAR).is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!("{VAR} is set in this environment: no save to test");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut h, ws, _audit) = prepared(dir.path());
    // A pick without its key saves it and confirms it for the repository.
    h.act(PaneAction::Slash(format!("/model {MODEL}")));
    let key = ws.display().to_string();
    // The save lands after the pick settles; under a loaded test run that
    // can take longer than one settle, so wait for the file itself.
    let temp_path = dir.path().join("config.toml");
    let mut temp = String::new();
    for _ in 0..30 {
        h.settle(std::time::Duration::from_secs(1));
        temp = std::fs::read_to_string(&temp_path).unwrap_or_default();
        if temp.contains(&key) {
            break;
        }
    }
    assert!(temp.contains(&key), "{temp}");
    let real = govrun_native::setup::user_config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    assert!(!real.contains(&key), "the real user config names {key}");
}
