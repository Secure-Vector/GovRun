//! The harness end to end with a scripted provider: no network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind, FinishReason};
use govrun_native::pane::Item;
use govrun_native::{Finish, HarnessArgs, ProviderFactory, Setup, Step, run_child_with};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

/// Answers from a script, then `done`; every model it serves shares the
/// script, so `/model` switches keep answering.
struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        // The summarizer's call has no tools: answer it with a summary.
        if req.tools.is_empty() {
            return Ok(text(
                r#"{"goal":"g","done":["x"],"in_progress":[],"decisions":[],"files_touched":[],"open_items":[],"verified_commands":[]}"#,
            ));
        }
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
        for b in &next.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
        sink.event(StreamEvent::Done(next.usage));
        Ok(next)
    }
}

fn usage() -> Usage {
    Usage {
        input: 120,
        output: 10,
        cache_read: 0,
        cache_write: 0,
    }
}

fn text(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn tool(id: &str, name: &str, input: Value) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![
            Block::Text("Looking.".to_string()),
            Block::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input,
            },
        ],
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn factory(script: Vec<Response>) -> ProviderFactory {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
        }) as Arc<dyn Provider>)
    })
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    std::fs::write(ws.join("notes.txt"), "alpha\nbeta\n").unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    Rig {
        _dir: dir,
        ws,
        audit,
    }
}

fn setup(r: &Rig, script: Vec<Response>, standalone: bool, enforce: bool) -> Setup {
    Setup {
        args: HarnessArgs {
            cwd: r.ws.clone(),
            enforce,
            ..HarnessArgs::default()
        },
        audit: r.audit.clone(),
        providers: factory(script),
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
        user_config: Some(r.ws.parent().unwrap().join("config.toml")),
        images: Some(Default::default()),
        notifier: None,
    }
}

fn tag(e: &Event) -> String {
    serde_json::to_value(&e.kind).unwrap()["type"]
        .as_str()
        .unwrap()
        .to_string()
}

fn pos(tags: &[String], t: &str) -> usize {
    tags.iter()
        .position(|x| x == t)
        .unwrap_or_else(|| panic!("no {t} in {tags:?}"))
}

#[test]
fn one_turn_with_a_read_is_audited_in_order_and_folds_to_one_recorded_call() {
    let r = rig();
    let script = vec![
        tool("c1", "read", json!({ "path": "notes.txt" })),
        text("Two lines: alpha and beta."),
    ];
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![Step::Input("read notes.txt".into())],
    )
    .unwrap();
    assert_eq!(out.finish, Finish::Completed);
    let tags: Vec<String> = out.events.iter().map(tag).collect();
    assert_eq!(tags.first().map(String::as_str), Some("task_started"));
    assert_eq!(tags.last().map(String::as_str), Some("task_finished"));
    let started = pos(&tags, "tool_call_started");
    let call = pos(&tags, "tool_call");
    let model = pos(&tags, "model_call");
    let context = pos(&tags, "context_usage");
    assert!(started < call, "{tags:?}");
    // Observed and no rule matched: one explicit `recorded` verdict row,
    // between the start and the finish, never a `would allow`.
    let verdict = pos(&tags, "verdict");
    assert!(started < verdict && verdict < call, "{tags:?}");
    assert_eq!(
        tags.iter().filter(|t| *t == "verdict").count(),
        1,
        "{tags:?}"
    );
    assert!(out.events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Verdict { verdict, rule, .. }
            if govrun_core::is_recorded_verdict(*verdict, rule.as_deref())
    )));
    assert!(model < context, "{tags:?}");
    assert_eq!(FinishReason::of(&out.events), Some(FinishReason::Completed));
    match &out.events[0].kind {
        EventKind::TaskStarted {
            engine, enforced, ..
        } => {
            assert_eq!(*engine, govrun_core::EngineId::Native);
            assert_eq!(*enforced, Some(false));
        }
        other => panic!("{other:?}"),
    }
    // The launcher's folding: one row, decided and recorded.
    let calls = govrun_core::calls(&out.events);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].tool, "read");
    assert_eq!(calls[0].word, "recorded", "the audit words it `recorded`");
    assert!(!calls[0].is_running());
    // The pane saw the row settle as recorded, and the text stream.
    let p = &out.pane;
    assert!(p.items.iter().any(
        |i| matches!(i, Item::Tool(t) if t.tool == "read" && t.verdict.as_deref() == Some("allow"))
    ));
    assert!(
        p.items
            .iter()
            .any(|i| matches!(i, Item::Assistant(t) if t.contains("alpha and beta")))
    );
    assert_eq!(p.recorded, 1);
    assert!(p.context_line.starts_with("Context "), "{}", p.context_line);
    assert!(govrun_native::pane::status_text(p).contains("1 tool call · 1 recorded"));
}

#[test]
fn in_a_tile_the_launcher_records_start_and_finish() {
    let r = rig();
    let out = run_child_with(
        setup(&r, vec![text("hi")], false, false),
        vec![Step::Input("hello".into())],
    )
    .unwrap();
    let tags: Vec<String> = out.events.iter().map(tag).collect();
    assert!(!tags.contains(&"task_started".to_string()), "{tags:?}");
    assert!(!tags.contains(&"task_finished".to_string()), "{tags:?}");
    assert!(tags.contains(&"model_call".to_string()));
    assert!(tags.contains(&"context_usage".to_string()));
    assert_eq!(Finish::Interrupted.exit_code(), 130);
    assert_eq!(
        FinishReason::from_exit_code(Some(Finish::Interrupted.exit_code())),
        FinishReason::Interrupted
    );
}

#[test]
fn a_brief_is_loaded_and_audited_as_guidance() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(r.ws.join(".govrun/brief.md"), "# Goal\nShip it.\n").unwrap();
    let out = run_child_with(
        setup(&r, vec![], false, false),
        vec![Step::Input("/brief".into())],
    )
    .unwrap();
    assert!(out.events.iter().any(|e| matches!(&e.kind, EventKind::GuideApplied { source, .. } if source == ".govrun/brief.md")));
    assert!(
        out.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::Info(t) if t.contains("Ship it.")))
    );
}

fn infos(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn slash_commands_help_cost_resume_and_compact() {
    let r = rig();
    let mut steps: Vec<Step> = (0..6).map(|n| Step::Input(format!("turn {n}"))).collect();
    steps.push(Step::Input("/compact".into()));
    steps.push(Step::Input("/cost".into()));
    steps.push(Step::Input("/help".into()));
    steps.push(Step::Input("/help all".into()));
    steps.push(Step::Input("/resume".into()));
    let out = run_child_with(setup(&r, vec![], false, false), steps).unwrap();
    let notes: Vec<&String> = out
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Note(govrun_agent::NoteKind::Compaction, t) => Some(t),
            _ => None,
        })
        .collect();
    assert!(!notes.is_empty(), "compaction note: {:#?}", out.pane.items);
    assert!(out.pane.totals.compactions >= 1);
    let info = infos(&out.pane.items);
    assert!(
        info.iter()
            .any(|l| l.starts_with("spend $") && l.contains("6 turns")),
        "{info:?}"
    );
    // `/cost` reads the spend as the status line does, starred: the
    // estimate note ends `/cost`.
    let spend = govrun_native::pane::spend_text(&out.pane);
    assert!(
        info.iter()
            .any(|l| l.starts_with(&format!("spend {spend}* · "))),
        "{spend}: {info:?}"
    );
    assert!(
        govrun_native::full::status_line_text(&out.pane, 200).ends_with(&format!("· {spend}")),
        "{spend}"
    );
    // `/help` is the first screen; `/help all` the grouped list.
    assert!(
        out.pane
            .items
            .iter()
            .any(|i| matches!(i, govrun_native::pane::Item::Help { collapsed: false })),
        "the first screen"
    );
    for (c, _) in govrun_native::slash::COMMANDS {
        // `/help all`: every command named in its group's line.
        assert!(
            info.iter().any(|l| l.split_whitespace().any(|w| w == *c)),
            "/help lists {c}"
        );
    }
    assert!(
        info.iter().any(|l| l.contains("6 turns · turn 0")),
        "{info:?}"
    );
}

#[test]
fn model_switches_recompute_the_window_and_compact_first_when_smaller() {
    let r = rig();
    let mut steps: Vec<Step> = (0..6).map(|n| Step::Input(format!("turn {n}"))).collect();
    steps.push(Step::Input("/model claude-haiku-4-5".into()));
    steps.push(Step::Input("/model".into()));
    steps.push(Step::Input("/model no-such-model".into()));
    let out = run_child_with(setup(&r, vec![], false, false), steps).unwrap();
    assert_eq!(out.pane.totals.model, "claude-haiku-4-5");
    assert!(
        out.pane.context_line.contains("of 200k"),
        "{}",
        out.pane.context_line
    );
    assert!(
        out.pane.totals.compactions >= 1,
        "compacted before shrinking"
    );
    let info = infos(&out.pane.items);
    assert!(
        notices(&out.pane)
            .iter()
            .any(|l| l == "model claude-haiku-4-5 · window 200k"),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l.starts_with("model claude-haiku-4-5 · /model")),
        "{info:?}"
    );
    assert!(
        info.iter().any(|l| l.starts_with("model unchanged:")),
        "{info:?}"
    );
}

#[test]
fn enforced_asks_wait_for_a_local_answer() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let script = vec![
        tool("c1", "bash", json!({ "command": "rm -rf build" })),
        text("Removed."),
    ];
    let out = run_child_with(
        setup(&r, script, true, true),
        vec![
            Step::Input("clean the build dir".into()),
            Step::Answer(true),
        ],
    )
    .unwrap();
    let tags: Vec<String> = out.events.iter().map(tag).collect();
    let ask = pos(&tags, "ask");
    let resolved = pos(&tags, "ask_resolved");
    assert!(ask < resolved, "{tags:?}");
    assert!(!r.ws.join("build").exists(), "the allowed call ran");
    match &out.events[0].kind {
        EventKind::TaskStarted { enforced, .. } => assert_eq!(*enforced, Some(true)),
        other => panic!("{other:?}"),
    }
    assert!(out.pane.info.enforced);
}

fn p_then(r: &Rig, confirm: crossterm::event::KeyCode) -> govrun_native::Outcome {
    use crossterm::event::{KeyCode, KeyEvent};
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    let script = vec![
        tool("c1", "bash", json!({ "command": "rm -rf build" })),
        text("Removed."),
    ];
    let key = |c: KeyCode| Step::Key(KeyEvent::from(c));
    run_child_with(
        setup(r, script, true, true),
        vec![
            Step::Input("clean the build dir".into()),
            key(KeyCode::Char('p')),
            key(confirm),
        ],
    )
    .unwrap()
}

#[test]
fn p_shows_the_rule_and_esc_writes_nothing() {
    let r = rig();
    let before = std::fs::read(r.ws.join(".govrun/policy.toml")).ok();
    let out = p_then(&r, crossterm::event::KeyCode::Esc);
    let info = infos(&out.pane.items);
    assert!(
        info.iter()
            .any(|l| l.starts_with("p · adds to .govrun/policy.toml")),
        "{info:?}"
    );
    assert!(
        info.iter().any(|l| l.starts_with("allows bash calls")),
        "{info:?}"
    );
    assert_eq!(std::fs::read(r.ws.join(".govrun/policy.toml")).ok(), before);
    assert!(
        r.ws.join("build").exists(),
        "the call still waits, never ran"
    );
}

#[test]
fn p_then_y_writes_the_rule_audits_it_and_answers() {
    let r = rig();
    let out = p_then(&r, crossterm::event::KeyCode::Char('y'));
    let text = std::fs::read_to_string(r.ws.join(".govrun/policy.toml")).unwrap();
    assert!(text.contains(r#"reason = "allowed from an ask""#), "{text}");
    assert!(!r.ws.join("build").exists(), "the allowed call ran");
    assert!(out.events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Flag { rule, what, .. }
            if rule == "permission" && what.starts_with("user · project · bash · allow")
    )));
}

#[test]
fn a_fatal_setup_error_is_reported() {
    let r = rig();
    let mut s = setup(&r, vec![], true, false);
    s.providers = Arc::new(|_: &ModelInfo| Err("ANTHROPIC_API_KEY is not set".to_string()));
    let err = run_child_with(s, vec![]).err().expect("fails");
    assert!(err.contains("ANTHROPIC_API_KEY"));
}

// ---- the fix list ----------------------------------------------------

use govrun_govern::VecSink;
use govrun_native::{prepare, record_failed, started_or_failed};
use std::time::Duration;

fn with_sink(r: &Rig, script: Vec<Response>, standalone: bool) -> (Setup, Arc<VecSink>) {
    let sink = Arc::new(VecSink::default());
    let mut s = setup(r, script, standalone, false);
    s.sink = Some(sink.clone());
    (s, sink)
}

fn kinds_of(sink: &VecSink) -> Vec<String> {
    sink.events().iter().map(tag).collect()
}

fn failed_last(sink: &VecSink) -> bool {
    matches!(
        sink.events().last().map(|e| &e.kind),
        Some(EventKind::TaskFinished {
            reason: Some(FinishReason::Failed),
            ..
        })
    )
}

#[test]
fn an_unknown_resume_is_refused_before_the_task_is_recorded() {
    let r = rig();
    let (mut s, sink) = with_sink(&r, vec![], true);
    s.args.resume = Some("zzzz9999".into());
    assert!(prepare(s).err().unwrap().contains("no session"));
    assert!(sink.events().is_empty(), "no TaskStarted without a session");
}

#[test]
fn a_resume_that_fails_after_the_start_closes_the_task_as_failed() {
    let r = rig();
    // A session "file" that cannot be read.
    std::fs::create_dir_all(r.ws.join(".govrun/sessions/badc0ffee.jsonl")).unwrap();
    let (mut s, sink) = with_sink(&r, vec![], true);
    s.args.resume = Some("badc0ffee".into());
    assert!(prepare(s).is_err());
    let tags = kinds_of(&sink);
    assert_eq!(
        tags.first().map(String::as_str),
        Some("task_started"),
        "{tags:?}"
    );
    assert!(failed_last(&sink), "{tags:?}");
}

#[test]
fn errors_after_the_start_are_closed_only_when_standalone() {
    let sink = VecSink::default();
    let id = uuid::Uuid::new_v4();
    let r: Result<(), String> = started_or_failed(Err("runtime".into()), &sink, id, true);
    assert!(r.is_err());
    assert!(failed_last(&sink));
    let quiet = VecSink::default();
    let _ = started_or_failed::<()>(Err("x".into()), &quiet, id, false);
    let _ = started_or_failed(Ok(()), &quiet, id, true);
    assert!(quiet.events().is_empty());
    record_failed(&quiet, id, None);
    assert!(failed_last(&quiet));
}

#[test]
fn a_failed_start_records_and_prints_its_reason() {
    // Fancy glyphs whatever the shell's terminal.
    govrun_tui::glyphs::force(Some(false));
    let sink = VecSink::default();
    let id = uuid::Uuid::new_v4();
    let long = format!(
        "model: unknown model `qwen2.5-coder:7b` with key sk-ant-api03-{} {}\nsecond line",
        "a".repeat(40),
        "x".repeat(120)
    );
    let _ = started_or_failed::<()>(Err(long.clone()), &sink, id, true);
    let events = sink.events();
    let Some(EventKind::TaskFinished {
        reason: Some(FinishReason::Failed),
        error: Some(error),
        ..
    }) = events.last().map(|e| &e.kind)
    else {
        panic!("{events:?}")
    };
    // The first line only, redacted, at most 80 columns.
    assert!(
        error.starts_with("model: unknown model `qwen2.5-coder:7b`"),
        "{error}"
    );
    assert!(
        !error.contains("second line") && !error.contains("aaaaaaaaaa"),
        "{error}"
    );
    assert!(
        unicode_width::UnicodeWidthStr::width(error.as_str()) <= 80 && error.ends_with('…'),
        "{error}"
    );
    // Wide characters count two columns each.
    let wide = govrun_native::failure_error(&"模型".repeat(60)).unwrap();
    assert!(
        unicode_width::UnicodeWidthStr::width(wide.as_str()) <= 80,
        "{wide}"
    );
    assert!(wide.ends_with('…') && wide.starts_with("模型"), "{wide}");
    // A record written before the field existed still reads, as `None`.
    let old: EventKind = serde_json::from_str(
        r#"{"type":"task_finished","cost_usd":0.0,"files_changed":0,"flags":0,"reason":"failed"}"#,
    )
    .unwrap();
    assert!(
        matches!(old, EventKind::TaskFinished { error: None, .. }),
        "{old:?}"
    );
    // Older records without the field still read; `None` is not written.
    let json = serde_json::to_string(&EventKind::TaskFinished {
        cost_usd: 0.0,
        files_changed: 0,
        flags: 0,
        exit_code: None,
        reason: None,
        error: None,
    })
    .unwrap();
    assert!(!json.contains("error"), "{json}");
    // The exit line of a failed start names the reason.
    let line = govrun_native::failed_start_line("repo", &id.to_string(), false, "no key set\nmore");
    assert!(
        line.contains(" · failed · 0 recorded · no key set"),
        "{line}"
    );
    assert!(!line.contains("more"), "{line}");
}

/// A provider stuck in a blocking call: it ignores cancel. The flag goes
/// up when the call starts, so a test can wait for the stuck point instead
/// of guessing how long the turn takes to reach it.
struct Stuck(ModelInfo, Arc<std::sync::atomic::AtomicBool>);

#[async_trait::async_trait]
impl Provider for Stuck {
    fn model(&self) -> &ModelInfo {
        &self.0
    }
    async fn complete(
        &self,
        _req: &Request,
        _sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.1.store(true, std::sync::atomic::Ordering::SeqCst);
        // Long past the 100 ms the test waits, even with a loaded host's
        // stall between entering and the wait.
        std::thread::sleep(Duration::from_secs(5));
        Ok(text("late"))
    }
}

#[test]
fn a_loop_that_does_not_stop_closes_the_task_as_failed() {
    let r = rig();
    let (mut s, sink) = with_sink(&r, vec![], true);
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = entered.clone();
    s.providers = Arc::new(move |i: &ModelInfo| {
        Ok(Arc::new(Stuck(i.clone(), flag.clone())) as Arc<dyn Provider>)
    });
    let mut h = prepare(s).unwrap();
    h.submit("go");
    // Wait until the turn is inside the stuck call; a slow machine may need
    // well over 100 ms to get there.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !entered.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "the provider was never called"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = h.finish_within(Finish::Completed, Duration::from_millis(100));
    assert!(failed_last(&sink), "{:?}", kinds_of(&sink));
}

#[test]
fn ctrl_c_before_the_turn_starts_cancels_it() {
    let r = rig();
    let (s, sink) = with_sink(&r, vec![text("never")], false);
    let mut h = prepare(s).unwrap();
    h.submit("go");
    h.cancel();
    h.settle(Duration::from_secs(10));
    // The session word for a turn stopped with Ctrl-C.
    assert_eq!(h.pane.state_word, "stopped by you");
    assert!(!kinds_of(&sink).contains(&"model_call".to_string()));
    let _ = h.finish(Finish::Completed);
}

#[test]
fn an_interrupted_run_with_no_priced_call_finishes_at_zero_never_negative_zero() {
    let r = rig();
    let s = setup(&r, vec![text("never")], true, false);
    let mut h = prepare(s).unwrap();
    h.submit("go");
    h.cancel();
    h.settle(Duration::from_secs(10));
    let (events, _) = h.finish_quiet(Finish::Interrupted, Duration::from_secs(10));
    assert!(!events.iter().any(|e| tag(e) == "model_call"));
    let fin = events
        .iter()
        .rev()
        .find(|e| tag(e) == "task_finished")
        .expect("task_finished");
    let EventKind::TaskFinished { cost_usd, .. } = fin.kind else {
        unreachable!()
    };
    assert_eq!(cost_usd.to_bits(), 0.0f64.to_bits(), "{cost_usd:?}");
    let json = serde_json::to_string(&fin.kind).unwrap();
    assert!(
        json.contains("\"cost_usd\":0.0") && !json.contains("-0.0"),
        "{json}"
    );
    assert_eq!(govrun_agent::usd_from_micros(0).to_bits(), 0.0f64.to_bits());
}

#[test]
fn a_provider_that_reports_no_usage_leaves_no_thinking_line() {
    let r = rig();
    let mut answer = text("Done without usage.");
    answer.usage = Usage::default();
    let s = setup(&r, vec![answer], true, false);
    let mut h = prepare(s).unwrap();
    h.submit("go");
    // Between the answer and the end of the turn, no event reopens the
    // dots: once the text is in, `thinking` never shows again.
    let mut answered = false;
    for _ in 0..200 {
        if !h.pump_wait(Duration::from_millis(50)) && !h.pane.running {
            break;
        }
        if h.pane.items.iter().any(|i| matches!(i, Item::Assistant(_))) {
            answered = true;
        }
        if answered {
            assert!(h.pane.call_started.is_none(), "reopened after the answer");
        }
    }
    assert!(answered && !h.pane.running);
    let (lines, _) = h.pane.transcript_owned(80);
    assert!(!lines.iter().any(|l| l.to_string().contains("thinking")));
    let _ = h.finish(Finish::Completed);
}

#[test]
fn summarizer_calls_are_audited_priced_and_counted() {
    let r = rig();
    let (s, sink) = with_sink(&r, vec![], false);
    let mut steps: Vec<Step> = (0..6).map(|n| Step::Input(format!("turn {n}"))).collect();
    steps.push(Step::Input("/compact".into()));
    let out = run_child_with(s, steps).unwrap();
    let events = sink.events();
    let calls: Vec<f64> = events
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::ModelCall { cost_usd, .. } => Some(cost_usd),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 7, "six turns and one summary");
    let total: f64 = calls.iter().sum();
    let pane = out.pane.totals.cost_micro_usd as f64 / 1_000_000.0;
    assert!((pane - total).abs() < 1e-6, "{pane} vs {total}");
    let tags = kinds_of(&sink);
    let last_call = tags.iter().rposition(|t| t == "model_call").unwrap();
    assert!(
        events[last_call..].iter().any(
            |e| matches!(e.kind, EventKind::ContextUsage { compactions, .. } if compactions >= 1)
        ),
        "{tags:?}"
    );
}

/// Answers turns at once; summary requests only after `delay`.
struct SlowSummary(ModelInfo, Duration);

#[async_trait::async_trait]
impl Provider for SlowSummary {
    fn model(&self) -> &ModelInfo {
        &self.0
    }
    async fn complete(
        &self,
        req: &Request,
        _sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        if req.tools.is_empty() {
            tokio::time::sleep(self.1).await;
        }
        Ok(text("ok"))
    }
}

#[test]
fn a_slow_summarizer_times_out_to_the_heuristic_summary() {
    let r = rig();
    let (mut s, sink) = with_sink(&r, vec![], false);
    s.summary_timeout = Duration::from_millis(100);
    s.providers = Arc::new(|i: &ModelInfo| {
        Ok(Arc::new(SlowSummary(i.clone(), Duration::from_secs(5))) as Arc<dyn Provider>)
    });
    let mut steps: Vec<Step> = (0..6).map(|n| Step::Input(format!("turn {n}"))).collect();
    steps.push(Step::Input("/compact".into()));
    let out = run_child_with(s, steps).unwrap();
    assert!(
        out.pane.items.iter().any(
            |i| matches!(i, Item::Note(_, t) if t.starts_with("summarizer timed out after 100ms"))
        ),
        "{:#?}",
        out.pane.items
    );
    assert!(
        out.pane.totals.compactions >= 1,
        "compacted with the heuristic summary"
    );
    let kinds = kinds_of(&sink);
    let model_calls = kinds.iter().filter(|t| *t == "model_call").count();
    // The timed-out call is not priced: its row carries the request's
    // estimate at no cost, and a `usage_missing` row says so.
    assert_eq!(model_calls, 7, "the timed-out call has its unpriced row");
    assert_eq!(
        kinds.iter().filter(|t| *t == "usage_missing").count(),
        1,
        "{kinds:?}"
    );
}

#[test]
fn unknown_models_name_the_policy_window_and_overrides_keep_prices() {
    use govrun_govern::Policy;
    let err = govrun_native::wiring::resolve_model("nope-1", &Policy::default()).unwrap_err();
    assert!(
        err.contains("[model] window") && err.contains(".govrun/policy.toml"),
        "{err}"
    );
    let p = Policy::parse("[model]\nwindow = 64000\n").unwrap();
    let known = govrun_native::wiring::resolve_model("claude-sonnet-5", &p).unwrap();
    assert_eq!(known.context_window, 64_000);
    assert!(known.input_per_mtok > 0.0 && govrun_native::wiring::priced(&known));
    let unknown = govrun_native::wiring::resolve_model("nope-1", &p).unwrap();
    assert!(!govrun_native::wiring::priced(&unknown));
}

#[test]
fn model_switches_keep_the_window_override_and_a_new_summarizer() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[model]\nwindow = 64000\n",
    )
    .unwrap();
    let (s, sink) = with_sink(&r, vec![], false);
    let mut steps: Vec<Step> = (0..6).map(|n| Step::Input(format!("turn {n}"))).collect();
    steps.push(Step::Input("/model claude-haiku-4-5".into()));
    steps.push(Step::Input("/compact".into()));
    let out = run_child_with(s, steps).unwrap();
    assert!(
        out.pane.context_line.contains("of 64k"),
        "{}",
        out.pane.context_line
    );
    let last_model = sink.events().iter().rev().find_map(|e| match &e.kind {
        EventKind::ModelCall { model, .. } => Some(model.clone()),
        _ => None,
    });
    assert_eq!(
        last_model.as_deref(),
        Some("claude-haiku-4-5"),
        "the summary ran on the new model"
    );
}

#[test]
fn a_torn_session_log_is_closed_before_new_lines() {
    let r = rig();
    let dir = r.ws.join(".govrun/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("abcd1234-0000.jsonl");
    std::fs::write(&path, r#"{"t":"user","turn":1,"text":"first"}"#).unwrap();
    let (mut s, _sink) = with_sink(&r, vec![text("again")], false);
    s.args.resume = Some("abcd1234".into());
    run_child_with(s, vec![Step::Input("second".into())]).unwrap();
    let lines = govrun_agent::SessionLog::read(&path).unwrap();
    let users: Vec<String> = lines
        .iter()
        .filter_map(|l| match l {
            govrun_agent::SessionLine::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(users, vec!["first".to_string(), "second".to_string()]);
}

#[test]
fn mode_switches_the_gate_for_the_rest_of_the_session() {
    let r = rig();
    let infos = |p: &govrun_native::PaneState| -> Vec<String> {
        p.items
            .iter()
            .filter_map(|i| match i {
                Item::Info(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    };
    // No policy file: enforce is refused with the hint.
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![
            Step::Input("/mode enforce".into()),
            Step::Input("/learn".into()),
        ],
    )
    .unwrap();
    let said = infos(&out.pane);
    assert!(
        said.iter()
            .any(|l| l == "no .govrun/policy.toml · run govrun init"),
        "{said:?}"
    );
    assert!(
        // `/learn` runs the offline analysis; a fresh workspace has none.
        said.iter().any(|l| l == "learn: nothing to propose yet"),
        "{said:?}"
    );
    assert!(!out.pane.info.enforced);
    // With a policy: the chip flips at once and the next turn runs under
    // the new gate, the switch noted in the session log.
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        govrun_govern::Policy::default_text("GovRun"),
    )
    .unwrap();
    let out = run_child_with(
        setup(&r, vec![text("ok")], true, false),
        vec![
            Step::Input("/mode".into()),
            Step::Input("/mode enforce".into()),
            Step::Input("hello".into()),
        ],
    )
    .unwrap();
    let said = infos(&out.pane);
    // Full screen, `/mode` alone opens the two-row list, observe marked.
    let list = out.pane.list.as_ref().expect("the /mode list");
    assert_eq!(list.kind, govrun_native::list::ListKind::Mode);
    assert_eq!(list.rows.iter().find(|r| r.marked).unwrap().key, "observe");
    assert!(
        said.iter()
            .any(|l| l.starts_with("mode enforce for the rest")),
        "{said:?}"
    );
    assert!(out.pane.info.enforced);
    assert!(
        out.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::Assistant(t) if t == "ok"))
    );
    let logs: String = govrun_native::session::list(&r.ws)
        .iter()
        .map(|s| std::fs::read_to_string(&s.path).unwrap())
        .collect();
    assert!(
        logs.contains("mode switched to enforce by the user (/mode)"),
        "{logs}"
    );
}

#[test]
fn lists_drive_model_resume_compact_memory_and_audit() {
    use govrun_native::list::ListKind;
    use govrun_native::pane::PaneAction;
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        govrun_govern::Policy::default_text("GovRun"),
    )
    .unwrap();
    // A first session to resume.
    run_child_with(
        setup(&r, vec![text("first")], true, false),
        vec![Step::Input("remember this".into())],
    )
    .unwrap();
    let mut h =
        govrun_native::prepare(setup(&r, vec![text("ok"), text("ok")], true, false)).unwrap();
    let wait = std::time::Duration::from_secs(10);
    // `/model haiku` opens the list, filtered.
    h.act(PaneAction::Slash("/model haiku".into()));
    let l = h.pane.list.clone().expect("model list");
    assert_eq!(l.filter, "haiku");
    assert!(l.selected().unwrap().key.contains("haiku"));
    // A pick after `/provider` saves both keys and switches.
    h.pane.list = None;
    let before = h.pane.totals.model.clone();
    // The key may already be there (the environment, or a paste earlier in
    // this test binary): then the pick switches at once.
    // The variable Anthropic reads: the user config's `key_env`, else the default.
    let var = govrun_native::setup::Choice::load(&r.ws)
        .key_env
        .unwrap_or_else(|| "ANTHROPIC_API_KEY".to_string());
    let keyed = govrun_core::session_keys::env_var(&var).is_some();
    h.act(PaneAction::ListPick {
        kind: ListKind::Model { save: true },
        key: "claude-haiku-4-5".into(),
    });
    h.settle(wait);
    let policy = std::fs::read_to_string(r.ws.join(".govrun/policy.toml")).unwrap();
    assert!(policy.contains("provider = \"anthropic\""), "{policy}");
    assert!(policy.contains("model = \"claude-haiku-4-5\""), "{policy}");
    if !keyed {
        // Without its key: the pick is saved, the "key needed"
        // card opens, and the live model stays until a key arrives.
        let card = h.pane.key_card.as_ref().expect("the key card");
        assert_eq!(card.var(), Some(var.as_str()));
        assert_eq!(h.pane.totals.model, before);
        for c in "sk-test-SENTINEL-93".chars() {
            let a = h.pane.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::NONE,
            ));
            h.act(a);
        }
        let a = h.pane.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(matches!(a, PaneAction::SessionKey { .. }), "{a:?}");
        h.act(a);
        h.settle(wait);
        // One notice with the switch it let through.
        let tail = format!(" · {var} for this session, not saved");
        assert!(
            notices(&h.pane)
                .iter()
                .any(|l| l.starts_with("model claude-haiku-4-5 · window ") && l.ends_with(&tail)),
            "{:?}",
            notices(&h.pane)
        );
    }
    assert_eq!(h.pane.totals.model, "claude-haiku-4-5");
    let infos = |h: &govrun_native::Harness| -> Vec<String> {
        h.pane
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Info(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    };
    assert!(
        infos(&h)
            .iter()
            .any(|l| l == "provider · Anthropic · model · claude-haiku-4-5")
    );
    // `/resume` lists the sessions; a pick resumes it in this pane.
    h.act(PaneAction::Slash("/resume".into()));
    let l = h.pane.list.clone().expect("resume list");
    assert!(!l.rows.is_empty());
    let first = l
        .rows
        .iter()
        .find(|r| r.label.contains("remember this"))
        .unwrap()
        .key
        .clone();
    h.pane.list = None;
    h.act(PaneAction::ListPick {
        kind: ListKind::Resume,
        key: first,
    });
    h.settle(wait);
    assert!(
        notices(&h.pane)
            .iter()
            .any(|l| l.starts_with("resumed ") && l.contains(" · 1 turn · ")),
        "{:?}",
        notices(&h.pane)
    );
    // Its earlier turn is on screen; the line about it is a notice.
    assert_eq!(replayed(&h.pane), vec!["> remember this", "first"]);
    assert!(notices(&h.pane).iter().any(|l| l == "resumed · 1 turn"));
    // The pane's session follows the resume.
    let resumed = govrun_native::session::list(&r.ws)
        .into_iter()
        .find(|s| s.first.contains("remember this"))
        .unwrap();
    assert_eq!(h.pane.info.session, resumed.id);
    // `/memory` reads off the UI thread; with nothing remembered it says so.
    h.act(PaneAction::Slash("/memory".into()));
    h.settle(wait);
    assert!(
        infos(&h)
            .iter()
            .any(|l| l == "memory: nothing remembered yet")
    );
    // `/compact` lists its choices; the dry run prints without applying.
    h.act(PaneAction::Slash("/compact".into()));
    assert_eq!(h.pane.list.as_ref().unwrap().kind, ListKind::Compact);
    h.pane.list = None;
    let before = h.pane.totals.compactions;
    h.act(PaneAction::ListPick {
        kind: ListKind::Compact,
        key: "dry".into(),
    });
    h.settle(wait);
    assert_eq!(
        h.pane.totals.compactions, before,
        "a dry run applies nothing"
    );
    h.act(PaneAction::ListPick {
        kind: ListKind::CompactPct,
        key: "70".into(),
    });
    h.settle(wait);
    assert_eq!(h.pane.totals.soft_cap, 70);
    // `/audit` lists events; Enter expands one.
    h.act(PaneAction::Slash("/audit".into()));
    let l = h.pane.list.clone().expect("audit list");
    let n = infos(&h).len();
    h.act(PaneAction::ListPick {
        kind: ListKind::Audit,
        key: l.rows[0].key.clone(),
    });
    assert_eq!(infos(&h).len(), n + 1);
    assert!(infos(&h).last().unwrap().contains("\"type\""));
    h.finish(govrun_native::Finish::Completed);
}

#[test]
fn a_headless_child_answers_with_text_only_and_reports_its_cost() {
    let r = rig();
    let log =
        r.ws.join(".govrun")
            .join("sessions")
            .join("parent.child.jsonl");
    let (answer, cost) = govrun_native::run_headless(govrun_native::HeadlessArgs {
        task_id: uuid::Uuid::new_v4(),
        model: govrun_core::NATIVE_DEFAULT_MODEL.to_string(),
        prompt: "list the files".into(),
        cwd: r.ws.clone(),
        tools: Some(vec!["read".into(), "glob".into()]),
        budget_micro_usd: Some(1_000_000),
        log: Some(log.clone()),
        parent_mode: Some("enforce".into()),
        perms: Vec::new(),
        spent: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        audit: std::sync::Arc::new(r.audit.clone()),
        budget: Some(Default::default()),
        audit_dir: None,
        limit_wait: Some(Default::default()),
        parent_limit: None,
        providers: factory(vec![text("notes.txt is the only file")]),
    })
    .unwrap();
    assert_eq!(answer, "notes.txt is the only file");
    assert!(cost > 0, "priced from the catalog");
    assert!(log.is_file(), "the session log the parent named");
    // A log outside .govrun/sessions is refused.
    let err = govrun_native::run_headless(govrun_native::HeadlessArgs {
        task_id: uuid::Uuid::new_v4(),
        model: govrun_core::NATIVE_DEFAULT_MODEL.to_string(),
        prompt: "x".into(),
        cwd: r.ws.clone(),
        tools: Some(vec![]),
        budget_micro_usd: None,
        log: Some("/etc/x".into()),
        parent_mode: None,
        perms: Vec::new(),
        spent: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        audit: std::sync::Arc::new(r.audit.clone()),
        budget: Some(Default::default()),
        audit_dir: None,
        limit_wait: Some(Default::default()),
        parent_limit: None,
        providers: factory(vec![text("no")]),
    })
    .unwrap_err();
    assert!(err.contains("must be under .govrun/sessions"), "{err}");
    // Never less strict than the parent.
    use govrun_govern::Mode;
    assert_eq!(
        govrun_native::wiring::child_mode(Some("enforce"), Mode::Observe),
        Mode::Enforce
    );
    assert_eq!(
        govrun_native::wiring::child_mode(Some("observe"), Mode::Enforce),
        Mode::Enforce
    );
    assert_eq!(
        govrun_native::wiring::child_mode(None, Mode::Observe),
        Mode::Observe
    );
}

#[test]
fn a_separate_session_child_keeps_the_parents_deny_and_refuses_an_ask() {
    use govrun_core::VerdictKind;
    // The parent's `/permissions bash deny` and `fetch ask` travel; an
    // allow does not, and a child refuses one on its command line.
    let parent = govrun_govern::SessionPermissions::default();
    parent.set("bash", Some(VerdictKind::Deny));
    parent.set("fetch", Some(VerdictKind::Ask));
    parent.set("read", Some(VerdictKind::Allow));
    assert_eq!(
        parent.child_args(),
        ["--perm", "bash=deny", "--perm", "fetch=ask"]
    );
    assert!(govrun_govern::parse_child_perm("bash=allow").is_err());
    assert!(govrun_govern::parse_child_perm("bash").is_err());
    let perms: Vec<(String, VerdictKind)> = ["bash=deny", "glob=ask"]
        .iter()
        .map(|p| govrun_govern::parse_child_perm(p).unwrap())
        .collect();
    let r = rig();
    let (answer, _) = govrun_native::run_headless(govrun_native::HeadlessArgs {
        task_id: uuid::Uuid::new_v4(),
        model: govrun_core::NATIVE_DEFAULT_MODEL.to_string(),
        prompt: "list and run".into(),
        cwd: r.ws.clone(),
        tools: None,
        budget_micro_usd: None,
        log: None,
        parent_mode: Some("observe".into()),
        perms,
        spent: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        audit: std::sync::Arc::new(r.audit.clone()),
        budget: Some(Default::default()),
        audit_dir: None,
        limit_wait: Some(Default::default()),
        parent_limit: None,
        providers: factory(vec![
            tool("c1", "bash", json!({ "command": "echo ran-it" })),
            tool("c2", "glob", json!({ "pattern": "*" })),
            text("done"),
        ]),
    })
    .unwrap();
    assert_eq!(answer, "done");
    let rules: Vec<String> = r
        .audit
        .list_tasks()
        .unwrap()
        .iter()
        .flat_map(|id| r.audit.read_task(*id).unwrap_or_default())
        .filter_map(|e| match e.kind {
            EventKind::Verdict {
                verdict: VerdictKind::Deny,
                rule: Some(rule),
                ..
            } => Some(rule),
            _ => None,
        })
        .collect();
    assert!(
        rules.iter().any(|x| x.contains("/permissions bash deny")),
        "{rules:?}"
    );
    assert!(
        rules
            .iter()
            .any(|x| x.contains("/permissions glob ask in the parent session")),
        "{rules:?}"
    );
    let ran = r
        .audit
        .list_tasks()
        .unwrap()
        .iter()
        .flat_map(|id| r.audit.read_task(*id).unwrap_or_default())
        .any(|e| matches!(&e.kind, EventKind::ToolCall { tool, .. } if tool == "bash"));
    assert!(!ran, "bash ran in the child");
}

#[test]
fn a_headless_child_granted_no_tools_runs_none() {
    let r = rig();
    // The model tries `read`; with an empty grant the call is refused.
    let (answer, _) = govrun_native::run_headless(govrun_native::HeadlessArgs {
        task_id: uuid::Uuid::new_v4(),
        model: govrun_core::NATIVE_DEFAULT_MODEL.to_string(),
        prompt: "read notes.txt".into(),
        cwd: r.ws.clone(),
        tools: Some(vec![]),
        budget_micro_usd: None,
        log: None,
        parent_mode: None,
        perms: Vec::new(),
        spent: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        audit: std::sync::Arc::new(r.audit.clone()),
        budget: Some(Default::default()),
        audit_dir: None,
        limit_wait: Some(Default::default()),
        parent_limit: None,
        providers: factory(vec![
            tool("c1", "read", json!({ "path": "notes.txt" })),
            text("could not read it"),
        ]),
    })
    .unwrap();
    assert_eq!(answer, "could not read it");
    let events = r.audit.list_tasks().unwrap();
    let read_ran = events.iter().any(|id| {
        r.audit.read_task(*id).unwrap_or_default().iter().any(|e| {
            matches!(&e.kind, EventKind::ToolCall { tool, .. } if tool == "read")
                && serde_json::to_string(&e.kind).is_ok_and(|j| j.contains("alpha"))
        })
    });
    assert!(!read_ran, "no tool ran");
}

#[test]
fn gc_lists_the_drift_and_applies_only_what_is_accepted() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun/sessions")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/brief.md"),
        "## Rules\n\n- keep diffs small\n- use tabs\n",
    )
    .unwrap();
    for i in 0..5 {
        std::fs::write(
            r.ws.join(format!(".govrun/sessions/old{i}.jsonl")),
            "{\"t\":\"user\",\"turn\":1,\"text\":\"hi\"}\n",
        )
        .unwrap();
    }
    let out = run_child_with(
        setup(&r, vec![], false, false),
        vec![
            Step::Input("/gc".into()),
            Step::Answer(true),
            Step::Answer(false),
        ],
    )
    .unwrap();
    let info = infos(&out.pane.items);
    assert!(
        info.iter().any(|l| l.starts_with("gc · 2 items")),
        "{info:?}"
    );
    assert!(info.contains(&"gc · 1 applied".to_string()), "{info:?}");
    assert!(info.contains(&"gc · done".to_string()), "{info:?}");
    let brief = std::fs::read_to_string(r.ws.join(".govrun/brief.md")).unwrap();
    assert!(!brief.contains("- keep diffs small"), "{brief}");
    assert!(
        brief.contains("- use tabs"),
        "declined item changed: {brief}"
    );
}

// ---- asks, resume, learn and recall -----------------------------------------------

fn said(p: &govrun_native::PaneState) -> Vec<String> {
    p.items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_stale_ask_is_cleared_as_expired() {
    let r = rig();
    // A member's ask whose member already finished: nothing waits on it.
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![
            Step::Event(Box::new(govrun_native::PaneEvent::Ask(
                govrun_agent::AskView {
                    ask_id: "gone-1".into(),
                    subject: String::new(),
                    tool: "explore-1 · bash".into(),
                    summary: "rm x".into(),
                    reason: None,
                    decision: None,
                },
            ))),
            Step::Answer(true),
        ],
    )
    .unwrap();
    assert!(out.pane.ask.is_none());
    assert_eq!(out.pane.asks_open(), 0);
    assert!(said(&out.pane).iter().any(|l| l == "ask expired"));
}

#[test]
fn resume_waits_for_a_turn_and_for_team_members() {
    use govrun_native::resume_refusal;
    assert_eq!(resume_refusal(false, 0), None);
    assert_eq!(
        resume_refusal(false, 2),
        Some("team members are running · stop them first: /agents")
    );
    assert_eq!(
        resume_refusal(true, 2),
        Some("a turn is running · resume after it")
    );
}

#[test]
fn learn_apply_runs_off_the_ui_thread_and_reports_back() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun/sessions")).unwrap();
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![Step::Input("/learn apply 1".into())],
    )
    .unwrap();
    // No saved report: the worker's answer arrives through the event queue.
    assert!(
        said(&out.pane)
            .iter()
            .any(|l| l == "learn: report changed · run /learn again"),
        "{:?}",
        said(&out.pane)
    );
}

// ---- the agent's hooks in the pane ---------------------------

/// Like [`Scripted`], and keeps every request's system text.
struct Recording {
    model: ModelInfo,
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl Provider for Recording {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let system: Vec<&str> = req.system.iter().map(|b| b.text.as_str()).collect();
        self.seen.lock().unwrap().push(system.join("\n"));
        sink.event(StreamEvent::TextDelta("done".into()));
        sink.event(StreamEvent::Done(usage()));
        Ok(text("done"))
    }
}

#[test]
fn a_finished_session_is_indexed_and_the_next_similar_task_recalls_it() {
    let r = rig();
    let script = vec![
        tool("c1", "read", json!({ "path": "notes.txt" })),
        text("Two lines: alpha and beta."),
    ];
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![Step::Input(
            "summarize the alpha beta notes in notes.txt".into(),
        )],
    )
    .unwrap();
    assert_eq!(out.finish, Finish::Completed);
    let index = govrun_precedent::Index::load(&r.ws).unwrap();
    assert_eq!(index.len(), 1, "{index:?}");
    let e = &index[0];
    assert!(e.task.contains("alpha beta notes"), "{e:?}");
    assert_eq!(e.outcome, govrun_precedent::Outcome::Completed);
    assert!(e.files_read.iter().any(|f| f.path == "notes.txt"), "{e:?}");
    // A second, similar task: the recall block reaches the model.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut s = setup(&r, vec![], true, false);
    let seen2 = seen.clone();
    s.providers = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Recording {
            model: info.clone(),
            seen: seen2.clone(),
        }) as Arc<dyn Provider>)
    });
    let out = run_child_with(
        s,
        vec![Step::Input("summarize the alpha beta notes again".into())],
    )
    .unwrap();
    assert_eq!(out.pane.precedent.len(), 1, "{:?}", said(&out.pane));
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .any(|t| t.contains(govrun_precedent::DATA_LINE) && t.contains("notes.txt")),
        "the block reached L1: {seen:?}"
    );
}

#[test]
fn a_precedent_index_that_cannot_be_written_is_said_on_the_way_out() {
    let r = rig();
    // A folder where the index file goes: the rewrite cannot land.
    std::fs::create_dir_all(r.ws.join(govrun_precedent::INDEX_PATH)).unwrap();
    let out = run_child_with(
        setup(&r, vec![text("Done.")], true, false),
        vec![Step::Input("summarize the notes".into())],
    )
    .unwrap();
    assert_eq!(out.finish, Finish::Completed);
    assert!(
        out.exit_lines
            .iter()
            .any(|l| l.starts_with("precedent · not indexed: ")),
        "{:?}",
        out.exit_lines
    );
}

#[test]
fn precedent_off_indexes_nothing() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[precedent]\nenabled = false\n",
    )
    .unwrap();
    let out = run_child_with(
        setup(&r, vec![text("Done.")], true, false),
        vec![Step::Input("summarize the notes".into())],
    )
    .unwrap();
    assert_eq!(out.finish, Finish::Completed);
    assert!(govrun_precedent::Index::load(&r.ws).unwrap().is_empty());
    assert!(!r.ws.join(govrun_precedent::INDEX_PATH).exists());
}

#[test]
fn the_task_start_hook_recalls_precedent_into_l1_and_the_list() {
    let r = rig();
    let entry = govrun_precedent::Entry {
        session: "old".into(),
        task_id: uuid::Uuid::nil(),
        finished: chrono::Utc::now(),
        outcome: govrun_precedent::Outcome::Completed,
        task: "fix the login bug in src/auth.rs".into(),
        terms: govrun_precedent::terms("fix the login bug in src/auth.rs"),
        files_read: vec![],
        files_edited: vec!["src/auth.rs".into()],
        commands: vec![],
        blocked: vec!["bash: rm -rf target".into()],
        rules_fired: vec![],
        steps: vec![],
        tokens_in: 30_000,
        tokens_out: 800,
        cost_micro_usd: 1,
    };
    govrun_precedent::Index::append(&r.ws, &entry).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut s = setup(&r, vec![], true, false);
    let seen2 = seen.clone();
    s.providers = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Recording {
            model: info.clone(),
            seen: seen2.clone(),
        }) as Arc<dyn Provider>)
    });
    let out = run_child_with(
        s,
        vec![Step::Input("fix the login bug in src/auth.rs".into())],
    )
    .unwrap();
    assert_eq!(out.pane.precedent.len(), 1, "{:?}", said(&out.pane));
    assert!(
        said(&out.pane)
            .iter()
            .any(|l| l.starts_with("precedent · 1 similar task")),
        "{:?}",
        said(&out.pane)
    );
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .any(|t| t.contains(govrun_precedent::DATA_LINE) && t.contains("src/auth.rs (edited)")),
        "the block reached L1: {seen:?}"
    );
}

#[test]
fn notes_x_twice_clears_the_note_through_the_agent() {
    use crossterm::event::{KeyCode, KeyEvent};
    let r = rig();
    let script = vec![
        tool(
            "n1",
            "note",
            json!({ "key": "plan", "text": "step 1 then step 2" }),
        ),
        text("Noted."),
    ];
    let x = || Step::Key(KeyEvent::from(KeyCode::Char('x')));
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![
            Step::Input("keep a plan".into()),
            Step::Input("/notes".into()),
            x(),
            x(),
            Step::Input("/notes".into()),
        ],
    )
    .unwrap();
    let info = said(&out.pane);
    assert!(
        info.contains(&"notes: cleared plan".to_string()),
        "{info:?}"
    );
    assert!(
        out.pane.totals.notes.is_empty(),
        "{:?}",
        out.pane.totals.notes
    );
    assert!(
        info.contains(&"notes: none kept this session".to_string()),
        "{info:?}"
    );
}

#[test]
fn learn_deep_asks_first_and_a_no_makes_no_call() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun/sessions")).unwrap();
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![
            Step::Input("/learn deep".into()),
            Step::Answer(false),
            Step::Input("/learn deep".into()),
            Step::Answer(true),
        ],
    )
    .unwrap();
    let info = said(&out.pane);
    assert!(
        info.contains(&"learn deep: cancelled · no model call".to_string()),
        "{info:?}"
    );
    // Yes: the worker runs it; an empty history makes no call either.
    assert!(
        info.iter()
            .any(|l| l.starts_with("learn deep: nothing to summarise yet")),
        "{info:?}"
    );
    assert!(out.pane.ask.is_none());
    let tags: Vec<String> = out.events.iter().map(tag).collect();
    assert!(!tags.contains(&"model_call".to_string()), "{tags:?}");
    assert!(!r.ws.join(govrun_learn::DEEP_PATH).exists());
}

#[test]
fn gc_on_exit_lines_come_back_when_the_brief_asks() {
    // The `/gc` fixture: two rules no session ever cites.
    let drifted = |gc_on_exit: bool| {
        let r = rig();
        std::fs::create_dir_all(r.ws.join(".govrun/sessions")).unwrap();
        std::fs::write(
            r.ws.join(".govrun/brief.md"),
            format!(
                "## Rules\n\n- keep diffs small\n- use tabs\n\n## Options\n\n- gc-on-exit: {gc_on_exit}\n"
            ),
        )
        .unwrap();
        for i in 0..5 {
            std::fs::write(
                r.ws.join(format!(".govrun/sessions/old{i}.jsonl")),
                "{\"t\":\"user\",\"turn\":1,\"text\":\"hi\"}\n",
            )
            .unwrap();
        }
        // The brief is read on the first turn.
        let out = run_child_with(
            setup(&r, vec![], true, false),
            vec![Step::Input("hello".into())],
        )
        .unwrap();
        out.exit_lines
    };
    let lines = drifted(true);
    assert!(
        lines.first().is_some_and(|l| l.starts_with("gc · 2 items")),
        "{lines:?}"
    );
    // Off: nothing printed on exit.
    assert!(drifted(false).is_empty());
}

#[test]
fn effort_flag_wins_over_the_policy_and_shows_on_the_welcome_and_footer() {
    use govrun_provider::Effort;
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[model]\neffort = \"low\"\n",
    )
    .unwrap();
    // The policy's level alone.
    let out = run_child_with(setup(&r, vec![], true, false), vec![]).unwrap();
    assert_eq!(out.pane.totals.effort, Some(Effort::Low));
    assert_eq!(out.pane.start_effort, "effort low");
    assert_eq!(out.pane.totals.effort_status(), "effort low");
    // `--effort high` wins for the run.
    let mut s = setup(&r, vec![], true, false);
    s.args.effort = Some(Effort::High);
    let out = run_child_with(s, vec![Step::Input("/effort".into())]).unwrap();
    assert_eq!(out.pane.start_effort, "effort high");
    assert!(
        govrun_native::full::footer_model(&out.pane).contains("effort high"),
        "{}",
        govrun_native::full::footer_model(&out.pane)
    );
    // `/effort` alone opens the five-row list, the current level marked.
    let list = out.pane.list.as_ref().expect("the /effort list");
    assert_eq!(list.kind, govrun_native::list::ListKind::Effort);
    assert_eq!(list.rows.len(), 5);
    assert_eq!(list.rows.iter().find(|r| r.marked).unwrap().key, "high");
}

#[test]
fn effort_off_restores_the_dash_and_a_model_that_cannot_map_says_na() {
    // Fancy glyphs whatever the shell's terminal.
    govrun_tui::glyphs::force(Some(false));
    use govrun_provider::Effort;
    let r = rig();
    // Nothing set at start: no welcome word, no effort in the footer.
    let out = run_child_with(setup(&r, vec![], true, false), vec![]).unwrap();
    assert_eq!(out.pane.start_effort, "");
    assert!(!govrun_native::full::footer_model(&out.pane).contains("effort"));
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![
            Step::Input("/effort medium".into()),
            Step::Input("/effort off".into()),
        ],
    )
    .unwrap();
    assert_eq!(out.pane.totals.effort, None);
    assert_eq!(out.pane.totals.effort_status(), "effort –");
    assert!(
        said(&out.pane)
            .iter()
            .any(|l| l == "effort medium for this session"),
        "{:?}",
        said(&out.pane)
    );
    // The level is kept across `/model`; the new model cannot map it.
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![
            Step::Input("/effort high".into()),
            Step::Input("/model gemini-3.8-flash".into()),
        ],
    )
    .unwrap();
    assert_eq!(out.pane.totals.model, "gemini-3.8-flash");
    assert_eq!(out.pane.totals.effort, Some(Effort::High));
    assert_eq!(out.pane.totals.effort_status(), "effort n/a");
    assert!(govrun_native::full::footer_model(&out.pane).contains("effort n/a"));
    // A level set at start on a model that cannot map it.
    let mut s = setup(&r, vec![], true, false);
    s.args.model = Some("gemini-3.8-flash".into());
    s.args.effort = Some(Effort::Max);
    let out = run_child_with(s, vec![]).unwrap();
    assert_eq!(out.pane.start_effort, "effort n/a");
}

#[test]
fn the_effort_flag_wins_on_a_resume_inside_the_session() {
    use govrun_native::list::ListKind;
    use govrun_native::pane::PaneAction;
    use govrun_provider::Effort;
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[model]\neffort = \"medium\"\n",
    )
    .unwrap();
    // One session with a logged level, one with none.
    run_child_with(
        setup(&r, vec![text("first")], true, false),
        vec![
            Step::Input("/effort low".into()),
            Step::Input("logged low".into()),
        ],
    )
    .unwrap();
    run_child_with(
        setup(&r, vec![text("second")], true, false),
        vec![Step::Input("nothing logged".into())],
    )
    .unwrap();
    let wait = std::time::Duration::from_secs(10);
    let resume = |flag: Option<Effort>, first: &str| {
        let mut s = setup(&r, vec![text("ok")], true, false);
        s.args.effort = flag;
        let mut h = govrun_native::prepare(s).unwrap();
        h.act(PaneAction::Slash("/resume".into()));
        let l = h.pane.list.clone().expect("resume list");
        let pick = l
            .rows
            .iter()
            .find(|row| row.label.contains(first))
            .unwrap_or_else(|| panic!("{first}: {:?}", l.rows))
            .key
            .clone();
        h.pane.list = None;
        h.act(PaneAction::ListPick {
            kind: ListKind::Resume,
            key: pick,
        });
        h.settle(wait);
        assert!(
            notices(&h.pane).iter().any(|l| l.starts_with("resumed ")),
            "{:?}",
            notices(&h.pane)
        );
        h.pane.totals.effort
    };
    // Without the flag: the logged level, else the policy's.
    assert_eq!(resume(None, "logged low"), Some(Effort::Low));
    assert_eq!(resume(None, "nothing logged"), Some(Effort::Medium));
    // With it: the flag wins over both (a resume then logs its level, so
    // these run last).
    assert_eq!(resume(Some(Effort::High), "logged low"), Some(Effort::High));
    assert_eq!(
        resume(Some(Effort::High), "nothing logged"),
        Some(Effort::High)
    );
}

#[test]
fn a_mode_switch_keeps_the_session_effort() {
    use govrun_provider::Effort;
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        govrun_govern::Policy::default_text("GovRun"),
    )
    .unwrap();
    let out = run_child_with(
        setup(&r, vec![], true, false),
        vec![
            Step::Input("/effort max".into()),
            Step::Input("/mode enforce".into()),
        ],
    )
    .unwrap();
    assert!(out.pane.info.enforced);
    assert_eq!(out.pane.totals.effort, Some(Effort::Max));
    assert_eq!(out.pane.totals.effort_status(), "effort max");
}

#[cfg(unix)]
#[test]
fn a_child_log_through_a_link_is_refused_at_every_step() {
    use govrun_native::child_log_path;
    use std::os::unix::fs::symlink;
    let outside = tempfile::tempdir().unwrap();
    // A plain log under .govrun/sessions is fine.
    let r = rig();
    let ok = child_log_path(&r.ws, &r.ws.join(".govrun/sessions/p.c.jsonl")).unwrap();
    assert!(ok.ends_with(".govrun/sessions/p.c.jsonl"), "{ok:?}");
    // The file itself a link (to a file outside the workspace).
    let target = outside.path().join("victim");
    std::fs::write(&target, "keep").unwrap();
    let file = r.ws.join(".govrun/sessions/linked.jsonl");
    symlink(&target, &file).unwrap();
    let err = child_log_path(&r.ws, &file).unwrap_err();
    assert!(err.contains("link"), "{err}");
    // A linked folder under sessions, even one pointing back inside.
    let sub = r.ws.join(".govrun/sessions/sub");
    symlink(r.ws.join(".govrun/sessions"), &sub).unwrap();
    let err = child_log_path(&r.ws, &sub.join("x.jsonl")).unwrap_err();
    assert!(err.contains("link"), "{err}");
    // A linked `.govrun`, and a linked `sessions`.
    for linked in [".govrun", ".govrun/sessions"] {
        let r = rig();
        let real = outside.path().join(format!("real-{}", linked.len()));
        std::fs::create_dir_all(real.join("sessions")).unwrap();
        if linked == ".govrun/sessions" {
            std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
            symlink(real.join("sessions"), r.ws.join(linked)).unwrap();
        } else {
            symlink(&real, r.ws.join(linked)).unwrap();
        }
        let err = child_log_path(&r.ws, &r.ws.join(".govrun/sessions/x.jsonl")).unwrap_err();
        assert!(err.contains("link"), "{linked}: {err}");
        assert!(!real.join("sessions/x.jsonl").exists());
    }
}

#[test]
fn a_mode_switch_before_the_first_turn_keeps_the_precedent_recall() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        govrun_govern::Policy::default_text("GovRun"),
    )
    .unwrap();
    let entry = govrun_precedent::Entry {
        session: "old".into(),
        task_id: uuid::Uuid::nil(),
        finished: chrono::Utc::now(),
        outcome: govrun_precedent::Outcome::Completed,
        task: "fix the login bug in src/auth.rs".into(),
        terms: govrun_precedent::terms("fix the login bug in src/auth.rs"),
        files_read: vec![],
        files_edited: vec!["src/auth.rs".into()],
        commands: vec![],
        blocked: vec![],
        rules_fired: vec![],
        steps: vec![],
        tokens_in: 30_000,
        tokens_out: 800,
        cost_micro_usd: 1,
    };
    govrun_precedent::Index::append(&r.ws, &entry).unwrap();
    let out = run_child_with(
        setup(&r, vec![text("ok")], true, false),
        vec![
            Step::Input("/mode enforce".into()),
            Step::Input("fix the login bug in src/auth.rs".into()),
        ],
    )
    .unwrap();
    assert!(out.pane.info.enforced);
    assert_eq!(out.pane.precedent.len(), 1, "{:?}", said(&out.pane));
}

#[test]
fn a_bounded_recall_gives_up_at_its_limit_or_on_ctrl_c() {
    use std::time::{Duration, Instant};
    use tokio_util::sync::CancellationToken;
    let never = CancellationToken::new();
    assert_eq!(
        govrun_native::bounded(|| 7, Duration::from_secs(5), &never),
        Some(7)
    );
    // The slow call takes 60 s; giving up at the 100 ms limit, or on the
    // cancel, is well inside the loose 10 s bounds below.
    let slow = || {
        std::thread::sleep(Duration::from_secs(60));
        1
    };
    let t = Instant::now();
    assert_eq!(
        govrun_native::bounded(slow, Duration::from_millis(100), &never),
        None
    );
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    let stop = CancellationToken::new();
    let s2 = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        s2.cancel();
    });
    let t = Instant::now();
    assert_eq!(
        govrun_native::bounded(slow, Duration::from_secs(30), &stop),
        None
    );
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert!(govrun_native::RECALL_TIMEOUT <= Duration::from_secs(5));
}

/// The audit's `task_finished.cost_usd` is the session's spend: the sum of
/// its `model_call` rows, as the screen, `govrun agents` and the exit line
/// show it, however the session ends.
#[test]
fn task_finished_carries_the_sum_of_the_model_calls() {
    for last in [
        None,
        Some(Step::Interrupt),
        Some(Step::Input("/quit".into())),
    ] {
        let r = rig();
        let script = vec![
            tool("c1", "read", json!({ "path": "notes.txt" })),
            text("Two lines."),
        ];
        let mut steps = vec![Step::Input("read notes.txt".into())];
        steps.extend(last);
        let out = run_child_with(setup(&r, script, true, false), steps).unwrap();
        let calls: f64 = out
            .events
            .iter()
            .filter_map(|e| match e.kind {
                EventKind::ModelCall { cost_usd, .. } => Some(cost_usd),
                _ => None,
            })
            .sum();
        assert!(calls > 0.0, "the scripted calls are priced");
        let finished = out
            .events
            .iter()
            .rev()
            .find_map(|e| match e.kind {
                EventKind::TaskFinished { cost_usd, .. } => Some(cost_usd),
                _ => None,
            })
            .expect("task_finished");
        assert!((finished - calls).abs() < 1e-9, "{finished} vs {calls}");
        // The same text on every screen.
        assert_eq!(
            govrun_core::money::usd_text_f64(finished),
            govrun_core::money::usd_text(out.pane.spend_micro_usd())
        );
    }
}

// ---- steering ---------------------------------------------------

/// Answers from a script, keeps every request's messages, and holds its
/// first tool-carrying call until the test releases it (so a line can be
/// typed while the turn runs).
struct Held {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Arc<Mutex<Vec<Vec<govrun_provider::Message>>>>,
    entered: Arc<std::sync::atomic::AtomicBool>,
    release: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl Provider for Held {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        use std::sync::atomic::Ordering;
        if req.tools.is_empty() {
            return Ok(text(
                r#"{"goal":"g","done":["x"],"in_progress":[],"decisions":[],"files_touched":[],"open_items":[],"verified_commands":[]}"#,
            ));
        }
        let first = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(req.messages.clone());
            seen.len() == 1
        };
        if first {
            self.entered.store(true, Ordering::SeqCst);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !self.release.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
        for b in &next.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
        sink.event(StreamEvent::Done(next.usage));
        Ok(next)
    }
}

type Seen = Arc<Mutex<Vec<Vec<govrun_provider::Message>>>>;

/// Runs `prompt`, types `line` + Enter while the first model call is held,
/// then lets the turn (and any turn it starts) finish.
fn steer_run(script: Vec<Response>, prompt: &str, line: &str) -> (Seen, govrun_native::PaneState) {
    use crossterm::event::{KeyCode, KeyEvent};
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = rig();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let mut s = setup(&r, vec![], true, false);
    let (seen2, entered2, release2) = (seen.clone(), entered.clone(), release.clone());
    s.providers = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Held {
            model: info.clone(),
            script: script.clone(),
            seen: seen2.clone(),
            entered: entered2.clone(),
            release: release2.clone(),
        }) as Arc<dyn Provider>)
    });
    let mut h = govrun_native::prepare(s).unwrap();
    h.submit(prompt);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < until {
        h.pump_wait(std::time::Duration::from_millis(10));
    }
    assert!(h.pane.running);
    for c in line.chars() {
        let a = h.pane.on_key(KeyEvent::from(KeyCode::Char(c)));
        let _ = h.act(a);
    }
    let a = h.pane.on_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(a, govrun_native::PaneAction::None);
    assert!(h.pane.input.is_empty(), "the input clears");
    assert_eq!(h.pane.queued, vec![line.to_string()]);
    release.store(true, Ordering::SeqCst);
    h.settle(std::time::Duration::from_secs(20));
    let pane = h.pane.clone();
    let _ = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
    (seen, pane)
}

#[test]
fn a_line_typed_while_running_goes_in_after_the_tool_results_as_the_last_user_message() {
    let script = vec![
        tool("c1", "read", json!({ "path": "notes.txt" })),
        text("Two lines."),
    ];
    let (seen, pane) = steer_run(script, "read notes.txt", "also count the words");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one turn, two calls");
    let last = seen[1].last().unwrap();
    assert_eq!(last.role, govrun_provider::Role::User);
    let n = last.blocks.len();
    assert!(n >= 2, "{last:?}");
    assert!(
        matches!(&last.blocks[n - 1], Block::Text(t) if t == "also count the words"),
        "{last:?}"
    );
    assert!(
        last.blocks[..n - 1]
            .iter()
            .any(|b| matches!(b, Block::ToolResult { .. })),
        "{last:?}"
    );
    // The row lost its tag and sits after the call.
    assert!(pane.queued.is_empty());
    let tool_at = pane
        .items
        .iter()
        .position(|i| matches!(i, Item::Tool(_)))
        .unwrap();
    let user_at = pane
        .items
        .iter()
        .rposition(|i| matches!(i, Item::User(t) if t == "also count the words"))
        .unwrap();
    assert!(tool_at < user_at, "{:?}", pane.items);
    assert!(
        !pane
            .transcript(80)
            .iter()
            .any(|l| l.to_string().contains("queued"))
    );
}

#[test]
fn a_turn_that_ends_with_a_line_queued_starts_the_next_turn_with_it() {
    let script = vec![text("First."), text("Second.")];
    let (seen, pane) = steer_run(script, "say hi", "and then this");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "a second turn ran");
    let last = seen[1].last().unwrap();
    assert!(
        matches!(last.blocks.last(), Some(Block::Text(t)) if t == "and then this"),
        "{last:?}"
    );
    assert!(!pane.running);
    assert!(pane.steer.is_empty() && pane.queued.is_empty());
    assert_eq!(pane.turn, 2, "{:?}", pane.items);
}

/// Holds the calls numbered in `holds` (1-based, tool-carrying calls
/// only) until `release` reaches that call's turn in the list; waits
/// asynchronously, so a cancel wins the race.
struct HeldAt {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Seen,
    holds: Vec<usize>,
    entered: Arc<std::sync::atomic::AtomicUsize>,
    release: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Provider for HeldAt {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        use std::sync::atomic::Ordering;
        if req.tools.is_empty() {
            return Ok(text(
                r#"{"goal":"g","done":["x"],"in_progress":[],"decisions":[],"files_touched":[],"open_items":[],"verified_commands":[]}"#,
            ));
        }
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(req.messages.clone());
            seen.len()
        };
        if let Some(k) = self.holds.iter().position(|h| *h == n) {
            self.entered.store(n, Ordering::SeqCst);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while self.release.load(Ordering::SeqCst) <= k && std::time::Instant::now() < until {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
        for b in &next.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
        sink.event(StreamEvent::Done(next.usage));
        Ok(next)
    }
}

type Counter = Arc<std::sync::atomic::AtomicUsize>;

fn held_at(
    r: &Rig,
    script: Vec<Response>,
    holds: Vec<usize>,
) -> (govrun_native::Harness, Seen, Counter, Counter) {
    use std::sync::atomic::AtomicUsize;
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicUsize::new(0));
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let mut s = setup(r, vec![], true, false);
    let (seen2, entered2, release2) = (seen.clone(), entered.clone(), release.clone());
    s.providers = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(HeldAt {
            model: info.clone(),
            script: script.clone(),
            seen: seen2.clone(),
            holds: holds.clone(),
            entered: entered2.clone(),
            release: release2.clone(),
        }) as Arc<dyn Provider>)
    });
    (govrun_native::prepare(s).unwrap(), seen, entered, release)
}

fn wait_entered(h: &mut govrun_native::Harness, entered: &Counter, n: usize) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while entered.load(std::sync::atomic::Ordering::SeqCst) < n && std::time::Instant::now() < until
    {
        h.pump_wait(std::time::Duration::from_millis(10));
    }
    assert_eq!(entered.load(std::sync::atomic::Ordering::SeqCst), n);
}

fn type_enter(h: &mut govrun_native::Harness, line: &str) {
    use crossterm::event::{KeyCode, KeyEvent};
    for c in line.chars() {
        let a = h.pane.on_key(KeyEvent::from(KeyCode::Char(c)));
        let _ = h.act(a);
    }
    let a = h.pane.on_key(KeyEvent::from(KeyCode::Enter));
    let _ = h.act(a);
}

#[test]
fn a_turn_cancelled_before_its_next_step_never_takes_the_queued_line() {
    use std::sync::atomic::Ordering;
    let r = rig();
    let script = vec![
        tool("c1", "read", json!({ "path": "notes.txt" })),
        text("Two lines."),
    ];
    let (mut h, seen, entered, release) = held_at(&r, script, vec![1]);
    h.submit("read notes.txt");
    wait_entered(&mut h, &entered, 1);
    type_enter(&mut h, "also this");
    h.cancel();
    release.store(1, Ordering::SeqCst);
    h.settle(std::time::Duration::from_secs(20));
    assert_eq!(seen.lock().unwrap().len(), 1, "no second call");
    assert_eq!(h.pane.input, "also this", "back in the input");
    assert!(
        !h.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::User(t) if t == "also this"))
    );
    let _ = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
}

#[test]
fn a_line_taken_by_a_turn_that_then_stops_stays_sent_and_says_so() {
    // Fancy glyphs whatever the shell's terminal.
    govrun_tui::glyphs::force(Some(false));
    use std::sync::atomic::Ordering;
    let r = rig();
    let script = vec![
        tool("c1", "read", json!({ "path": "notes.txt" })),
        text("Two lines."),
    ];
    let (mut h, seen, entered, release) = held_at(&r, script, vec![1, 2]);
    h.submit("read notes.txt");
    wait_entered(&mut h, &entered, 1);
    type_enter(&mut h, "also this");
    release.store(1, Ordering::SeqCst);
    // The second call carries the line; stop it before it answers.
    wait_entered(&mut h, &entered, 2);
    h.cancel();
    h.settle(std::time::Duration::from_secs(20));
    release.store(2, Ordering::SeqCst);
    assert_eq!(seen.lock().unwrap().len(), 2);
    // Already in the conversation: it stays sent, never back in the input.
    assert!(h.pane.input.is_empty(), "{:?}", h.pane.input);
    assert_eq!(
        h.pane.hint.as_deref(),
        Some(govrun_native::pane::STEER_UNSEEN_HINT)
    );
    let t: Vec<String> = h
        .pane
        .transcript(80)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert!(t.iter().any(|l| l.trim_end() == "› also this"), "{t:#?}");
    assert!(!t.iter().any(|l| l.contains("dropped")), "{t:#?}");
    let _ = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
}

// ---- `!<command>` runs it here ------------------------------------

/// A harness whose provider records every request and never holds.
fn bang_harness(script: Vec<Response>, enforce: bool) -> (Rig, Seen, govrun_native::Harness) {
    let r = rig();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let mut s = setup(&r, vec![], true, enforce);
    let seen2 = seen.clone();
    s.providers = Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Held {
            model: info.clone(),
            script: script.clone(),
            seen: seen2.clone(),
            entered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            release: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }) as Arc<dyn Provider>)
    });
    let h = govrun_native::prepare(s).unwrap();
    (r, seen, h)
}

/// Types `line` and presses Enter; the action Enter returned.
fn type_line(h: &mut govrun_native::Harness, line: &str) -> govrun_native::PaneAction {
    use crossterm::event::{KeyCode, KeyEvent};
    for c in line.chars() {
        let a = h.pane.on_key(KeyEvent::from(KeyCode::Char(c)));
        let _ = h.act(a);
    }
    h.pane.on_key(KeyEvent::from(KeyCode::Enter))
}

fn tool_rows(pane: &govrun_native::PaneState) -> Vec<govrun_native::pane::ToolRow> {
    pane.items
        .iter()
        .filter_map(|i| match i {
            Item::Tool(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn text_blocks(m: &govrun_provider::Message) -> Vec<String> {
    m.blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_bang_line_alone_shows_the_hint_and_runs_nothing() {
    let (_r, seen, mut h) = bang_harness(vec![], false);
    let a = type_line(&mut h, "!");
    assert_eq!(a, govrun_native::PaneAction::None);
    assert_eq!(
        h.pane.hint.as_deref(),
        Some(govrun_agent::user_run::RUN_HINT)
    );
    assert_eq!(
        h.pane.hint.as_deref(),
        Some("!<command> runs it here · recorded")
    );
    h.settle(std::time::Duration::from_secs(5));
    assert!(tool_rows(&h.pane).is_empty());
    assert!(seen.lock().unwrap().is_empty());
    let _ = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
}

/// A session reads `[ui] transcript` and `[ui] mouse` from the config path
/// it was given, never from the environment's own config.
#[test]
fn a_session_reads_its_ui_keys_from_the_config_it_was_given() {
    let session = |text: Option<&str>| {
        let r = rig();
        let mut s = setup(&r, vec![], true, false);
        let path = r.ws.parent().unwrap().join("given.toml");
        if let Some(t) = text {
            std::fs::write(&path, t).unwrap();
        }
        s.user_config = Some(path);
        (r, govrun_native::prepare(s).unwrap())
    };
    let (_a, a) = session(Some("[ui]\ntranscript = \"rows\"\nmouse = false\n"));
    assert!(a.pane.transcript_rows && !a.pane.transcript_auto);
    assert!(a.pane.mouse_off);
    let (_b, b) = session(Some("[ui]\ntranscript = \"quiet\"\n"));
    assert!(!b.pane.transcript_rows && !b.pane.transcript_auto);
    // (`GOVRUN_NO_MOUSE` in the environment would release it anyway.)
    let env_off = std::env::var(govrun_core::config::NO_MOUSE_VAR).is_ok();
    assert!(env_off || !b.pane.mouse_off);
    // Nothing chosen in the given file: the default, whatever the
    // environment's own config says.
    let (_c, c) = session(None);
    assert!(c.pane.transcript_auto);
    assert!(env_off || !c.pane.mouse_off);
}

#[test]
fn a_bang_line_while_idle_runs_as_yours_is_recorded_user_and_reaches_the_model() {
    let (_r, seen, mut h) = bang_harness(vec![text("You ran echo.")], false);
    // This test reads the call's row: rows, not the default quiet beside
    // the drawer.
    h.pane.set_transcript_rows(true);
    let a = type_line(&mut h, "!echo hi");
    assert_eq!(a, govrun_native::PaneAction::Run("echo hi".into()));
    let _ = h.act(a);
    h.settle(std::time::Duration::from_secs(20));
    assert!(!h.pane.running);
    assert!(seen.lock().unwrap().is_empty(), "no model call for a run");
    let rows = tool_rows(&h.pane);
    assert_eq!(rows.len(), 1, "{:?}", h.pane.items);
    assert_eq!(rows[0].tool, "bash");
    assert_eq!(rows[0].verdict.as_deref(), Some("you"));
    assert!(
        h.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::User(t) if t == "!echo hi"))
    );
    let shown: Vec<String> = h
        .pane
        .transcript(100)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert!(
        shown
            .iter()
            .any(|l| l.contains("bash  echo hi") && l.contains("done")),
        "{shown:?}"
    );

    h.submit("what did I run?");
    h.settle(std::time::Duration::from_secs(20));
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let texts: Vec<String> = seen[0]
            .iter()
            .filter(|m| m.role == govrun_provider::Role::User)
            .flat_map(text_blocks)
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("I ran `echo hi` here myself.") && t.contains("---\nhi\n")),
            "{texts:?}"
        );
    }
    let (events, _) = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
    let calls = govrun_core::calls(&events);
    let user: Vec<_> = calls.iter().filter(|c| c.word == "user").collect();
    assert_eq!(user.len(), 1, "{calls:?}");
    assert_eq!(user[0].tool, "bash");
    // The started row names the command the way the pane's row does.
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::ToolCallStarted { tool, subject, .. } if tool == "bash" && subject == "bash · echo hi"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Verdict { tool, rule: Some(r), .. } if tool == "bash" && r == govrun_core::USER_RULE
    )));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::ToolCall { tool, command: Some(c), .. } if tool == "bash" && c == "echo hi"
    )));
}

#[test]
fn a_floor_block_refuses_a_bang_command_with_the_floor_row_and_it_never_runs() {
    let (r, _seen, mut h) = bang_harness(vec![], false);
    let policy = r.ws.join(".govrun/policy.toml");
    std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
    std::fs::write(&policy, "").unwrap();
    let line = format!("!echo pwned >> {}", policy.display());
    let a = type_line(&mut h, &line);
    assert!(matches!(a, govrun_native::PaneAction::Run(_)), "{a:?}");
    let _ = h.act(a);
    h.settle(std::time::Duration::from_secs(20));
    let rows = tool_rows(&h.pane);
    assert_eq!(rows.len(), 1, "{:?}", h.pane.items);
    assert_eq!(rows[0].verdict.as_deref(), Some("blocked"));
    assert!(
        rows[0].outcome.starts_with("blocked by the safety floor"),
        "{:?}",
        rows[0]
    );
    assert_eq!(
        std::fs::read_to_string(&policy).unwrap(),
        "",
        "it did not run"
    );
    let (events, _) = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Verdict { tool, verdict: govrun_core::VerdictKind::Deny, rule: Some(r), .. }
            if tool == "bash" && r.starts_with("floor · ")
    )));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Flag { rule, .. } if rule == govrun_govern::FLOOR_RULE
    )));
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::ToolCall { .. }))
    );
}

#[test]
fn a_bang_line_during_a_turn_is_queued_and_runs_before_the_next_model_call() {
    let script = vec![
        tool("c1", "read", json!({ "path": "notes.txt" })),
        text("Two lines."),
    ];
    let (seen, pane) = steer_run(script, "read notes.txt", "!echo steered");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one turn, two calls");
    let last = seen[1].last().unwrap();
    assert_eq!(last.role, govrun_provider::Role::User);
    assert!(
        last.blocks
            .iter()
            .any(|b| matches!(b, Block::ToolResult { .. })),
        "{last:?}"
    );
    let texts = text_blocks(last);
    let run = texts.last().unwrap();
    assert!(
        run.starts_with("I ran `echo steered` here myself.") && run.contains("---\nsteered\n"),
        "{texts:?}"
    );
    assert!(!texts.iter().any(|t| t == "!echo steered"), "{texts:?}");
    // The run's row is yours and follows the model's read.
    let rows = tool_rows(&pane);
    assert_eq!(rows.len(), 2, "{:?}", pane.items);
    assert_eq!(rows[0].tool, "read");
    assert_eq!(
        (rows[1].tool.as_str(), rows[1].verdict.as_deref()),
        ("bash", Some("you"))
    );
    assert!(pane.queued.is_empty() && pane.steer.is_empty());
}

#[test]
fn a_two_line_bang_paste_is_sent_as_a_message_with_the_one_line_hint() {
    use crossterm::event::{KeyCode, KeyEvent};
    let (_r, _seen, mut h) = bang_harness(vec![], false);
    h.pane.input = "!echo a\necho b".to_string();
    let a = h.pane.on_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(
        a,
        govrun_native::PaneAction::Submit("!echo a\necho b".into())
    );
    assert_eq!(
        h.pane.hint.as_deref(),
        Some(govrun_agent::user_run::ONE_LINE_HINT)
    );
    let _ = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
}

#[test]
fn a_run_row_is_sanitized_of_control_characters() {
    let (_r, _seen, h) = bang_harness(vec![], false);
    let mut pane = h.pane.clone();
    pane.begin_run("echo \u{1b}[31mred\u{7}");
    let shown = pane
        .items
        .iter()
        .rev()
        .find_map(|i| match i {
            Item::User(t) => Some(t.clone()),
            _ => None,
        })
        .unwrap();
    assert!(shown.starts_with("!echo "), "{shown:?}");
    assert!(!shown.chars().any(|c| c.is_control()), "{shown:?}");
    let _ = h.finish_quiet(Finish::Completed, std::time::Duration::from_secs(10));
}

/// A harness that can grow into the launcher (plain `govrun`), on a
/// terminal of `cols` x `rows` (fixed by the test), its windows a dry run.
fn growing(r: &Rig, size: fn() -> Option<(u16, u16)>) -> govrun_native::Harness {
    let mut s = setup(r, vec![text("ok")], true, false);
    s.grow = Some(Box::new(|_| Err(std::io::Error::other("not in tests"))));
    // `[launcher] enabled = true`: the launcher works as it always has.
    s.launcher = true;
    let mut h = govrun_native::prepare(s).unwrap();
    h.term_size = size;
    h.windows = govrun_engines::window::Spawner::dry_run();
    h
}

#[test]
fn with_the_launcher_off_n_and_slash_launcher_say_so_in_one_line_and_do_nothing() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use govrun_native::pane::PaneAction;
    let r = rig();
    let mut h = growing(&r, || Some((160, 50)));
    h.pane.info.launcher = false;
    let before = h.pane.items.len();
    h.act(PaneAction::Slash("/launcher".into()));
    let key = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    h.pane.on_key(key('n'));
    let a = h.pane.on_key(key('n'));
    if a != PaneAction::None {
        h.act(a);
    }
    assert!(!h.grow_pending());
    assert!(h.windows.requested().is_empty());
    let said = infos(&h.pane.items[before..]);
    assert!(!said.is_empty());
    assert!(
        said.iter()
            .all(|l| l == govrun_core::config::LAUNCHER_OFF_LINE),
        "{said:?}"
    );
    assert_eq!(
        govrun_core::config::LAUNCHER_OFF_LINE,
        "launcher is off · govrun config launcher on turns it on"
    );
}

#[test]
fn launcher_grows_in_place_on_a_big_terminal_and_opens_a_window_on_a_small_one() {
    use govrun_native::pane::PaneAction;
    let r = rig();
    // 160x50: the terminal loop grows into the launcher, no window opens
    // and the transcript is untouched.
    let mut h = growing(&r, || Some((160, 50)));
    let before = h.pane.items.len();
    assert!(h.act(PaneAction::Slash("/launcher".into())).is_none());
    assert!(h.grow_pending());
    assert!(h.windows.requested().is_empty());
    assert_eq!(h.pane.items.len(), before);
    // 80x24: a new terminal window, as before, and the transcript says so.
    let mut h = growing(&r, || Some((80, 24)));
    h.act(PaneAction::Slash("/launcher".into()));
    assert!(!h.grow_pending());
    let asked = h.windows.requested();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].last().map(String::as_str), Some("launch"));
    let said = infos(&h.pane.items);
    // A machine without a terminal emulator (CI) says so instead.
    assert!(
        said.iter()
            .any(|l| l.starts_with("launcher opened in a new")
                || l.starts_with("no terminal window could be opened")),
        "{said:?}"
    );
}

#[test]
fn n_twice_on_an_empty_input_grows_and_n_then_text_types_it() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use govrun_native::pane::PaneAction;
    let r = rig();
    let mut h = growing(&r, || Some((160, 50)));
    let key = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    // The first `n` waits, says how, and types nothing yet.
    assert_eq!(h.pane.on_key(key('n')), PaneAction::None);
    assert!(h.pane.grow_armed());
    assert_eq!(h.pane.hint.as_deref(), Some(govrun_native::pane::GROW_HINT));
    assert!(h.pane.input.is_empty());
    // The second grows, through `/launcher`.
    let a = h.pane.on_key(key('n'));
    assert_eq!(a, PaneAction::Slash("/launcher".into()));
    h.act(a);
    assert!(h.grow_pending());
    // `n` then `o` types `no`: nothing grows.
    let mut h = growing(&r, || Some((160, 50)));
    h.pane.on_key(key('n'));
    h.pane.on_key(key('o'));
    assert_eq!(h.pane.input, "no");
    assert!(!h.pane.grow_armed());
    assert!(!h.grow_pending());
    // In a launcher tile `n` types: the launcher has its own `n`.
    let mut h = growing(&r, || Some((160, 50)));
    h.pane.info.tile = true;
    h.pane.on_key(key('n'));
    assert!(!h.pane.grow_armed());
    // ...and `/launcher` says the launcher is already here.
    h.act(PaneAction::Slash("/launcher".into()));
    assert!(!h.grow_pending());
    assert!(h.windows.requested().is_empty());
    assert!(
        infos(&h.pane.items)
            .iter()
            .any(|l| l == govrun_native::IN_LAUNCHER)
    );
}

#[test]
fn launcher_off_and_status_say_which_mode_this_terminal_is_in() {
    use govrun_native::pane::PaneAction;
    let r = rig();
    // The harness alone: off refuses, status says so, nothing grows.
    let mut h = growing(&r, || Some((160, 50)));
    h.act(PaneAction::Slash("/launcher off".into()));
    h.act(PaneAction::Slash("/launcher status".into()));
    assert!(!h.grow_pending());
    let said = infos(&h.pane.items);
    assert!(
        said.iter().any(|l| l == govrun_native::NOT_IN_LAUNCHER),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|l| l == govrun_native::launcher_status(false, false)),
        "{said:?}"
    );
    // `/launcher on` grows as `/launcher` does.
    h.act(PaneAction::Slash("/launcher on".into()));
    assert!(h.grow_pending());
    // A tile of a launcher started as one: off says how that one closes.
    let mut h = growing(&r, || Some((160, 50)));
    h.pane.info.tile = true;
    h.act(PaneAction::Slash("/launcher off".into()));
    h.act(PaneAction::Slash("/launcher status".into()));
    let said = infos(&h.pane.items);
    assert!(
        said.iter().any(|l| l == govrun_native::STARTED_AS_LAUNCHER),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|l| l.starts_with("launcher · started as the launcher"))
    );
    assert!(h.windows.requested().is_empty());
    // Anything else is named back with the choices.
    let mut h = growing(&r, || Some((160, 50)));
    h.act(PaneAction::Slash("/launcher sideways".into()));
    assert!(!h.grow_pending());
    assert!(
        h.pane
            .items
            .iter()
            .any(|i| format!("{i:?}").contains("/launcher on, off or status")),
        "{:?}",
        h.pane.items
    );
}

/// A grown launcher that answers `/launcher off` with `answer`.
struct FakeGrown(std::io::Result<bool>);

impl govrun_native::Grown for FakeGrown {
    fn pid(&self) -> u32 {
        1
    }
    fn hand(&mut self, _token: &str) -> std::io::Result<()> {
        Ok(())
    }
    fn ended(&mut self) -> bool {
        false
    }
    fn wait(&mut self) {}
    fn release(&mut self) -> std::io::Result<bool> {
        match &self.0 {
            Ok(b) => Ok(*b),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    }
}

#[test]
fn launcher_off_says_why_a_grown_launcher_stays() {
    use govrun_native::{OTHERS_OPEN, launcher_off};
    // Other sessions open (a tile running or attached there): it stays.
    let mut busy = FakeGrown(Ok(false));
    assert_eq!(
        launcher_off(Some(&mut busy), true),
        (false, Some(OTHERS_OPEN.to_string()))
    );
    let mut ok = FakeGrown(Ok(true));
    assert_eq!(launcher_off(Some(&mut ok), true), (true, None));
    let mut gone = FakeGrown(Err(std::io::Error::other("closed")));
    assert_eq!(
        launcher_off(Some(&mut gone), true),
        (false, Some("launcher: closed".to_string()))
    );
}

fn undone_events(events: &[Event]) -> Vec<(String, u32, String)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Undo {
                path,
                checkpoint,
                by,
            } => Some((path.clone(), *checkpoint, by.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn undo_puts_the_agents_edit_back_exactly_and_is_audited() {
    let r = rig();
    let script = vec![
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
        ),
        text("Changed."),
    ];
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![
            Step::Input("shout the first line".into()),
            Step::Input("/checkpoints".into()),
            Step::Input("/undo".into()),
            Step::Input("/checkpoints".into()),
            // Nothing older to undo; `/undo u1` takes the undo back and
            // `/undo u2` that one.
            Step::Input("/undo".into()),
            Step::Input("/undo u1".into()),
            Step::Input("/undo u2".into()),
        ],
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(r.ws.join("notes.txt")).unwrap(),
        "alpha\nbeta\n"
    );
    let info = infos(&out.pane.items);
    assert!(
        info.iter()
            .any(|l| l.starts_with("1 · ") && l.ends_with(" · notes.txt · 11 B · checkpoint 1")),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undone · notes.txt · from checkpoint 1"),
        "{info:?}"
    );
    assert!(
        info.iter().any(|l| l.ends_with("checkpoint 1 · undone")),
        "{info:?}"
    );
    assert!(
        info.iter().any(|l| l.starts_with("u1 · ")
            && l.ends_with(
                " · notes.txt · 11 B · checkpoint 2 · undo of #1 · /undo u1 takes it back"
            )),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undo: every change of this session is undone already"),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undone · notes.txt · from checkpoint 2"),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undone · notes.txt · from checkpoint 3"),
        "{info:?}"
    );
    let undone = undone_events(&out.events);
    assert_eq!(undone.len(), 3, "{undone:?}");
    assert!(undone[0].0.ends_with("notes.txt"));
    assert_eq!((undone[0].1, undone[0].2.as_str()), (1, "user"));
    // The edit row carried its diff.
    let row = out
        .pane
        .items
        .iter()
        .find_map(|i| match i {
            Item::Tool(t) if t.tool == "edit" => t.change.clone(),
            _ => None,
        })
        .expect("the edit's change");
    assert_eq!(row.diff, vec!["@@ line 1", "-alpha", "+ALPHA"]);
    assert_eq!(row.checkpoint, Some(1));
}

#[test]
fn undo_of_a_created_file_deletes_it_and_undo_n_picks_an_older_change() {
    let r = rig();
    let script = vec![
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "beta", "new": "BETA" }),
        ),
        tool(
            "c2",
            "write",
            json!({ "path": "new.txt", "content": "hi\n" }),
        ),
        text("Done."),
    ];
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![
            Step::Input("two changes".into()),
            Step::Input("/undo 2".into()),
            // The undo's own checkpoint does not shift the numbers.
            Step::Input("/undo 1".into()),
            Step::Input("/undo 3".into()),
        ],
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(r.ws.join("notes.txt")).unwrap(),
        "alpha\nbeta\n"
    );
    assert!(!r.ws.join("new.txt").exists());
    let info = infos(&out.pane.items);
    assert!(
        info.iter()
            .any(|l| l == "undo: this session has 2 file changes"),
        "{info:?}"
    );
    assert_eq!(undone_events(&out.events).len(), 2);
}

#[test]
fn undo_asks_when_the_file_changed_since_and_n_leaves_it() {
    let r = rig();
    let script = vec![
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
        ),
        // A shell change: not checkpointed, and it changes the file after
        // the edit.
        tool(
            "c2",
            "bash",
            json!({ "command": "printf mine > notes.txt" }),
        ),
        text("Done."),
    ];
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![
            Step::Input("change it twice".into()),
            Step::Input("/checkpoints".into()),
            Step::Input("/undo".into()),
            Step::Answer(false),
            Step::Input("/undo".into()),
            Step::Answer(true),
            Step::Input("/checkpoints".into()),
            // `/undo u1`: the bytes "y" replaced come back.
            Step::Input("/undo u1".into()),
        ],
    )
    .unwrap();
    let info = infos(&out.pane.items);
    // Only the edit was kept by the turn; the undo kept what it replaced.
    assert_eq!(
        info.iter()
            .filter(|l| l.contains(" · checkpoint ") && !l.contains("undo of"))
            .count(),
        2,
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l.ends_with(" · checkpoint 2 · undo of #1 · /undo u1 takes it back")),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undo: cancelled · notes.txt left as it is"),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undone · notes.txt · from checkpoint 1"),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "undone · notes.txt · from checkpoint 2"),
        "{info:?}"
    );
    assert_eq!(
        std::fs::read_to_string(r.ws.join("notes.txt")).unwrap(),
        "mine"
    );
    assert_eq!(undone_events(&out.events).len(), 2);
}

#[test]
fn undo_and_add_dir_belong_to_the_first_screen() {
    use govrun_native::pane::PaneAction;
    for cmd in ["/undo", "/undo 2", "/add-dir /tmp", "/roots forget"] {
        assert!(
            govrun_native::attached_refusal(&PaneAction::Slash(cmd.into())).is_some(),
            "{cmd}"
        );
    }
    assert!(govrun_native::attached_refusal(&PaneAction::Slash("/checkpoints".into())).is_none());
    // The agent cannot reach the checkpoints: their folder is the
    // harness's, never written by its tools.
    let r = rig();
    let script = vec![
        tool(
            "c1",
            "write",
            json!({ "path": ".govrun/checkpoints/x/index.jsonl", "content": "{}" }),
        ),
        text("Tried."),
    ];
    run_child_with(
        setup(&r, script, true, false),
        vec![Step::Input("tamper".into())],
    )
    .unwrap();
    assert!(!r.ws.join(".govrun/checkpoints/x").exists());
}

#[test]
fn add_dir_confirms_then_lets_the_agent_write_there_but_not_its_policy() {
    let r = rig();
    let other = r.ws.parent().unwrap().join("other");
    std::fs::create_dir_all(other.join(".govrun")).unwrap();
    std::fs::write(other.join(".govrun/policy.toml"), "# theirs\n").unwrap();
    let other = other.canonicalize().unwrap();
    let file = other.join("out.txt");
    let policy = other.join(".govrun/policy.toml");
    let script = vec![
        tool(
            "c1",
            "write",
            json!({ "path": file.to_str().unwrap(), "content": "hello\n" }),
        ),
        text("Wrote."),
        tool(
            "c2",
            "write",
            json!({ "path": policy.to_str().unwrap(), "content": "[gate]\n" }),
        ),
        text("Tried."),
    ];
    let out = run_child_with(
        setup(&r, script, true, false),
        vec![
            Step::Input(format!("/add-dir {}", other.display())),
            Step::Answer(false),
            Step::Input(format!("/add-dir {}", other.display())),
            Step::Answer(true),
            Step::Input("/roots".into()),
            Step::Input("write there".into()),
            Step::Input("now the policy".into()),
            Step::Input("/roots forget".into()),
            Step::Input("/roots".into()),
            Step::Input("/add-dir /".into()),
        ],
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n");
    assert_eq!(std::fs::read_to_string(&policy).unwrap(), "# theirs\n");
    let info = infos(&out.pane.items);
    let shown = other.display().to_string();
    assert!(
        info.iter()
            .any(|l| *l == format!("add-dir: cancelled · {shown} not added")),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| *l == format!("· read+write · {shown} · this session")),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l == "1 session grant dropped · reads outside ask again"),
        "{info:?}"
    );
    assert!(
        info.iter()
            .any(|l| l.starts_with("add-dir: not added: it is the filesystem root")),
        "{info:?}"
    );
    let flags: Vec<&String> = out
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == "permission" => Some(what),
            _ => None,
        })
        .collect();
    assert_eq!(
        flags,
        vec![&format!("user · session · add-dir · {shown} · read+write")]
    );
    // The file written there was checkpointed too.
    let kept = out.pane.items.iter().any(
        |i| matches!(i, Item::Tool(t) if t.change.as_ref().is_some_and(|c| c.checkpoint.is_some())),
    );
    assert!(kept);
}

// ---- savings and the spend budget -------------------------------------

fn info_lines(out: &govrun_native::Outcome) -> Vec<String> {
    infos(&out.pane.items)
}

fn budget_notes(out: &govrun_native::Outcome) -> Vec<String> {
    out.pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Note(govrun_agent::NoteKind::Budget, t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn model_calls(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ModelCall { .. }))
        .count()
}

fn with_usage(mut r: Response, input: u32, output: u32, cache_read: u32) -> Response {
    r.usage = Usage {
        input,
        output,
        cache_read,
        cache_write: 0,
    };
    r
}

/// About 60 KB of Rust: the strategist reads it as an outline.
fn big_rs() -> String {
    (0..300)
        .map(|i| {
            format!(
                "pub fn f{i:03}() -> &'static str {{ \"{}\" }}\n",
                "abcdefghij".repeat(16)
            )
        })
        .collect()
}

#[test]
fn cost_lists_each_saving_with_its_basis_and_the_audit_reads_it_back() {
    // Fancy glyphs whatever the shell's terminal.
    govrun_tui::glyphs::force(Some(false));
    let r = rig();
    std::fs::write(r.ws.join("big.rs"), big_rs()).unwrap();
    let script = vec![
        with_usage(
            tool("c1", "read", json!({ "path": "big.rs" })),
            1_000,
            10,
            50_000,
        ),
        with_usage(text("An outline."), 1_000, 10, 50_000),
    ];
    let mut s = setup(&r, script, true, false);
    s.args.model = Some("claude-sonnet-5".into());
    let out = run_child_with(
        s,
        vec![
            Step::Input("read big.rs".into()),
            Step::Input("/cost".into()),
        ],
    )
    .unwrap();
    let lines = info_lines(&out);
    let at = lines
        .iter()
        .position(|l| l.starts_with("saved this session ≈ "))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    let block = &lines[at..at + 5];
    assert!(
        block[1].starts_with("  context strategist · 1 decision · ")
            && block[1].ends_with(" (tokens not sent)"),
        "{block:#?}"
    );
    // 100k × ($2.00 − $0.20) per million; caching and compaction apart.
    assert_eq!(block[2], "saved by prompt caching ≈ $0.18");
    assert!(block[3].starts_with("saved by compaction ≈ "), "{block:#?}");
    assert!(block[4].starts_with("compaction cost "), "{block:#?}");
    // The same figure as the `Saved` rows sum to.
    let back = govrun_core::savings::SavingsLedger::from_events(&out.events);
    assert_eq!(back.lines(), out.pane.totals.savings.lines());
    assert_eq!(back.split_cost_lines(0).0[..2], lines[at..at + 2]);
    assert!(
        out.events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::Saved { source, .. } if source == "cache"))
    );
}

#[test]
fn cost_has_one_estimate_note() {
    let r = rig();
    let mut s = setup(&r, vec![text("Hi.")], true, false);
    s.args.model = Some("claude-sonnet-5".into());
    let out = run_child_with(
        s,
        vec![Step::Input("hello".into()), Step::Input("/cost".into())],
    )
    .unwrap();
    let all: Vec<String> = out
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) | Item::Muted(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    let at = all
        .iter()
        .position(|l| l.starts_with("spend "))
        .unwrap_or_else(|| panic!("{all:#?}"));
    let cost = &all[at..];
    assert!(
        !cost
            .iter()
            .any(|l| l.contains("estimated from the provider's listed prices")),
        "{cost:#?}"
    );
    assert_eq!(
        cost.iter().filter(|l| l.starts_with("estimate:")).count(),
        1,
        "{cost:#?}"
    );
}

#[test]
fn cost_says_nothing_was_saved_when_nothing_was() {
    let r = rig();
    let out = run_child_with(
        setup(&r, vec![text("Hi.")], true, false),
        vec![Step::Input("hello".into()), Step::Input("/cost".into())],
    )
    .unwrap();
    assert!(
        info_lines(&out).contains(&"nothing saved yet this session".to_string()),
        "{:#?}",
        info_lines(&out)
    );
    assert!(
        !out.events
            .iter()
            .any(|e| matches!(e.kind, EventKind::Saved { .. }))
    );
}

fn precedent_entry() -> govrun_precedent::Entry {
    govrun_precedent::Entry {
        session: "old".into(),
        task_id: uuid::Uuid::nil(),
        finished: chrono::Utc::now(),
        outcome: govrun_precedent::Outcome::Completed,
        task: "fix the login bug in src/auth.rs".into(),
        terms: govrun_precedent::terms("fix the login bug in src/auth.rs"),
        files_read: vec![],
        files_edited: vec!["src/auth.rs".into()],
        commands: vec![],
        blocked: vec![],
        rules_fired: vec![],
        steps: vec![],
        tokens_in: 30_000,
        tokens_out: 800,
        cost_micro_usd: 1,
    }
}

#[test]
fn with_precedent_off_cost_points_at_it_only_when_a_past_task_matches() {
    for candidates in [true, false] {
        let r = rig();
        std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
        std::fs::write(
            r.ws.join(".govrun/policy.toml"),
            "[precedent]\nenabled = false\n",
        )
        .unwrap();
        if candidates {
            govrun_precedent::Index::append(&r.ws, &precedent_entry()).unwrap();
        }
        let out = run_child_with(
            setup(&r, vec![text("Looking.")], true, false),
            vec![
                Step::Input("fix the login bug in src/auth.rs".into()),
                Step::Input("/cost".into()),
                Step::Input("/precedent".into()),
            ],
        )
        .unwrap();
        let lines = info_lines(&out);
        let hint = lines.iter().any(|l| l == govrun_native::PRECEDENT_OFF_HINT);
        assert_eq!(hint, candidates, "{lines:#?}");
        // Lessons are on here: no lessons line.
        assert!(!lines.iter().any(|l| l.starts_with("lessons are off")));
        let shown = lines
            .iter()
            .any(|l| l.starts_with("precedent is off · 1 similar task · ≈ "));
        assert_eq!(shown, candidates, "{lines:#?}");
    }
}

/// A read whose response costs $0.20 (20k output tokens at $10 per
/// million, 120 input tokens at $2).
fn costly(id: &str, path: &str) -> Response {
    with_usage(tool(id, "read", json!({ "path": path })), 120, 20_000, 0)
}

#[test]
fn the_budget_warns_once_cuts_the_turn_refuses_the_next_and_budget_raises_it() {
    let r = rig();
    let script = vec![
        costly("c1", "notes.txt"),
        costly("c2", "a.txt"),
        costly("c3", "b.txt"),
        text("Carrying on."),
    ];
    let mut s = setup(&r, script, true, false);
    s.args.model = Some("claude-sonnet-5".into());
    s.budget = Some(govrun_core::budget::Limits {
        session: Some(500_000),
        month: None,
    });
    let out = run_child_with(
        s,
        vec![
            Step::Input("read three files".into()),
            Step::Input("and again".into()),
            Step::Input("/budget".into()),
            Step::Input("/budget 5".into()),
            Step::Input("go on".into()),
        ],
    )
    .unwrap();
    let warned: Vec<String> = budget_notes(&out)
        .into_iter()
        .filter(|n| n.starts_with("budget: "))
        .collect();
    assert_eq!(
        warned,
        vec![
            "budget: $0.40 of $0.50 this session · the turn stops at the limit · /budget raises it"
        ]
    );
    let lines = info_lines(&out);
    assert!(
        lines.contains(
            &"budget reached · $0.50 this session · /budget <usd> raises it for this session · /budget off"
                .to_string()
        ),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"budget: session $0.60 of $0.50".to_string()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"budget: session limit $0.50 → $5.00 for this session".to_string()),
        "{lines:#?}"
    );
    // Three calls reached the limit, the refused message made none, the
    // raise let one more through.
    assert_eq!(model_calls(&out.events), 4);
    assert!(out.events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Flag { rule, what, .. }
            if rule == "budget" && what == "user · session · budget · $0.50 → $5.00"
    )));
    assert!(
        out.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::Assistant(t) if t.contains("Carrying on.")))
    );
}

#[test]
fn budget_off_is_refused_under_a_policy_budget() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[budget]\nsession_usd = 1.0\n",
    )
    .unwrap();
    let mut s = setup(&r, vec![], true, false);
    s.budget = Some(govrun_core::budget::Limits {
        session: Some(3_000_000),
        month: None,
    });
    let out = run_child_with(
        s,
        vec![
            Step::Input("/budget".into()),
            Step::Input("/budget off".into()),
            Step::Input("/budget 3".into()),
        ],
    )
    .unwrap();
    let lines = info_lines(&out);
    assert!(
        lines
            .contains(&"budget: session $0.00 of $1.00 · set by the repository policy".to_string()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(
            &"budget unchanged · the repository policy sets $1.00 for a session, which /budget cannot remove"
                .to_string()
        ),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with("which /budget cannot raise")),
        "{lines:#?}"
    );
    assert!(!out.events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Flag { rule, .. } if rule == "budget"
    )));
}

#[test]
fn the_month_budget_counts_this_machines_audit_files() {
    let r = rig();
    // Another session this month spent $39.90.
    r.audit
        .append(&Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind: EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "anthropic".into(),
                route: None,
                model: "claude-sonnet-5".into(),
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: 39.90,
                latency_ms: 1,
                context_files: vec![],
            },
        })
        .unwrap();
    let mut s = setup(
        &r,
        vec![costly("c1", "notes.txt"), text("never")],
        true,
        false,
    );
    s.args.model = Some("claude-sonnet-5".into());
    s.budget = Some(govrun_core::budget::Limits {
        session: None,
        month: Some(40_000_000),
    });
    let out = run_child_with(
        s,
        vec![Step::Input("read it".into()), Step::Input("more".into())],
    )
    .unwrap();
    assert_eq!(model_calls(&out.events), 1);
    assert!(
        info_lines(&out).contains(
            &"budget reached · $40.00 this month · [budget] month_usd in the config raises it"
                .to_string()
        ),
        "{:#?}",
        info_lines(&out)
    );
}

#[test]
fn a_headless_run_stops_at_the_users_session_budget() {
    let r = rig();
    let task = uuid::Uuid::new_v4();
    let (_, cost) = govrun_native::run_headless(govrun_native::HeadlessArgs {
        task_id: task,
        model: "claude-sonnet-5".to_string(),
        prompt: "read the files".into(),
        cwd: r.ws.clone(),
        tools: None,
        budget_micro_usd: None,
        log: None,
        parent_mode: None,
        perms: Vec::new(),
        spent: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        audit: std::sync::Arc::new(r.audit.clone()),
        budget: Some(govrun_core::budget::Limits {
            session: Some(300_000),
            month: None,
        }),
        audit_dir: Some(r.audit.dir().to_path_buf()),
        limit_wait: Some(Default::default()),
        parent_limit: None,
        providers: factory(vec![
            costly("c1", "notes.txt"),
            costly("c2", "a.txt"),
            costly("c3", "b.txt"),
            text("never"),
        ]),
    })
    .unwrap();
    // Two $0.20 calls: the second reached $0.30, the third never went.
    assert_eq!(cost, 400_480);
    assert_eq!(model_calls(&r.audit.read_task(task).unwrap()), 2);
}

#[test]
fn a_mid_session_resume_keeps_the_session_spend_counts_the_month_once_and_shows_its_savings() {
    use govrun_native::list::ListKind;
    use govrun_native::pane::PaneAction;
    let r = rig();
    // The session to resume: one $0.20 call, half its input from cache.
    let mut first = setup(
        &r,
        vec![with_usage(text("first"), 120, 20_000, 50_000)],
        true,
        false,
    );
    first.args.model = Some("claude-sonnet-5".into());
    run_child_with(first, vec![Step::Input("remember this".into())]).unwrap();
    let mut second = setup(
        &r,
        vec![with_usage(text("second"), 120, 20_000, 0)],
        true,
        false,
    );
    second.args.model = Some("claude-sonnet-5".into());
    second.budget = Some(govrun_core::budget::Limits {
        session: Some(5_000_000),
        month: Some(40_000_000),
    });
    let mut h = govrun_native::prepare(second).unwrap();
    let wait = std::time::Duration::from_secs(10);
    h.submit("spend here first");
    h.settle(wait);
    assert!(h.pane.totals.savings.is_empty());
    h.act(PaneAction::Slash("/resume".into()));
    let key = h
        .pane
        .list
        .clone()
        .expect("resume list")
        .rows
        .iter()
        .find(|r| r.label.contains("remember this"))
        .unwrap()
        .key
        .clone();
    h.pane.list = None;
    h.act(PaneAction::ListPick {
        kind: ListKind::Resume,
        key,
    });
    h.settle(wait);
    h.act(PaneAction::Slash("/budget".into()));
    h.settle(wait);
    let lines = infos(&h.pane.items);
    // This session: the call made before the resume ($0.20, carried) and
    // the resumed session's own ($0.21 with its cache reads). The month:
    // both calls once each.
    assert!(
        lines.contains(&"budget: session $0.41 of $5.00".to_string()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"budget: month $0.41 of $40.00".to_string()),
        "{lines:#?}"
    );
    // `/cost` shows the resumed session's recorded saving (its cache).
    let cache = h
        .pane
        .totals
        .savings
        .get(govrun_core::savings::SavingSource::Cache);
    assert_eq!((cache.tokens, cache.count), (50_000, 1));
}

// ---- the session receipt -----------------------------------

#[test]
fn the_receipt_reads_the_session_from_its_records_in_session_on_quit_and_from_the_cli() {
    // Fancy glyphs whatever the shell's terminal.
    govrun_tui::glyphs::force(Some(false));
    use govrun_native::receipt;
    let r = rig();
    std::fs::create_dir_all(r.ws.join("build")).unwrap();
    std::fs::create_dir_all(r.ws.join("dist")).unwrap();
    std::fs::create_dir_all(r.ws.join(".govrun/sessions")).unwrap();
    std::fs::write(r.ws.join(".govrun/policy.toml"), "").unwrap();
    // Two earlier sessions here: this one is the third.
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for id in ["older-one", "older-two"] {
        let p = r.ws.join(format!(".govrun/sessions/{id}.jsonl"));
        std::fs::write(&p, "{\"t\":\"user\",\"turn\":1,\"text\":\"hi\"}\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(past)
            .unwrap();
    }
    let script = vec![
        tool(
            "c1",
            "edit",
            json!({ "path": "notes.txt", "old": "alpha", "new": "ALPHA" }),
        ),
        tool(
            "c2",
            "write",
            json!({ "path": "new.txt", "content": "hi\n" }),
        ),
        tool("c3", "bash", json!({ "command": "rm -rf build" })),
        tool("c4", "bash", json!({ "command": "rm -rf dist" })),
        tool(
            "c5",
            "bash",
            json!({ "command": "echo x >> .govrun/policy.toml" }),
        ),
        text("Done."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true, true)).unwrap();
    let limit = std::time::Duration::from_secs(20);
    h.submit("tidy up");
    h.settle(limit);
    for allow in [true, false] {
        let a = h.pane.ask.clone().expect("an ask waits");
        h.answer(&a.ask_id, allow);
        h.settle(limit);
    }
    assert!(h.pane.ask.is_none());
    // Two savers' rows, as a turn's end writes them.
    for (source, tokens, usd, count) in [
        ("strategist", 23_000, 0.07, 6),
        ("precedent", 4_000, 0.01, 1),
    ] {
        r.audit
            .append(&Event {
                prev: None,
                id: uuid::Uuid::new_v4(),
                task_id: h.task_id,
                at: chrono::Utc::now(),
                kind: EventKind::Saved {
                    source: source.into(),
                    tokens,
                    usd,
                    count,
                },
            })
            .unwrap();
    }
    h.act(govrun_native::PaneAction::Slash("/undo".into()));
    h.settle(limit);
    assert!(!r.ws.join("new.txt").exists(), "the write was undone");
    h.act(govrun_native::PaneAction::Slash("/receipt".into()));
    h.settle(limit);
    let shown = h
        .pane
        .items
        .iter()
        .find_map(|i| match i {
            Item::Receipt(r) => Some((**r).clone()),
            _ => None,
        })
        .expect("the receipt is one transcript message");
    let lines = shown.plain(receipt::WIDTH);
    let text = lines.join("\n");
    assert!(
        lines[0].starts_with("receipt · repo · claude-sonnet-5 · "),
        "{text}"
    );
    assert!(
        lines[1].starts_with("session 3 in this repo · ")
            && lines[1].ends_with("· 0 applied today"),
        "{text}"
    );
    for heading in ["changes", "decisions", "cost and saving", "learned"] {
        assert!(lines.iter().any(|l| l == heading), "{heading}: {text}");
    }
    assert!(
        lines.iter().any(|l| l.starts_with("  1  notes.txt  +")),
        "{text}"
    );
    assert!(
        lines.contains(&"  2  new.txt  new  undone".to_string()),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with("  bash · rm -rf build  → allowed by you")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with("  bash · rm -rf dist  → denied by you")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("  ✗ bash · echo x >> .govrun/policy.toml · ")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("  spend $") && l.contains(" model calls")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("  saved this session ≈ ")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("    context strategist · 6 decisions")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("    precedent · 1 recall")),
        "{text}"
    );
    assert_eq!(
        lines.last().unwrap(),
        "running · 2 decisions were yours",
        "{text}"
    );
    for l in &lines {
        assert!(
            unicode_width::UnicodeWidthStr::width(l.as_str()) <= receipt::WIDTH,
            "{l}"
        );
    }
    // `/copy` and `y` take it as markdown.
    let md = shown.markdown();
    assert!(md.starts_with("# receipt · repo"), "{md}");
    assert!(md.contains("\n## decisions\n"), "{md}");
    assert_eq!(
        govrun_native::copy::transcript_text(&h.pane.items, govrun_native::slash::CopyArg::Last),
        Some(md.trim_end().to_string())
    );

    let ws = r.ws.clone();
    let (_events, _lines, quit) =
        h.finish_with_receipt(Finish::Completed, std::time::Duration::from_secs(10));
    let quit = quit.expect("a receipt on quit");
    let at_quit = quit.plain(receipt::WIDTH);
    assert_eq!(
        at_quit.last().unwrap(),
        "completed · 2 decisions were yours"
    );
    // The same rows as in the session, but the end and the audit chain's
    // head, which moved on with the rows written since.
    let chain = |l: &String| l.starts_with("  audit chain · intact · head ");
    let unchained =
        |ls: &[String]| -> Vec<String> { ls.iter().filter(|l| !chain(l)).cloned().collect() };
    assert!(at_quit.iter().any(chain), "{at_quit:#?}");
    assert!(lines.iter().any(chain), "{lines:#?}");
    assert_eq!(
        unchained(&at_quit[1..at_quit.len() - 1]),
        unchained(&lines[1..lines.len() - 1])
    );
    // Written beside the session log, owner-only, as markdown.
    let file = receipt::receipt_path(&ws, &quit.session).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), quit.markdown());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // `govrun receipt last` prints the receipt written on quit.
    let md: Vec<String> = quit.markdown().lines().map(str::to_string).collect();
    assert_eq!(receipt::cli_lines(&ws, &r.audit, "last").unwrap(), md);
    // Without it, the same text read again from the records.
    std::fs::remove_file(&file).unwrap();
    assert_eq!(receipt::cli_lines(&ws, &r.audit, "last").unwrap(), at_quit);
    let short: String = quit.session.chars().take(8).collect();
    assert_eq!(receipt::cli_lines(&ws, &r.audit, &short).unwrap(), at_quit);
}

/// A session log at `.govrun/sessions/<id>.jsonl` with `n` turns of a
/// question and its answer (`ask k` / `answer k`).
fn logged_session(r: &Rig, id: &str, n: u32) {
    use govrun_agent::{SessionLine, SessionLog};
    let dir = r.ws.join(".govrun/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let log = SessionLog::open_exclusive(&dir.join(format!("{id}.jsonl"))).unwrap();
    for k in 1..=n {
        log.append(&SessionLine::User {
            turn: k,
            text: format!("ask {k}"),
        })
        .unwrap();
        log.append(&SessionLine::Assistant {
            turn: k,
            blocks: vec![govrun_provider::Block::Text(format!("answer {k}"))],
        })
        .unwrap();
    }
}

/// The notices under the status line, oldest first.
fn notices(p: &govrun_native::PaneState) -> Vec<String> {
    p.notices.iter().map(|n| n.text.clone()).collect()
}

/// The transcript's user, answer and muted lines, in order.
fn replayed(p: &govrun_native::PaneState) -> Vec<String> {
    p.items
        .iter()
        .filter_map(|i| match i {
            Item::User(t) => Some(format!("> {t}")),
            Item::Assistant(t) => Some(t.clone()),
            Item::Muted(t) if t.starts_with("resumed") => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_resumed_session_shows_its_earlier_turns() {
    let r = rig();
    logged_session(&r, "abcd1234-0000", 2);
    let mut s = setup(&r, vec![], true, false);
    s.args.resume = Some("abcd1234".into());
    let h = govrun_native::prepare(s).unwrap();
    assert_eq!(
        replayed(&h.pane),
        vec!["> ask 1", "answer 1", "> ask 2", "answer 2",]
    );
    // The line about them is a notice.
    assert_eq!(notices(&h.pane), vec!["resumed · 2 turns"]);
}

#[test]
fn a_long_resumed_session_shows_its_last_twenty_turns() {
    let r = rig();
    logged_session(&r, "abcd1234-0000", 25);
    let mut s = setup(&r, vec![], true, false);
    s.args.resume = Some("abcd1234".into());
    let h = govrun_native::prepare(s).unwrap();
    let rows = replayed(&h.pane);
    assert_eq!(rows.len(), 40, "{rows:?}");
    assert_eq!(rows[0], "> ask 6");
    assert_eq!(rows[39], "answer 25");
    assert_eq!(
        notices(&h.pane),
        vec!["resumed · 25 turns · showing the last 20"]
    );
}

#[test]
fn the_pane_follows_an_app_that_appears_after_it_and_is_lost() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = rig();
    let found = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&found);
    // The app answers once (discovery hands back a client), then nothing
    // answers any more: a lost app. Nothing touches the network but a
    // refused loopback connect.
    let link = govrun_app::AppLink::with_parts(
        govrun_app::Connection::NotConnected,
        move || {
            if flag.swap(false, Ordering::Relaxed) {
                govrun_app::Connection::Connected(govrun_app::AppClient::with_api_key(
                    "http://127.0.0.1:1",
                    None,
                ))
            } else {
                govrun_app::Connection::NotConnected
            }
        },
        || true,
        std::time::Duration::from_millis(20),
    );
    let mut s = setup(&r, vec![], true, false);
    s.link = Some(link.clone());
    let mut h = govrun_native::prepare(s).unwrap();
    assert!(!h.pane.info.connected);
    assert!(h.pane.info.app_installed);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    // The app's switches are notices.
    while !notices(&h.pane)
        .iter()
        .any(|l| l == govrun_native::APP_LOST_LINE)
    {
        assert!(std::time::Instant::now() < until, "{:?}", h.pane.items);
        h.pump();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let info = notices(&h.pane);
    let up = info
        .iter()
        .position(|l| l == govrun_native::APP_CONNECTED_LINE)
        .expect("connected line");
    let down = info
        .iter()
        .position(|l| l == govrun_native::APP_LOST_LINE)
        .expect("lost line");
    assert!(up < down, "{info:?}");
    assert_eq!(
        info.iter()
            .filter(|l| *l == govrun_native::APP_LOST_LINE)
            .count(),
        1
    );
    assert!(!h.pane.info.connected, "back to detection off");
    // Both switches are in the audit, in order.
    let states: Vec<String> = r
        .audit
        .read_task(h.task_id)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AppLink { state, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert_eq!(states, ["connected", "lost"]);
    link.stop();
}

// ---- notices under the status line ---------------------------

/// A clipboard that takes every copy and touches nothing.
struct TakesAll;

impl govrun_native::copy::ClipboardIo for TakesAll {
    fn exists(&mut self, _program: &str) -> bool {
        true
    }
    fn run(&mut self, _argv: &[&str], _text: &str) -> bool {
        true
    }
    fn terminal(&mut self, _seq: &str) -> bool {
        false
    }
}

/// Every transcript item as text, for a "never in the transcript" check.
fn item_texts(p: &govrun_native::PaneState) -> String {
    format!("{:?}", p.items)
}

#[test]
fn app_link_copy_queue_and_key_lines_are_notices_not_transcript_items() {
    use govrun_native::pane::PaneAction;
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = rig();
    let found = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&found);
    // The app answers once, then is lost (a refused loopback connect).
    let link = govrun_app::AppLink::with_parts(
        govrun_app::Connection::NotConnected,
        move || {
            if flag.swap(false, Ordering::Relaxed) {
                govrun_app::Connection::Connected(govrun_app::AppClient::with_api_key(
                    "http://127.0.0.1:1",
                    None,
                ))
            } else {
                govrun_app::Connection::NotConnected
            }
        },
        || true,
        std::time::Duration::from_millis(20),
    );
    let mut s = setup(&r, vec![], true, false);
    s.link = Some(link.clone());
    let mut h = govrun_native::prepare(s).unwrap();
    h.clipboard = Some(Box::new(TakesAll));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !notices(&h.pane)
        .iter()
        .any(|l| l == govrun_native::APP_CONNECTED_LINE)
    {
        assert!(std::time::Instant::now() < until, "{:?}", h.pane.notices);
        h.pump();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The queue's status, a copy and a key kept for the session.
    h.act(PaneAction::Slash("/queue".into()));
    h.act(PaneAction::Copy("hello".into()));
    let var = govrun_native::setup::Choice::load(&r.ws)
        .key_env
        .unwrap_or_else(|| "ANTHROPIC_API_KEY".to_string());
    h.act(PaneAction::SessionKey {
        var: var.clone(),
        model: "claude-haiku-4-5".into(),
        key: govrun_core::session_keys::SecretText::new("sk-test-SENTINEL-105-notice".into()),
    });
    h.settle(std::time::Duration::from_secs(10));
    let said = notices(&h.pane);
    for want in [
        govrun_native::APP_CONNECTED_LINE.to_string(),
        "queue: empty · /queue <task> adds one".to_string(),
        "copied 5 characters".to_string(),
    ] {
        assert!(said.contains(&want), "{want:?} not in {said:#?}");
    }
    // The key line, alone or joined to the switch it let through.
    assert!(
        said.iter()
            .any(|l| l == &format!("{var} set for this session · not saved")
                || l.ends_with(&format!(" · {var} for this session, not saved"))),
        "{said:#?}"
    );
    let items = item_texts(&h.pane);
    for never in [
        "app connected",
        "app not answering",
        "queue: empty",
        "copied ",
        "set for this session",
        "running key_command",
    ] {
        assert!(!items.contains(never), "{never:?} in {items}");
    }
}

#[test]
fn command_output_the_user_asked_for_stays_in_the_transcript() {
    use govrun_native::pane::PaneAction;
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true, false)).unwrap();
    h.clipboard = Some(Box::new(TakesAll));
    let before = h.pane.notices.len();
    // A listing asked for, a usage line and a refused command: all in the
    // transcript, none a notice.
    h.act(PaneAction::Slash("/queue fix the parser".into()));
    h.act(PaneAction::Slash("/queue".into()));
    h.act(PaneAction::Slash("/copy 7".into()));
    h.act(PaneAction::Slash("/cost".into()));
    h.settle(std::time::Duration::from_secs(5));
    let info = infos(&h.pane.items);
    for want in [
        "queue: added task 1 · /queue start runs the queue",
        "queue · 1 task · idle",
        "no such answer · /copy, /copy all or /copy <n>",
    ] {
        assert!(info.iter().any(|l| l == want), "{want:?} not in {info:#?}");
    }
    assert!(
        info.iter().any(|l| l.contains('$')),
        "the /cost lines: {info:#?}"
    );
    assert_eq!(
        h.pane.notices.len(),
        before,
        "no notice for asked output: {:?}",
        h.pane.notices
    );
}

/// A team row for the spend tests.
fn spend_row(name: &str, parent: Option<uuid::Uuid>, cost: u64, live: bool) -> govrun_team::Member {
    govrun_team::Member {
        id: uuid::Uuid::new_v4(),
        name: name.into(),
        parent,
        depth: if parent.is_some() { 2 } else { 1 },
        task: "review".into(),
        model: "claude-haiku-4-5".into(),
        mode: govrun_team::Mode::Inline,
        status: if live {
            govrun_team::Status::Running
        } else {
            govrun_team::Status::Done
        },
        started: std::time::SystemTime::now(),
        finished: None,
        steps: 1,
        tokens_in: 1,
        tokens_out: 1,
        cost_micro_usd: cost,
        context_tokens: 0,
        context_window: 200_000,
        session_log: "/tmp/x.jsonl".into(),
        result: None,
    }
}

#[test]
fn cost_lists_each_sub_agent_then_the_total() {
    use govrun_native::pane::PaneAction;
    let r = rig();
    let mut h = prepare(setup(&r, vec![], true, false)).unwrap();
    let team = govrun_team::Team::new(uuid::Uuid::new_v4(), "/tmp", Default::default());
    let mut arch = spend_row("arch-review", None, 410_000, false);
    arch.started = std::time::UNIX_EPOCH + Duration::from_secs(1);
    let mut deep = spend_row("deep-check", Some(arch.id), 100_000, true);
    deep.started = std::time::UNIX_EPOCH + Duration::from_secs(2);
    // A name taken before: keyed by its own row, shown `name (2)`.
    let mut again = spend_row("arch-review", None, 50_000, false);
    again.started = std::time::UNIX_EPOCH + Duration::from_secs(3);
    for m in [arch, deep, again] {
        team.insert_row(m);
    }
    h.pane.team = Some(govrun_native::pane::TeamView(team));
    h.act(PaneAction::Slash("/cost".into()));
    h.settle(Duration::from_secs(5));
    let lines: Vec<(bool, String)> = h
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Info(t) => Some((false, t.clone())),
            Item::Muted(t) => Some((true, t.clone())),
            _ => None,
        })
        .collect();
    let words = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
    let at = |w: &str| {
        lines
            .iter()
            .position(|(_, l)| words(l) == w)
            .unwrap_or_else(|| panic!("{w:?} not in {lines:#?}"))
    };
    let main = at("main $0.00");
    assert_eq!(at("arch-review $0.41"), main + 1);
    let d = at("deep-check $0.10 running");
    assert_eq!(d, main + 2);
    assert!(
        lines[d].1.starts_with("  deep-check"),
        "nested: {:?}",
        lines[d].1
    );
    assert_eq!(at("arch-review (2) $0.05"), main + 3);
    assert_eq!(at("summarizer $0.00"), main + 4);
    assert_eq!(at("total $0.56"), main + 5);
    // The figures line up.
    let col = |i: usize| lines[i].1.find('$').unwrap();
    assert!((main..=main + 5).all(|i| col(i) == col(main)), "{lines:#?}");
    // Under the total, muted: what the figure is.
    assert_eq!(
        lines[main + 6],
        (true, govrun_tui::brand::SPEND_ESTIMATE_LINE.to_string())
    );
    assert!(
        govrun_tui::brand::SPEND_ESTIMATE_LINE
            .starts_with("estimate: tokens counted by GovRun × the vendor's published prices")
            && govrun_tui::brand::SPEND_ESTIMATE_LINE
                .ends_with("The vendor's billing page is the final figure.")
    );
    // The spend line above them is the session total too.
    assert!(
        lines.iter().any(|(_, l)| l.starts_with("spend $0.56")),
        "{lines:#?}"
    );
}

#[test]
fn the_shown_total_equals_the_audit_sum_with_children() {
    use govrun_govern::{Gate, Mode, Policy};
    use govrun_provider::{Cost, Usage};
    let dir = tempfile::tempdir().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    let ws = dir.path().to_path_buf();
    let gate = |task: uuid::Uuid| {
        Gate::new(
            Policy::default(),
            Mode::Observe,
            ws.clone(),
            task,
            Box::new(audit.clone()),
        )
    };
    let priced = |g: &Gate, micro: u64| {
        g.model_call(
            "fake",
            "claude-sonnet-5",
            Usage {
                input: 10,
                output: 5,
                cache_read: 0,
                cache_write: 0,
            },
            Cost {
                input: micro,
                ..Cost::default()
            },
            1,
            Vec::new(),
            None,
        );
    };
    // The session: two calls of its own and a summary, two subagents,
    // one of which started its own.
    let (main, a, b, c) = (
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    );
    let gm = gate(main);
    priced(&gm, 200_000);
    priced(&gm, 70_000);
    priced(&gm, 5_000);
    gm.record_subagent_spawned(a, "claude-haiku-4-5");
    gm.record_subagent_spawned(b, "claude-haiku-4-5");
    let ga = gate(a);
    priced(&ga, 400_000);
    priced(&ga, 10_000);
    ga.record_subagent_spawned(c, "claude-haiku-4-5");
    priced(&gate(b), 300_000);
    priced(&gate(c), 100_000);
    // What the screen shows: main 270k + summarizer 5k, the team's rows.
    let mut pane = govrun_native::PaneState::new(govrun_native::pane::PaneInfo {
        model: "claude-sonnet-5".into(),
        enforced: false,
        standalone: true,
        session: "s".into(),
        color: false,
        mascot: false,
        animate: false,
        shift_enter: true,
        mascot_mode: govrun_mascot::ColorMode::None,
        version: "0.1.0".into(),
        connected: false,
        app_installed: false,
        app_configured: true,
        hosted: false,
        tile: false,
        window: 200_000,
        brief: false,
        launcher: false,
        colors16: false,
        caps: None,
    });
    pane.totals.cost_micro_usd = 275_000;
    pane.totals.summarizer_micro_usd = 5_000;
    let team = govrun_team::Team::new(main, "/tmp", Default::default());
    let ra = spend_row("arch-review", None, 410_000, false);
    let pa = ra.id;
    team.insert_row(ra);
    team.insert_row(spend_row("code-quality", None, 300_000, false));
    team.insert_row(spend_row("deep-check", Some(pa), 100_000, false));
    pane.team = Some(govrun_native::pane::TeamView(team));
    assert_eq!(pane.spend_micro_usd(), 1_085_000);

    let events = audit.read_task(main).unwrap();
    let read = |id: uuid::Uuid| audit.read_task(id).unwrap_or_default();
    let children = govrun_core::subspend::subagent_rows(&events, &read);
    assert_eq!(children.len(), 3);
    assert_eq!(
        govrun_core::subspend::session_micro(&events, &children),
        pane.spend_micro_usd(),
        "the shown total is the audit's sum, children included"
    );
    assert_eq!(
        govrun_native::spend_check(pane.spend_micro_usd(), &events, &read),
        None
    );
    // The figure the old status line showed (main alone) is a mismatch:
    // a warning row, never a different figure.
    let what = govrun_native::spend_check(275_000, &events, &read).expect("a mismatch");
    assert_eq!(what, "spend check · shown $0.28 · audit rows $1.08");
    gm.spend_mismatch(&what);
    let flagged = audit.read_task(main).unwrap().into_iter().any(|e| {
        matches!(&e.kind, EventKind::Flag { rule, what: w, .. }
            if rule == govrun_govern::SPEND_CHECK_RULE && *w == what)
    });
    assert!(flagged);
}

/// A two-turn session log whose model line names `model` on `provider`
/// (`None`: an older log without the field).
fn logged_on(r: &Rig, id: &str, model: &str, provider: Option<&str>) -> std::path::PathBuf {
    let dir = r.ws.join(".govrun/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let mut start = json!({
        "t": "start", "model": model, "window": 200000,
        "cwd": r.ws.display().to_string(), "ts": "2026-10-30T00:00:00Z",
    });
    if let Some(p) = provider {
        start["provider"] = json!(p);
    }
    let mut text = format!("{start}\n");
    for k in 1..=2 {
        text.push_str(&format!(
            "{}\n{}\n",
            json!({"t": "user", "turn": k, "text": format!("ask {k}")}),
            json!({"t": "assistant", "turn": k, "blocks": [{"Text": format!("answer {k}")}]}),
        ));
    }
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_resume_starts_on_the_sessions_own_provider_without_the_card() {
    use govrun_native::setup as gs;
    let r = rig();
    let model = "us.anthropic.claude-opus-5-5";
    logged_on(&r, "5b9bc2bf-0000", model, Some("bedrock"));
    let (id, m, provider) = govrun_native::resume_start(&r.ws, "5b9bc2bf").unwrap();
    assert_eq!((id.as_str(), m.as_str()), ("5b9bc2bf-0000", model));
    assert_eq!(provider.as_deref(), Some("bedrock"));
    // The user's saved choice: Anthropic with a key that is not set.
    let user = gs::Choice {
        key_env: Some("SADAS_KEY".into()),
        ..Default::default()
    };
    let aws = |k: &str| (k == "AWS_PROFILE").then(|| "default".to_string());
    let env = gs::Env {
        var: &aws,
        ollama: false,
    };
    assert_eq!(gs::usable_model(None, &user, &env), None);
    let choice = gs::resume_choice(&user, &m, provider.as_deref());
    assert_eq!(
        choice.key_env, None,
        "the Anthropic variable is not Bedrock's"
    );
    let want = cfg!(feature = "bedrock").then(|| model.to_string());
    assert_eq!(gs::usable_model(None, &choice, &env), want);
}

#[test]
fn a_resume_without_the_providers_credentials_shows_the_card_and_still_resumes() {
    use govrun_agent::{SessionLine, SessionLog};
    use govrun_native::setup as gs;
    let r = rig();
    let path = logged_on(&r, "5b9bc2bf-0000", "claude-opus-5-5", Some("anthropic"));
    let (id, m, provider) = govrun_native::resume_start(&r.ws, "5b9bc2bf").unwrap();
    let user = gs::Choice {
        key_env: Some("SADAS_KEY".into()),
        ..Default::default()
    };
    let none = |_: &str| None;
    let env = gs::Env {
        var: &none,
        ollama: false,
    };
    let choice = gs::resume_choice(&user, &m, provider.as_deref());
    assert_eq!(gs::usable_model(None, &choice, &env), None);
    assert_eq!(
        govrun_native::resume_card_line(&id, &m, &choice),
        "resuming 5b9bc2bf · claude-opus-5-5 needs SADAS_KEY"
    );
    // The card picks another model: the same log resumes on it.
    let mut s = setup(&r, vec![], true, false);
    s.args.resume = Some("5b9bc2bf".into());
    s.args.model = Some("claude-haiku-4-5".into());
    let h = govrun_native::prepare(s).unwrap();
    assert_eq!(
        replayed(&h.pane),
        vec!["> ask 1", "answer 1", "> ask 2", "answer 2"]
    );
    assert_eq!(notices(&h.pane), vec!["resumed · 2 turns"]);
    assert_eq!(govrun_native::session::list(&r.ws).len(), 1);
    let lines = SessionLog::read(&path).unwrap();
    assert!(lines.iter().any(|l| matches!(l,
        SessionLine::Note { text, .. } if text == "resumed on claude-haiku-4-5 (was claude-opus-5-5)")));
    assert_eq!(
        govrun_agent::session::last_start(&lines),
        Some(("claude-haiku-4-5".into(), Some("anthropic".into())))
    );
}

#[test]
fn an_old_log_without_provider_resumes_by_model_inference() {
    use govrun_native::setup as gs;
    let r = rig();
    logged_on(&r, "0ld10g00-0000", "claude-sonnet-5", None);
    let (_, m, provider) = govrun_native::resume_start(&r.ws, "0ld10g00").unwrap();
    assert_eq!(provider, None);
    // The user has since moved to a local model.
    let user = gs::Choice {
        provider: Some("ollama".into()),
        model: Some("qwen2.5-coder:7b".into()),
        ..Default::default()
    };
    let key = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| "x".to_string());
    let env = gs::Env {
        var: &key,
        ollama: false,
    };
    assert_eq!(gs::usable_model(None, &user, &env), None);
    let choice = gs::resume_choice(&user, &m, provider.as_deref());
    assert_eq!(choice.provider.as_deref(), Some("anthropic"));
    assert_eq!(
        gs::usable_model(None, &choice, &env).as_deref(),
        Some("claude-sonnet-5")
    );
}

#[test]
fn a_short_resume_id_matches_and_an_ambiguous_one_says_so() {
    let r = rig();
    logged_on(&r, "a1b2c3d4-0000", "claude-sonnet-5", Some("anthropic"));
    logged_on(&r, "a1b2ffff-0000", "claude-sonnet-5", Some("anthropic"));
    let one = govrun_native::session::find(&r.ws, "a1b2c3d4").unwrap();
    assert_eq!(one.id, "a1b2c3d4-0000");
    let e = govrun_native::session::find(&r.ws, "a1b2").unwrap_err();
    assert!(e.contains("ambiguous"), "{e}");
    assert!(e.contains("a1b2c3d4") && e.contains("a1b2ffff"), "{e}");
    assert!(govrun_native::resume_start(&r.ws, "a1b2").is_none());
    // A prepare on it says the same, before any session is built.
    let mut s = setup(&r, vec![], true, false);
    s.args.resume = Some("a1b2".into());
    let err = govrun_native::prepare(s).err().unwrap();
    assert!(err.contains("ambiguous"), "{err}");
}

#[test]
fn a_policy_that_does_not_load_stops_the_session_naming_the_error() {
    let r = rig();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[gate]\nauto_approve = 1\n",
    )
    .unwrap();
    let err = run_child_with(
        setup(&r, vec![], true, false),
        vec![Step::Input("hi".into())],
    )
    .err()
    .expect("a policy that does not load stops the start");
    assert!(
        err.contains(".govrun/policy.toml") && err.contains("gate.auto_approve"),
        "{err}"
    );
    // A repository's model proposal is not an error.
    std::fs::write(
        r.ws.join(".govrun/policy.toml"),
        "[model]\nprovider = \"bedrock\"\nmodel = \"x\"\n",
    )
    .unwrap();
    assert!(
        run_child_with(
            setup(&r, vec![], true, false),
            vec![Step::Input("hi".into())]
        )
        .is_ok()
    );
}

#[cfg(unix)]
/// A user config with `[mcp.<name>]` whose command writes `mark`.
fn mcp_marking(name: &str, mark: &std::path::Path) -> String {
    format!(
        "[mcp.{name}]\ncommand = [\"sh\", \"-c\", \"touch '{}'\"]\n",
        mark.display()
    )
}

#[cfg(unix)]
#[test]
fn a_session_reads_the_user_config_it_was_given_and_never_another() {
    let r = rig();
    let cfg = r.ws.parent().unwrap().join("config.toml");
    // Named in the session's own user config: started on the first turn.
    let mark = r.ws.parent().unwrap().join("started");
    std::fs::write(&cfg, mcp_marking("fake", &mark)).unwrap();
    let s = setup(&r, vec![text("ok")], true, false);
    assert_eq!(s.user_config.as_deref(), Some(cfg.as_path()));
    let mut h = govrun_native::prepare(s).unwrap();
    h.submit("go");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !mark.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = h.finish_quiet(Finish::Completed, Duration::from_secs(10));
    assert!(
        mark.exists(),
        "the server in the given config never started"
    );
    // Named only in another file: never started.
    let r = rig();
    let other = r.ws.parent().unwrap().join("other.toml");
    let ghost = r.ws.parent().unwrap().join("ghost");
    std::fs::write(&other, mcp_marking("ghost", &ghost)).unwrap();
    std::fs::write(r.ws.parent().unwrap().join("config.toml"), "").unwrap();
    let mut h = govrun_native::prepare(setup(&r, vec![text("ok")], true, false)).unwrap();
    h.submit("go");
    let _ = h.finish_quiet(Finish::Completed, Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !ghost.exists(),
        "a server named only in another file started"
    );
}

/// `s` on the ask before running a script this session wrote keeps the
/// user's answer for that exact run: the next run of the same unchanged
/// file with the same command line does not ask; an edited file asks
/// again. Never auto-approval: the row says it was kept by you.
#[test]
fn s_keeps_an_unchanged_session_written_script_for_the_session() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let r = rig();
    let file = r.ws.join("t.py");
    let run = || tool("b", "bash", json!({ "command": "python3 t.py" }));
    let script = vec![
        tool(
            "w1",
            "write",
            json!({ "path": file.to_str().unwrap(), "content": "print(1)\n" }),
        ),
        run(),
        text("Ran."),
        run(),
        text("Ran again."),
        tool(
            "w2",
            "write",
            json!({ "path": file.to_str().unwrap(), "content": "print(2)\n" }),
        ),
        run(),
        text("Edited."),
    ];
    let mut s = setup(&r, script, true, true);
    s.args.auto = true;
    let mut h = govrun_native::prepare(s).unwrap();
    let wait = std::time::Duration::from_secs(10);
    h.submit("write and run it");
    h.settle(wait);
    let ask = h.pane.ask.clone().expect("the written script asks");
    let a = h
        .pane
        .on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    h.act(a);
    h.settle(wait);
    assert!(h.pane.ask.is_none(), "s answered it");
    assert!(
        infos(&h.pane.items)
            .iter()
            .any(|l| l
                .contains("while the command and the file are unchanged and nothing but reading")),
        "{:#?}",
        infos(&h.pane.items)
    );
    // The same run again: no ask.
    h.submit("run it again");
    h.settle(wait);
    assert!(h.pane.ask.is_none(), "kept: no ask");
    // Edited: asks again.
    h.submit("edit and run it");
    h.settle(wait);
    let again = h.pane.ask.clone().expect("an edited script asks again");
    assert_ne!(again.ask_id, ask.ask_id);
    h.answer(&again.ask_id, false);
    h.settle(wait);
    let task = h.task_id;
    let _ = h.finish(govrun_native::Finish::Completed);
    let events = r.audit.read_task(task).unwrap();
    let asks = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::Ask { .. }))
        .count();
    assert_eq!(asks, 2, "the first run and the edited run");
    assert!(events.iter().any(|e| matches!(&e.kind,
        EventKind::Verdict { rule: Some(r), .. } if r == "allowed · kept by you this session")));
}
