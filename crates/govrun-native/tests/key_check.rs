//! The key check on a real harness: the session's key is checked with the
//! vendor before the first message goes. A rejected key opens the card
//! (the key never shown) and nothing is sent; no answer lets the session
//! go on with a notice; a run with no screen gets no check and fails on
//! the first call as before. Scripted providers, no network.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_core::session_keys::SecretText;
use govrun_native::pane::PaneAction;
use govrun_native::{Harness, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Block, KeyCheck, ModelInfo, Provider, ProviderError, Request, Response, StopReason,
    StreamEvent, StreamSink, Usage,
};

const WAIT: Duration = Duration::from_secs(10);

/// Counts what reached the "vendor": key checks and model calls.
#[derive(Default)]
struct Counts {
    checks: AtomicUsize,
    calls: AtomicUsize,
}

/// A provider built with the key the session holds: a key with `bad` in
/// it is refused (401) by the check and by a call, `slow` gets no answer,
/// `five` a 503; any other key is taken.
struct Scripted {
    info: ModelInfo,
    key: String,
    counts: Arc<Counts>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.info
    }

    fn checks_key(&self) -> bool {
        true
    }

    async fn check_key(&self) -> KeyCheck {
        self.counts.checks.fetch_add(1, Ordering::SeqCst);
        if self.key.contains("bad") {
            KeyCheck::Rejected { status: 401 }
        } else if self.key.contains("slow") {
            KeyCheck::Unknown("no answer in 5 s".into())
        } else if self.key.contains("five") {
            KeyCheck::of_status(503)
        } else if self.key.contains("forbid") {
            KeyCheck::of_status(403)
        } else {
            KeyCheck::Ok
        }
    }

    async fn complete(
        &self,
        _req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.counts.calls.fetch_add(1, Ordering::SeqCst);
        if self.key.contains("bad") {
            return Err(ProviderError::Auth);
        }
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
            model: self.info.id.clone(),
        })
    }
}

fn factory(var: &'static str, counts: Arc<Counts>) -> ProviderFactory {
    Arc::new(move |info: &ModelInfo| {
        let key = govrun_core::session_keys::env_var(var).ok_or(format!("{var} is not set"))?;
        Ok(Arc::new(Scripted {
            info: info.clone(),
            key,
            counts: counts.clone(),
        }) as Arc<dyn Provider>)
    })
}

struct Run {
    h: Harness,
    audit: LocalAudit,
    counts: Arc<Counts>,
    root: tempfile::TempDir,
}

/// A harness on `model`, its key `key` held for the session under `var`;
/// `None` when the variable is exported here (the test cannot own it).
fn harness(model: &str, var: &'static str, key: &str, standalone: bool) -> Option<Run> {
    if std::env::var(var).is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!("{var} is set in this environment: skipped");
        return None;
    }
    assert!(govrun_core::session_keys::set(
        var,
        &SecretText::new(key.to_string())
    ));
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(root.path().join("audit")).unwrap();
    let counts = Arc::new(Counts::default());
    let setup = Setup {
        args: HarnessArgs {
            cwd: ws.clone(),
            model: Some(model.to_string()),
            ..HarnessArgs::default()
        },
        audit: audit.clone(),
        providers: factory(var, counts.clone()),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone,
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
    let h = govrun_native::prepare(setup).unwrap();
    Some(Run {
        h,
        audit,
        counts,
        root,
    })
}

fn noticed(h: &Harness, needle: &str) -> bool {
    h.pane.notices.iter().any(|n| n.text.contains(needle))
}

fn transcript(h: &Harness) -> String {
    format!("{:?}", h.pane.items)
}

/// The `KeyCheck` rows of the finished session: (provider, outcome).
fn key_rows(r: Run) -> (Vec<(String, String)>, tempfile::TempDir) {
    let Run { h, audit, root, .. } = r;
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    let rows = audit
        .read_task(task)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::KeyCheck { provider, outcome } => Some((provider, outcome)),
            _ => None,
        })
        .collect();
    (rows, root)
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
fn a_key_the_vendor_takes_lets_the_session_start_and_is_recorded() {
    let Some(mut r) = harness("grok-4.7", "XAI_API_KEY", "sk-test-good-xai-0001", true) else {
        return;
    };
    r.h.check_start_key();
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 1);
    assert!(r.h.pane.key_card.is_none());
    assert!(
        !noticed(&r.h, "checking key"),
        "the checking line is taken back"
    );
    r.h.submit("hello");
    r.h.settle(WAIT);
    assert_eq!(r.counts.calls.load(Ordering::SeqCst), 1, "the message went");
    // A key taken once is not asked again on a pick of the same vendor.
    r.h.act(PaneAction::Slash("/model grok-4.7".into()));
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 1);
    let (rows, _root) = key_rows(r);
    assert_eq!(rows, vec![("xAI".to_string(), "ok".to_string())]);
}

/// While the check runs: one message waits, a second is refused (never
/// replaces it), and a pick is refused rather than let through unchecked.
#[test]
fn during_the_check_a_second_message_and_a_pick_are_refused() {
    let Some(mut r) = harness(
        "codestral-2508",
        "MISTRAL_API_KEY",
        "sk-test-good-mistral-07",
        true,
    ) else {
        return;
    };
    r.h.check_start_key();
    r.h.submit("first");
    r.h.submit("second");
    assert!(noticed(&r.h, "checking key, send after it"));
    r.h.act(PaneAction::Slash("/model grok-4.7".into()));
    assert_eq!(
        r.h.pane
            .notices
            .iter()
            .filter(|n| n.text == "checking key, send after it")
            .count(),
        2,
        "the pick is refused too"
    );
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 1);
    assert_eq!(
        r.counts.calls.load(Ordering::SeqCst),
        1,
        "only the first went"
    );
    assert_ne!(r.h.pane.totals.model, "grok-4.7", "no unchecked switch");
}

#[test]
fn a_rejected_key_opens_the_card_before_anything_is_sent_and_is_never_shown() {
    const BAD: &str = "sk-test-bad-SENTINEL-4242";
    const GOOD: &str = "sk-test-good-SENTINEL-4343";
    let Some(mut r) = harness("deepseek-v4-pro", "DEEPSEEK_API_KEY", BAD, true) else {
        return;
    };
    r.h.check_start_key();
    // Typed while the check runs: held, never sent on the rejected key.
    r.h.submit("hello");
    r.h.settle(WAIT);
    assert_eq!(r.counts.calls.load(Ordering::SeqCst), 0, "no model call");
    let card = r.h.pane.key_card.as_ref().expect("the card reopens");
    assert!(card.is_rejected() && card.quits());
    assert_eq!(card.title(), "key rejected · DEEPSEEK_API_KEY");
    let lines = format!("{:?}", card.lines());
    assert!(
        lines.contains("DeepSeek rejected this key (401). Paste another, Esc to quit"),
        "{lines}"
    );
    assert!(!lines.contains("SENTINEL"), "{lines}");
    assert!(!transcript(&r.h).contains("SENTINEL"));
    assert!(transcript(&r.h).contains("not sent: the key was rejected"));

    // Too short to be a key: the card stays, the input does not open.
    for c in "short".chars() {
        let a =
            r.h.pane
                .on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        r.h.act(a);
    }
    let a =
        r.h.pane
            .on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.h.act(a);
    assert!(r.h.pane.key_card.as_ref().is_some_and(|c| c.is_rejected()));

    // A second wrong key at the start: still "Esc to quit".
    for c in "sk-test-bad-second-SENTINEL-44".chars() {
        let a =
            r.h.pane
                .on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        r.h.act(a);
    }
    let a =
        r.h.pane
            .on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.h.act(a);
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 2);
    let card = r.h.pane.key_card.as_ref().expect("the card again");
    assert!(card.is_rejected() && card.quits(), "Esc still quits");
    assert!(format!("{:?}", card.lines()).contains("Esc to quit"));
    assert!(!format!("{:?}", card.lines()).contains("SENTINEL"));

    // Another key pasted on the card: checked, then the switch.
    for c in GOOD.chars() {
        let a =
            r.h.pane
                .on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        r.h.act(a);
    }
    let a =
        r.h.pane
            .on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.h.act(a);
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 3, "checked again");
    assert!(r.h.pane.key_card.is_none());
    r.h.submit("hello");
    r.h.settle(WAIT);
    assert_eq!(r.counts.calls.load(Ordering::SeqCst), 1);
    assert!(!transcript(&r.h).contains("SENTINEL"));
    let (rows, root) = key_rows(r);
    assert_eq!(
        rows,
        vec![
            ("DeepSeek".to_string(), "rejected".to_string()),
            ("DeepSeek".to_string(), "rejected".to_string()),
            ("DeepSeek".to_string(), "ok".to_string()),
        ]
    );
    assert!(files_holding(root.path(), "SENTINEL").is_empty());
}

#[test]
fn esc_on_a_key_rejected_at_the_start_leaves() {
    let Some(mut r) = harness(
        "openai/gpt-oss-120b",
        "GROQ_API_KEY",
        "sk-test-bad-groq-0002",
        true,
    ) else {
        return;
    };
    r.h.check_start_key();
    r.h.settle(WAIT);
    assert!(r.h.pane.key_card.as_ref().is_some_and(|c| c.quits()));
    let a =
        r.h.pane
            .on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(a, PaneAction::Exit { interrupted: false }));
    assert!(r.h.act(a).is_some(), "the session ends");
}

#[test]
fn no_answer_lets_the_session_start_with_a_notice() {
    let Some(mut r) = harness(
        "gpt-oss-120b",
        "CEREBRAS_API_KEY",
        "sk-test-slow-cerebras-03",
        true,
    ) else {
        return;
    };
    r.h.check_start_key();
    r.h.submit("hello");
    r.h.settle(WAIT);
    assert!(r.h.pane.key_card.is_none(), "not blocked");
    assert!(noticed(
        &r.h,
        "could not check the key: no answer in 5 s, it will be tried on the first call"
    ));
    assert_eq!(
        r.counts.calls.load(Ordering::SeqCst),
        1,
        "the held message went"
    );
    assert!(!noticed(&r.h, "checking key"));
    let (rows, _root) = key_rows(r);
    assert_eq!(rows, vec![("Cerebras".to_string(), "unknown".to_string())]);
}

#[test]
fn a_server_error_does_not_block() {
    let Some(mut r) = harness(
        "deepseek-ai/DeepSeek-V4-Pro-0813",
        "TOGETHER_API_KEY",
        "sk-test-five-together-04",
        true,
    ) else {
        return;
    };
    r.h.check_start_key();
    r.h.settle(WAIT);
    assert!(r.h.pane.key_card.is_none());
    assert!(noticed(&r.h, "could not check the key: HTTP 503"));
}

#[test]
fn a_run_with_no_screen_gets_no_check_and_fails_on_the_first_call() {
    let Some(mut r) = harness(
        "kimi-k3",
        "MOONSHOT_API_KEY",
        "sk-test-bad-kimi-0005",
        false,
    ) else {
        return;
    };
    r.h.check_start_key();
    r.h.submit("hello");
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 0, "no extra prompt");
    assert!(r.h.pane.key_card.is_none());
    assert_eq!(r.counts.calls.load(Ordering::SeqCst), 1);
    let t = transcript(&r.h);
    assert!(t.contains("authentication failed"), "{t}");
}

/// Headless (`govrun run`): no key check, no prompt; a call the vendor
/// refuses fails the run with the reason, never an empty answer.
#[test]
fn a_headless_run_on_a_rejected_key_fails_with_the_reason() {
    const VAR: &str = "ZAI_API_KEY";
    if std::env::var(VAR).is_ok_and(|v| !v.trim().is_empty()) {
        return;
    }
    assert!(govrun_core::session_keys::set(
        VAR,
        &SecretText::new("sk-test-bad-zai-0006".into())
    ));
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(root.path().join("audit")).unwrap();
    let counts = Arc::new(Counts::default());
    let err = govrun_native::run_headless(govrun_native::HeadlessArgs {
        task_id: uuid::Uuid::new_v4(),
        model: "glm-5.3".to_string(),
        prompt: "hello".into(),
        cwd: ws,
        tools: None,
        budget_micro_usd: None,
        log: None,
        parent_mode: None,
        perms: Vec::new(),
        spent: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        audit: Arc::new(audit),
        budget: Some(Default::default()),
        audit_dir: None,
        limit_wait: Some(Default::default()),
        parent_limit: None,
        providers: factory(VAR, counts.clone()),
    })
    .expect_err("a failed run");
    assert!(err.contains("authentication failed"), "{err}");
    assert!(!err.contains("sk-test"), "{err}");
    assert_eq!(counts.checks.load(Ordering::SeqCst), 0);
}

/// A 403 on the model list is not a wrong key (a key without the scope to
/// list models, a gateway): the session opens with a notice, never the
/// card that only lets you quit.
#[test]
fn a_403_on_the_model_list_does_not_lock_you_out() {
    let Some(mut r) = harness(
        "qwen3.8-max",
        "DASHSCOPE_API_KEY",
        "sk-test-forbid-dashscope-08",
        true,
    ) else {
        return;
    };
    r.h.check_start_key();
    r.h.submit("hello");
    r.h.settle(WAIT);
    assert!(r.h.pane.key_card.is_none(), "not locked out");
    assert!(noticed(
        &r.h,
        "could not check the key: the vendor does not let this key list models (403), it will be tried on the first call"
    ));
    assert_eq!(r.counts.calls.load(Ordering::SeqCst), 1);
}

/// A key the vendor took is not asked again; a different key set later
/// for the same variable is checked before it is used.
#[test]
fn a_new_key_for_an_accepted_variable_is_checked_again() {
    const VAR: &str = "MINIMAX_API_KEY";
    let Some(mut r) = harness("MiniMax-M3", VAR, "sk-test-good-minimax-09", true) else {
        return;
    };
    r.h.check_start_key();
    r.h.settle(WAIT);
    assert_eq!(r.counts.checks.load(Ordering::SeqCst), 1);
    r.h.act(PaneAction::Slash("/model MiniMax-M3".into()));
    r.h.settle(WAIT);
    assert_eq!(
        r.counts.checks.load(Ordering::SeqCst),
        1,
        "same key, not asked"
    );
    assert!(govrun_core::session_keys::set(
        VAR,
        &SecretText::new("sk-test-bad-minimax-10".into())
    ));
    r.h.act(PaneAction::Slash("/model MiniMax-M3".into()));
    r.h.settle(WAIT);
    assert_eq!(
        r.counts.checks.load(Ordering::SeqCst),
        2,
        "a new key is checked"
    );
    assert!(r.h.pane.key_card.as_ref().is_some_and(|c| c.is_rejected()));
}
