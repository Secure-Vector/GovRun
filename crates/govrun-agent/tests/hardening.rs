//! The turn loop after an adversarial bug hunt. A resume rebuilds
//! the ledger `/compact` left, the first instruction is never cut, every
//! tool call keeps an id and a name providers accept and pairs with its
//! own result, interrupted calls are charged, a crash keeps the spend, a
//! garbage usage report cannot lock the month, and one session log has one
//! writer.

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use common::*;
use govrun_agent::session::replay;
use govrun_agent::{Agent, SessionLine, StopCause};
use govrun_context::{Budget, CompactOpts, EntryKind, Layer, Ledger, MemSpill};
use govrun_core::EventKind;
use govrun_core::budget::{Limits, SpendBudget, micro_from_usd};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn blob(tag: &str, tokens: u32) -> String {
    let line = format!("{tag} {}", "q".repeat(69 - tag.len()));
    vec![line; (tokens / 20).max(1) as usize].join("\n")
}

fn conversation(l: &Ledger) -> Vec<(Layer, EntryKind, String)> {
    l.entries()
        .iter()
        .filter(|e| {
            matches!(
                e.layer,
                Layer::RollingSummary | Layer::RecentWindow | Layer::LiveToolResults
            )
        })
        .map(|e| (e.layer, e.kind.clone(), e.text.clone()))
        .collect()
}

fn lines(agent: &Agent) -> Vec<SessionLine> {
    agent.session().lines().unwrap()
}

fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

// ---- 1 resume after /compact -------------------------------------------

#[tokio::test]
async fn a_resume_after_compact_rebuilds_the_same_ledger_with_the_first_message() {
    let budget = Budget {
        soft_cap_pct: 95,
        ..Budget::default()
    };
    let rig = Rig::new((1..=8).map(|t| Ok(text(&format!("reply {t}")))).collect());
    let mut agent = rig.agent(Setup {
        budget,
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        ..Setup::default()
    });
    for t in 1..=8 {
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    let first = blob("user1", 3_000);
    let (_, result) = agent.compact(CompactOpts::default()).await;
    assert!(result.folded.is_some());
    let live = conversation(agent.ledger());
    assert!(
        live.iter()
            .any(|(_, k, t)| *k == EntryKind::UserTurn && *t == first),
        "the live /compact keeps the first message"
    );

    let mut fresh = ledger(budget);
    fresh.set_window(100_000);
    replay(&lines(&agent), &mut fresh, &MemSpill::default());
    let replayed = conversation(&fresh);
    assert!(
        replayed
            .iter()
            .any(|(_, k, t)| *k == EntryKind::UserTurn && *t == first),
        "the resume lost the first user message"
    );
    assert_eq!(replayed, live);
}

// ---- 2 the soft cap keeps the first instruction ----------------------------

#[tokio::test]
async fn an_automatic_compaction_keeps_the_first_instruction_word_for_word() {
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        ..Setup::default()
    });
    agent.set_soft_cap(20).unwrap();
    let first = format!(
        "FIRST INSTRUCTION: never touch prod.yaml, always run tests with --locked, and target branch release/2 when you push.\n{}",
        blob("user1", 3_000)
    );
    agent.run_turn(&first, go()).await.unwrap();
    for t in 2..=8 {
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    assert!(agent.compactions() >= 1, "the soft cap never compacted");
    let kept = agent
        .ledger()
        .entries()
        .iter()
        .any(|e| e.kind == EntryKind::UserTurn && e.text == first);
    assert!(kept, "the first instruction was folded");
}

// ---- 3 repeated ids --------------------------------------------------------

fn pairs(req: &Request) -> (Vec<(String, String)>, HashMap<String, String>) {
    let mut uses = Vec::new();
    let mut results = HashMap::new();
    for m in &req.messages {
        for b in &m.blocks {
            match b {
                Block::ToolUse { id, input, name } => {
                    uses.push((id.clone(), format!("{name} {}", input["path"])));
                }
                Block::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    results.insert(tool_use_id.clone(), content.clone());
                }
                Block::Text(_) | Block::Image(_) => {}
            }
        }
    }
    (uses, results)
}

#[tokio::test]
async fn a_reused_call_id_keeps_both_calls_each_with_its_own_result() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("call_gr1", "a.rs")])),
        Ok(text("ok1")),
        Ok(tools("", &[read("call_gr1", "b.rs")])),
        Ok(text("ok2")),
    ]);
    rig.file("a.rs", "OLD CONTENT of a.rs");
    rig.file("b.rs", "NEW CONTENT of b.rs");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("old task", go()).await.unwrap();
    agent.run_turn("new task", go()).await.unwrap();
    let reqs = rig.provider.requests();
    let (uses, results) = pairs(&reqs[3]);
    assert_eq!(uses.len(), 2, "a call was dropped: {uses:?}");
    assert_ne!(uses[0].0, uses[1].0);
    for (id, what) in &uses {
        assert!(valid(id), "{id}");
        let r = results
            .get(id)
            .unwrap_or_else(|| panic!("no result for {id}"));
        let want = if what.contains("a.rs") { "OLD" } else { "NEW" };
        assert!(r.contains(want), "{what} paired with {r:?}");
    }
}

#[tokio::test]
async fn an_old_log_with_a_reused_id_heals_on_replay() {
    let log = vec![
        SessionLine::User {
            turn: 1,
            text: "old task".into(),
        },
        SessionLine::Assistant {
            turn: 1,
            blocks: vec![Block::ToolUse {
                id: "call_gr1".into(),
                name: "read".into(),
                input: json!({"path": "a.rs"}),
            }],
        },
        tool_line(1, "call_gr1", "read", "OLD summary"),
        SessionLine::User {
            turn: 2,
            text: "new task after resume".into(),
        },
        SessionLine::Assistant {
            turn: 2,
            blocks: vec![Block::ToolUse {
                id: "call_gr1".into(),
                name: "repo_browser.open_file".into(),
                input: json!({"path": "b.rs"}),
            }],
        },
        tool_line(2, "call_gr1", "repo_browser.open_file", "NEW summary"),
    ];
    let mut l = ledger(Budget::default());
    replay(&log, &mut l, &MemSpill::default());
    let msgs = govrun_agent::render::messages(&l.assemble());
    let req = Request {
        system: Vec::new(),
        messages: msgs,
        tools: Vec::new(),
        max_output: 1,
        effort: None,
        deadline: None,
    };
    let (uses, results) = pairs(&req);
    assert_eq!(uses.len(), 2, "{uses:?}");
    assert_ne!(uses[0].0, uses[1].0);
    for m in &req.messages {
        for b in &m.blocks {
            if let Block::ToolUse { id, name, .. } = b {
                assert!(valid(id) && valid(name), "{id} {name}");
            }
        }
    }
    assert!(results[&uses[0].0].contains("OLD"));
    assert!(results[&uses[1].0].contains("NEW"));
}

fn tool_line(turn: u32, id: &str, tool: &str, summary: &str) -> SessionLine {
    SessionLine::Tool {
        turn,
        call_id: id.into(),
        tool: tool.into(),
        input: None,
        input_summary: None,
        summary: summary.into(),
        verdict: "allow".into(),
        bytes: 3,
        spill: None,
        tokens_in: None,
        tokens_out: None,
    }
}

// ---- 4 empty or invalid ids and names --------------------------------------

#[tokio::test]
async fn a_call_with_no_id_and_a_bad_name_is_sent_back_valid() {
    let ev = |e: &str, d: &str| format!("event: {e}\ndata: {d}\n\n");
    let mut t = String::new();
    t += &ev("message_start", r#"{"type":"message_start","message":{}}"#);
    t += &ev(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use"}}"#,
    );
    t += &ev(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":0}"#,
    );
    t += &ev(
        "content_block_start",
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"bad id!","name":"repo_browser.open_file"}}"#,
    );
    t += &ev(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":1}"#,
    );
    t += &ev("message_stop", r#"{"type":"message_stop"}"#);
    let mut assembled = govrun_provider::anthropic::assemble_sse(
        t.as_bytes(),
        MODEL,
        &mut govrun_provider::NullSink,
    )
    .unwrap();
    // As a provider that echoes whatever it was given would hand it over.
    if let Block::ToolUse { id, .. } = &mut assembled.blocks[0] {
        id.clear();
    }
    assembled.stop = StopReason::ToolUse;
    let rig = Rig::new(vec![Ok(assembled), Ok(text("ok")), Ok(text("later"))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("go", go()).await.unwrap();
    agent.run_turn("and again", go()).await.unwrap();
    let reqs = rig.provider.requests();
    for req in &reqs[1..] {
        for m in &req.messages {
            for b in &m.blocks {
                match b {
                    Block::ToolUse { id, name, .. } => {
                        assert!(valid(id), "id {id:?}");
                        assert!(valid(name), "name {name:?}");
                    }
                    Block::ToolResult { tool_use_id, .. } => {
                        assert!(valid(tool_use_id), "result id {tool_use_id:?}")
                    }
                    Block::Text(_) | Block::Image(_) => {}
                }
            }
        }
    }
    let (_, results) = pairs(&reqs[1]);
    assert!(
        results
            .values()
            .any(|r| r.contains("unknown tool `repo_browser.open_file`")),
        "{results:?}"
    );
}

// ---- 6 interrupted calls are charged ---------------------------------------

/// Streams `chars` of text on every call, then cancels the turn's token and
/// never answers: an interrupted stream.
struct Interrupted {
    model: ModelInfo,
    chars: usize,
    cancel: Mutex<Option<CancellationToken>>,
}

#[async_trait::async_trait]
impl Provider for Interrupted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }
    async fn complete(
        &self,
        _req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        sink.event(StreamEvent::TextDelta("word ".repeat(self.chars / 5)));
        if let Some(c) = self.cancel.lock().unwrap().take() {
            c.cancel();
        }
        std::future::pending::<()>().await;
        unreachable!()
    }
}

#[tokio::test]
async fn interrupted_streams_are_charged_and_the_budget_stops_the_session() {
    let rig = Rig::new(Vec::new());
    let provider = Arc::new(Interrupted {
        model: govrun_provider::Catalog::bundled()
            .get(MODEL)
            .unwrap()
            .clone(),
        chars: 100_000,
        cancel: Mutex::new(None),
    });
    let mut deps = rig.deps(&Setup::default());
    deps.provider = provider.clone();
    let mut agent = Agent::from_deps(rig.config(), deps).unwrap();
    // Two and a half streams' worth of output: the third crosses it.
    let streamed = {
        use govrun_context::TokenCounter;
        govrun_context::Heuristic.count(&"word ".repeat(provider.chars / 5))
    };
    let one = Usage {
        output: streamed,
        ..Usage::default()
    }
    .cost(&provider.model)
    .total();
    let limit = one * 5 / 2;
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: Some(limit),
            month: None,
        },
        Limits::default(),
        0,
    ));
    for _ in 0..3 {
        let cancel = go();
        *provider.cancel.lock().unwrap() = Some(cancel.clone());
        let r = agent.run_turn("write a long essay", cancel).await.unwrap();
        assert_eq!(r.stop, StopCause::Interrupted);
    }
    assert!(
        agent.session_cost() >= limit,
        "three interrupted streams charged {}",
        agent.session_cost()
    );
    let r = agent.run_turn("one more", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Budget);
}

// ---- 8 a crash keeps the spend ---------------------------------------------

/// Answers from a script, then never answers again (and says so).
struct ThenStall {
    model: ModelInfo,
    script: Mutex<VecDeque<Response>>,
    stalled: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl Provider for ThenStall {
    fn model(&self) -> &ModelInfo {
        &self.model
    }
    async fn complete(
        &self,
        _req: &Request,
        _sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        let next = self.script.lock().unwrap().pop_front();
        match next {
            Some(r) => Ok(r),
            None => {
                self.stalled.notify_one();
                std::future::pending().await
            }
        }
    }
}

#[tokio::test]
async fn a_crash_after_two_calls_keeps_both_on_replay() {
    let rig = Rig::new(Vec::new());
    rig.file("a.rs", "a");
    rig.file("b.rs", "b");
    let mut first = tools("", &[read("r1", "a.rs")]);
    first.usage = usage(100_000);
    let mut second = tools("", &[read("r2", "b.rs")]);
    second.usage = usage(100_000);
    let mut deps = rig.deps(&Setup::default());
    let stalled = Arc::new(tokio::sync::Notify::new());
    deps.provider = Arc::new(ThenStall {
        model: govrun_provider::Catalog::bundled()
            .get(MODEL)
            .unwrap()
            .clone(),
        script: Mutex::new(vec![first, second].into()),
        stalled: stalled.clone(),
    });
    let mut agent = Agent::from_deps(rig.config(), deps).unwrap();
    // The turn is dropped (the crash) once its third call has begun.
    let killed = {
        let turn = agent.run_turn("two reads", go());
        tokio::pin!(turn);
        tokio::select! {
            _ = &mut turn => false,
            r = tokio::time::timeout(std::time::Duration::from_secs(30), stalled.notified()) => {
                r.is_ok()
            }
        }
    };
    assert!(killed, "the turn should still be in its third call");
    let spent = agent.session_cost();
    assert!(spent > 0);
    let mut l = ledger(Budget::default());
    let r = replay(&lines(&agent), &mut l, &MemSpill::default());
    assert_eq!(r.cost, spent, "the replay lost the crashed turn's spend");
}

// ---- 9 a garbage usage report ----------------------------------------------

#[tokio::test]
async fn a_garbage_usage_report_is_clamped_and_cannot_lock_the_month() {
    let mut huge = text("hi");
    huge.usage = Usage {
        input: u32::MAX,
        output: u32::MAX,
        cache_read: 0,
        cache_write: 0,
    };
    let rig = Rig::new(vec![Ok(huge)]);
    let mut agent = rig.agent(Setup::default());
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: None,
            month: micro_from_usd(100.0),
        },
        Limits::default(),
        0,
    ));
    agent.run_turn("hello", go()).await.unwrap();
    let model = agent.model().clone();
    let window = Usage {
        input: model.context_window,
        output: if model.max_output > 0 {
            model.max_output
        } else {
            model.context_window
        },
        cache_read: 0,
        cache_write: 0,
    }
    .cost(&model)
    .total();
    assert!(
        agent.session_cost() <= window,
        "charged {} for one call, more than a full window ({window})",
        agent.session_cost()
    );
    assert_eq!(agent.spend_budget().reached(agent.budget_spent()), None);
    let flagged =
        rig.audit.events().into_iter().any(
            |e| matches!(&e.kind, EventKind::Flag { what, .. } if what.contains("implausible")),
        );
    assert!(flagged, "{:?}", rig.audit.kinds());
}

// ---- 11 one writer per session log -----------------------------------------

const CHILD_LOG: &str = "GOVRUN_AGENT_TEST_CHILD_LOG";

#[tokio::test]
async fn a_second_process_cannot_resume_a_session_that_is_open() {
    if let Ok(path) = std::env::var(CHILD_LOG) {
        let rig = Rig::new(Vec::new());
        let code = match Agent::resume(
            rig.config(),
            rig.deps(&Setup::default()),
            std::path::Path::new(&path),
        )
        .await
        {
            Ok(_) => 10,
            Err(e) if e.to_string().contains("is already open in another govrun") => 20,
            Err(_) => 30,
        };
        std::process::exit(code);
    }
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    let path = agent.session().path().to_path_buf();
    let child = || {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_second_process_cannot_resume_a_session_that_is_open",
                "--test-threads=1",
            ])
            .env(CHILD_LOG, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .code()
    };
    assert_eq!(
        child(),
        Some(20),
        "the second process resumed a live session"
    );
    drop(agent);
    assert_eq!(child(), Some(10), "a closed session resumes");
}

// ---- review: compaction lines a resume must not misread --------------------

fn first_kept(l: &Ledger) -> bool {
    l.entries()
        .iter()
        .any(|e| e.kind == EntryKind::UserTurn && e.text.starts_with("FIRST"))
}

#[test]
fn a_compaction_line_that_folded_nothing_restores_nothing() {
    // A demote-only `/compact` after an earlier fold, as written before:
    // the previous summary, no cutoff, nothing folded.
    let mut log = Vec::new();
    for t in 1..=12u32 {
        log.push(SessionLine::User {
            turn: t,
            text: if t == 1 {
                "FIRST: keep prod.yaml untouched".into()
            } else {
                format!("u{t} {}", "w".repeat(150))
            },
        });
        log.push(SessionLine::Assistant {
            turn: t,
            blocks: vec![Block::Text(format!("a{t}"))],
        });
    }
    log.push(SessionLine::Compaction {
        turn: 12,
        report: json!({"before": 900, "after": 800, "stubs": 2, "spilled": 0, "folded": null}),
        summary: Some(govrun_context::StructuredSummary {
            goal: "an earlier goal".into(),
            ..Default::default()
        }),
        cutoff: None,
        keep_first: false,
    });
    let mut l = ledger(Budget::default());
    replay(&log, &mut l, &MemSpill::default());
    assert!(first_kept(&l), "the replay folded the first message");
    assert_eq!(
        l.entries()
            .iter()
            .filter(|e| e.kind == EntryKind::UserTurn)
            .count(),
        12
    );
}

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// The messages a ledger renders, tool result bodies left out: a resume
/// brings results back as their logged summary lines, by design.
fn rendered(l: &Ledger) -> String {
    let mut msgs = govrun_agent::render::messages(&l.assemble());
    for m in &mut msgs {
        for b in &mut m.blocks {
            if let Block::ToolResult { content, .. } = b {
                content.clear();
            }
        }
    }
    format!("{msgs:?}")
}

/// One random session: turns with and without a read, `/compact` plans
/// with random targets (some only demote), and restarts that replay the
/// log so far and carry on from it.
fn one_session(seed: u64) -> usize {
    let mut demote_only = 0;
    let mut s = seed;
    let budget = Budget {
        window: 3_000,
        ..Budget::default()
    };
    let spill = MemSpill::default();
    let mut live = Ledger::new(budget, govrun_context::Heuristic);
    let mut log: Vec<SessionLine> = Vec::new();
    let turns = 6 + xorshift(&mut s) % 14;
    for t in 1..=turns as u32 {
        live.begin_turn();
        let u = if t == 1 {
            "FIRST: keep prod.yaml untouched".to_string()
        } else {
            format!("u{t} {}", "w".repeat((xorshift(&mut s) % 200) as usize))
        };
        live.push(Layer::RecentWindow, EntryKind::UserTurn, u.clone(), None);
        log.push(SessionLine::User { turn: t, text: u });
        let a = format!("a{t} {}", "y".repeat((xorshift(&mut s) % 200) as usize));
        live.push(
            Layer::RecentWindow,
            EntryKind::AssistantTurn,
            a.clone(),
            None,
        );
        let mut blocks = vec![Block::Text(a)];
        if xorshift(&mut s) % 2 == 0 {
            let id = format!("c{t}");
            let input = json!({"path": format!("f{t}.rs")});
            live.push(
                Layer::RecentWindow,
                EntryKind::ToolCall {
                    tool: "read".into(),
                    call_id: id.clone(),
                },
                govrun_agent::render::canonical(&input),
                None,
            );
            blocks.push(Block::ToolUse {
                id: id.clone(),
                name: "read".into(),
                input,
            });
            log.push(SessionLine::Assistant { turn: t, blocks });
            // Large enough that a stub saves tokens, so some `/compact`
            // plans reach their target by demoting alone.
            let body = format!(
                "read f{t}.rs · {}",
                "z ".repeat((200 + xorshift(&mut s) % 800) as usize)
            );
            live.push_tool_result("read", &id, &body, &spill);
            live.mark_consumed(&id);
            log.push(tool_line(t, &id, "read", &body));
        } else {
            log.push(SessionLine::Assistant { turn: t, blocks });
        }
        match xorshift(&mut s) % 5 {
            0 | 1 => {
                let pct = [10u8, 30, 50, 70, 90][(xorshift(&mut s) % 5) as usize];
                let plan = live.plan_compaction(&CompactOpts {
                    target_pct: Some(pct),
                    ..CompactOpts::default()
                });
                if plan.is_empty() {
                    continue;
                }
                let r = live.apply_plan(&plan, None, &spill).unwrap();
                if r.folded.is_none() && live.summary().is_some() {
                    demote_only += 1;
                }
                log.push(govrun_agent::session::compaction_line(
                    t,
                    &r,
                    false,
                    live.summary(),
                ));
            }
            2 => {
                // A restart: the log so far, replayed, is the session now.
                let mut back = Ledger::new(budget, govrun_context::Heuristic);
                replay(&log, &mut back, &spill);
                assert_eq!(rendered(&back), rendered(&live), "seed {seed} turn {t}");
                live = back;
            }
            _ => {}
        }
    }
    let mut back = Ledger::new(budget, govrun_context::Heuristic);
    replay(&log, &mut back, &spill);
    assert!(
        first_kept(&live),
        "seed {seed}: live lost the first message"
    );
    assert!(
        first_kept(&back),
        "seed {seed}: replay lost the first message"
    );
    assert_eq!(rendered(&back), rendered(&live), "seed {seed}");
    demote_only
}

#[test]
fn random_sessions_replay_to_the_ledger_they_left() {
    let mut demote_only = 0;
    for seed in 1..=300u64 {
        demote_only += one_session(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    }
    assert!(
        demote_only >= 20,
        "only {demote_only} demote-only compactions after a fold"
    );
}

// ---- review: the soft-cap summarizer's spend survives a resume -------------

struct Paid(Arc<std::sync::atomic::AtomicU64>);

impl govrun_context::Summarizer for Paid {
    fn summarize(
        &self,
        entries: &[&govrun_context::Entry],
        prev: Option<&govrun_context::StructuredSummary>,
    ) -> govrun_context::StructuredSummary {
        self.0
            .fetch_add(7_000, std::sync::atomic::Ordering::Relaxed);
        govrun_context::FakeSummarizer::default().summarize(entries, prev)
    }
}

#[tokio::test]
async fn the_soft_cap_summarizers_spend_is_in_the_replayed_cost() {
    let paid = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(100_000)),
        summarizer: Some(Arc::new(Paid(paid.clone()))),
        ..Setup::default()
    });
    let seen = paid.clone();
    agent.set_outside_spend(govrun_agent::OutsideSpend {
        other: Arc::new(move || seen.load(std::sync::atomic::Ordering::Relaxed)),
        children: Arc::new(|| 0),
        reserved: Arc::new(|| 0),
    });
    agent.set_soft_cap(20).unwrap();
    for t in 1..=8 {
        agent
            .run_turn(&blob(&format!("user{t}"), 3_000), go())
            .await
            .unwrap();
    }
    let summarizer = paid.load(std::sync::atomic::Ordering::Relaxed);
    assert!(summarizer > 0, "the summarizer never ran");
    let mut l = ledger(Budget::default());
    let r = replay(&lines(&agent), &mut l, &MemSpill::default());
    assert_eq!(r.cost, agent.session_cost() + summarizer);
}

// ---- review: one writer per session inside one process ----------------------

#[tokio::test]
async fn a_resume_of_a_session_live_in_this_process_is_refused_but_a_rebuild_shares_it() {
    let rig = Rig::new(Vec::new());
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    let path = agent.session().path().to_path_buf();
    let e = Agent::resume(rig.config(), rig.deps(&Setup::default()), &path)
        .await
        .err()
        .expect("a second resume of a live session");
    assert!(e.to_string().contains("is already open"), "{e}");
    let rebuilt = Agent::resume_rebuild(rig.config(), rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    drop(agent);
    drop(rebuilt);
    Agent::resume(rig.config(), rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
}
