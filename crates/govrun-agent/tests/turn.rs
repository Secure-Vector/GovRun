mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use govrun_agent::{Agent, FactKind, NoteKind, SessionLine, StopCause};
use govrun_context::{Budget, DirSpill, EntryKind, SpillStore};
use govrun_core::EventKind;
use govrun_govern::Mode;
use govrun_provider::{Block, ProviderError, Role};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn one_turn_without_tools_ends_and_is_audited() {
    let rig = Rig::new(vec![Ok(text("Hello there."))]);
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("hi", go()).await.unwrap();

    assert_eq!(r.stop, StopCause::EndTurn);
    assert_eq!(r.tool_calls, 0);
    assert_eq!(r.usage.output, 5);
    assert!(r.cost.total() > 0);
    let model_calls = rig
        .audit
        .kinds()
        .into_iter()
        .filter(|k| matches!(k, EventKind::ModelCall { .. }))
        .count();
    assert_eq!(model_calls, 1);
    let seen = rig.observer.all();
    assert!(
        seen.iter()
            .any(|s| matches!(s, Seen::Context(l) if l.starts_with("Context")))
    );
    assert!(seen.contains(&Seen::Text("Hello there.".into())));
    // The request carried the cached system prefix and the user message.
    let req = &rig.provider.requests()[0];
    assert!(req.system[0].cache);
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].role, Role::User);
}

#[tokio::test]
async fn read_then_edit_changes_the_file_and_records_a_location() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("c1", "greet.txt")])),
        Ok(tools(
            "Decision: keep greetings short\nShortening greet.txt to one word.",
            &[(
                "c2",
                "edit",
                json!({"path": "greet.txt", "old": "hello world", "new": "hi"}),
            )],
        )),
        Ok(text("Done.")),
    ]);
    rig.file("greet.txt", "hello world\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("shorten the greeting", go()).await.unwrap();

    assert_eq!(r.stop, StopCause::EndTurn);
    assert_eq!(r.tool_calls, 2);
    assert_eq!(rig.read("greet.txt"), "hi\n");
    let seq: Vec<&str> = rig
        .audit
        .kinds()
        .iter()
        .filter_map(|k| match k {
            EventKind::ToolCallStarted { .. } => Some("started"),
            EventKind::Verdict { .. } => Some("verdict"),
            EventKind::ToolCall { .. } => Some("call"),
            _ => None,
        })
        .collect();
    // Observed and no rule matched: still an explicit verdict row per call
    // (`recorded · default`), so the audit is complete on its own.
    assert_eq!(
        seq,
        ["started", "verdict", "call", "started", "verdict", "call"]
    );
    let facts = rig.memory.facts();
    let loc = facts.iter().find(|f| f.kind == FactKind::Location).unwrap();
    assert_eq!(loc.files, vec!["greet.txt".to_string()]);
    assert!(loc.text.contains("Shortening greet.txt"));
    assert!(
        facts
            .iter()
            .any(|f| f.kind == FactKind::Decision && f.text == "keep greetings short")
    );
    assert_eq!(r.facts_recorded as usize, facts.len());
    // The third request answers c2 right after the assistant's tool_use.
    let reqs = rig.provider.requests();
    let results = last_user_results(&reqs[2]);
    assert_eq!(results[0].0, "c2");
    assert!(!results[0].2);
}

#[tokio::test]
async fn enforce_deny_refuses_bash_and_leaves_the_disk_alone() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[("c1", "bash", json!({"command": "touch made.txt"}))],
        )),
        Ok(text("Understood, no shell.")),
    ]);
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy(
            "[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"deny\", reason = \"no shell\" }]\n",
        ),
        ..Setup::default()
    });
    let r = agent.run_turn("make a file", go()).await.unwrap();

    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(!rig.ws.join("made.txt").exists());
    let reqs = rig.provider.requests();
    let results = last_user_results(&reqs[1]);
    assert_eq!(results.len(), 1);
    assert!(
        results[0]
            .1
            .starts_with("blocked by policy rule 1: no shell"),
        "{}",
        results[0].1
    );
    assert!(results[0].2);
    assert!(
        rig.observer
            .all()
            .iter()
            .any(|s| matches!(s, Seen::Finished { verdict, .. } if verdict == "blocked"))
    );
}

#[tokio::test]
async fn ask_waits_for_the_user_and_a_deny_is_a_refusal() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[("c1", "bash", json!({"command": "touch asked.txt"}))],
        )),
        Ok(text("Okay.")),
    ]);
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy("[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"ask\" }]\n"),
        ..Setup::default()
    });
    let handle = agent.ask_handle();
    // The turn runs in its own task (the future is Send).
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("make a file", go()).await;
        (agent, r)
    });
    let ask = rig.next_ask("turn").await;
    assert_eq!(ask.tool, "bash");
    // Nothing reached the ledger while paused: the model was called once.
    assert_eq!(rig.provider.requests().len(), 1);
    handle.answer(&ask.ask_id, false);
    let (_agent, r) = turn.await.unwrap();
    let r = r.unwrap();

    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(!rig.ws.join("asked.txt").exists());
    let results = last_user_results(&rig.provider.requests()[1]);
    assert_eq!(results[0].1, "blocked by user: denied");
    assert!(
        rig.audit
            .kinds()
            .iter()
            .any(|k| matches!(k, EventKind::AskResolved { answer, .. } if answer == "deny"))
    );
}

#[tokio::test]
async fn an_ask_cut_by_a_stop_is_not_run_and_the_started_row_names_the_command() {
    let rig = Rig::new(vec![Ok(tools(
        "",
        &[("c1", "bash", json!({"command": "touch asked.txt"}))],
    ))]);
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy("[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"ask\" }]\n"),
        ..Setup::default()
    });
    let cancel = go();
    let stopper = cancel.clone();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("make a file", cancel).await;
        (agent, r)
    });
    rig.next_ask("turn").await;
    // Ctrl-C while the ask is open.
    stopper.cancel();
    let (_agent, r) = turn.await.unwrap();
    let r = r.unwrap();

    assert_eq!(r.stop, StopCause::Interrupted);
    assert!(!rig.ws.join("asked.txt").exists());
    let kinds = rig.audit.kinds();
    // The started row names the command the way the pane's row does.
    assert!(
        kinds.iter().any(
            |k| matches!(k, EventKind::ToolCallStarted { tool, subject, .. }
            if tool == "bash" && subject == "bash · touch asked.txt")
        ),
        "{kinds:?}"
    );
    // The ask closes as interrupted: a deny with the reason, no rule.
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::AskResolved { answer, .. } if answer == "interrupted"))
    );
    assert!(
        kinds.iter().any(|k| matches!(k, EventKind::Verdict { verdict: govrun_core::VerdictKind::Deny, rule: None, reason: Some(r), .. }
            if r == govrun_core::INTERRUPTED_REASON)),
        "{kinds:?}"
    );
    // Folded, the call reads `not run`, never `block`; the `interrupted`
    // row comes last.
    let calls = govrun_core::calls(&rig.audit.events());
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].word, govrun_core::NOT_RUN);
    assert!(matches!(
        kinds.last(),
        Some(EventKind::Interrupted { turn: 1, .. })
    ));
    assert_eq!(
        rig.observer.notes(NoteKind::Error),
        [govrun_agent::TURN_STOPPED_BY_YOU]
    );
}

#[tokio::test]
async fn repeated_identical_calls_get_one_note_then_stop_stuck() {
    let grep = || tools("", &[("g", "grep", json!({"pattern": "needle"}))]);
    let mut script = Vec::new();
    for i in 0..4 {
        let mut r = grep();
        if let Block::ToolUse { id, .. } = &mut r.blocks[0] {
            *id = format!("g{i}");
        }
        script.push(Ok(r));
    }
    script.push(Ok(text("never reached")));
    let rig = Rig::new(script);
    rig.file("hay.txt", "no match here\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("find the needle", go()).await.unwrap();

    assert_eq!(r.stop, StopCause::Stuck);
    assert_eq!(r.tool_calls, 4);
    let notes: Vec<String> = rig
        .observer
        .notes(NoteKind::Stuck)
        .into_iter()
        .filter(|n| n.starts_with("The same call"))
        .collect();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("3 times"));
    // The note reached the model as user text after the third result.
    let fourth = &rig.provider.requests()[3];
    let last = fourth.messages.last().unwrap();
    assert!(
        matches!(&last.blocks[0], Block::ToolResult { tool_use_id, .. } if tool_use_id == "g2"),
        "{:#?}",
        fourth.messages
    );
    assert!(
        last.blocks
            .iter()
            .any(|b| matches!(b, Block::Text(t) if t.starts_with("The same call")))
    );
}

#[tokio::test]
async fn failing_edits_get_one_note_then_stop_stuck() {
    let mut script = Vec::new();
    for i in 0..4 {
        script.push(Ok(tools(
            "",
            &[(
                leak(&format!("e{i}")),
                "edit",
                json!({"path": "a.txt", "old": format!("missing {i}"), "new": "x"}),
            )],
        )));
    }
    let rig = Rig::new(script);
    rig.file("a.txt", "present\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("edit it", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Stuck);
    let notes = rig.observer.notes(NoteKind::Stuck);
    assert_eq!(
        notes
            .iter()
            .filter(|n| n.starts_with("Three edits failed"))
            .count(),
        1
    );
    assert_eq!(rig.read("a.txt"), "present\n");
}

#[tokio::test]
async fn tool_call_limit_stops_the_turn_and_answers_the_rest() {
    let rig = Rig::new(vec![Ok(tools(
        "",
        &[
            read("r1", "a.txt"),
            read("r2", "a.txt"),
            read("r3", "a.txt"),
        ],
    ))]);
    rig.file("a.txt", "a\n");
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_tool_calls_per_turn = 2),
        ..Setup::default()
    });
    let r = agent.run_turn("read", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::MaxToolCalls);
    assert_eq!(r.tool_calls, 2);
    let finished: Vec<String> = rig
        .observer
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Finished { verdict, .. } => Some(verdict),
            _ => None,
        })
        .collect();
    assert_eq!(finished, ["allow", "allow", "not run"]);
}

#[tokio::test]
async fn budget_stops_before_the_next_tool_runs() {
    let mut first = tools(
        "",
        &[("w1", "write", json!({"path": "b.txt", "content": "x"}))],
    );
    // $0.05 billed against $0.02: the input fits the pre-call check, the
    // reply is billed past the allowance it was capped to.
    first.usage = usage(5_000);
    let rig = Rig::new(vec![Ok(first)]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_cost_micro_usd = Some(20_000)),
        ..Setup::default()
    });
    let r = agent.run_turn("write", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert_eq!(r.tool_calls, 0);
    assert!(!rig.ws.join("b.txt").exists());
    assert!(!rig.observer.notes(NoteKind::Budget).is_empty());
    // A new turn stops at step 2, before any model call.
    let r2 = agent.run_turn("again", go()).await.unwrap();
    assert_eq!(r2.stop, StopCause::Budget);
    assert_eq!(rig.provider.requests().len(), 1);
}

#[tokio::test]
async fn cancel_between_calls_interrupts_without_half_applied_edits() {
    let rig = Rig::new(vec![Ok(tools(
        "",
        &[
            (
                "e1",
                "edit",
                json!({"path": "one.txt", "old": "old one", "new": "new one"}),
            ),
            (
                "e2",
                "edit",
                json!({"path": "two.txt", "old": "old two", "new": "new two"}),
            ),
        ],
    ))]);
    rig.file("one.txt", "old one\n");
    rig.file("two.txt", "old two\n");
    let cancel = go();
    *rig.observer.cancel_on_finish.lock().unwrap() = Some(cancel.clone());
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("edit both", cancel).await.unwrap();

    assert_eq!(r.stop, StopCause::Interrupted);
    assert_eq!(r.tool_calls, 1);
    let one = rig.read("one.txt");
    assert!(one == "old one\n" || one == "new one\n");
    assert_eq!(one, "new one\n");
    assert_eq!(rig.read("two.txt"), "old two\n");
}

#[tokio::test]
async fn compaction_runs_before_the_call_and_keeps_the_cached_prefix() {
    let rig = Rig::new(vec![Ok(text("first answer")), Ok(text("second answer"))]);
    let mut agent = rig.agent(Setup {
        budget: Budget {
            recent_turns: 1,
            ..Budget::default()
        },
        cfg: Box::new(|c| c.window_override = Some(3_700)), // 2k plus the conduct block and the tool specs
        ..Setup::default()
    });
    let big = "word ".repeat(1_200);
    let r1 = agent.run_turn(&big, go()).await.unwrap();
    assert_eq!(r1.compactions, 0);
    let hash1 = agent.ledger().assemble().prefix_hash;
    let r2 = agent.run_turn("short follow-up", go()).await.unwrap();
    assert_eq!(r2.compactions, 1);
    // A resume restores the summary instead of replaying the folded turn
    // (the first agent still holds the log: a rebuild).
    let resumed = Agent::resume_rebuild(
        {
            let mut c = rig.config();
            c.window_override = Some(3_700);
            c
        },
        rig.deps(&Setup {
            budget: Budget {
                recent_turns: 1,
                ..Budget::default()
            },
            ..Setup::default()
        }),
        agent.session().path(),
    )
    .await
    .unwrap();
    let kinds: Vec<&EntryKind> = resumed.ledger().entries().iter().map(|e| &e.kind).collect();
    assert!(kinds.contains(&&EntryKind::Summary));
    assert!(!resumed.ledger().entries().iter().any(|e| e.text == big));
    assert!(resumed.ledger().used_tokens() < 1_000);
    assert_eq!(agent.ledger().assemble().prefix_hash, hash1);
    assert!(!rig.observer.notes(NoteKind::Compaction).is_empty());

    let reqs = rig.provider.requests();
    let cached = |i: usize| -> Vec<String> {
        reqs[i]
            .system
            .iter()
            .filter(|s| s.cache)
            .map(|s| s.text.clone())
            .collect()
    };
    assert_eq!(cached(0), cached(1));
    let size = |i: usize| -> usize {
        reqs[i]
            .messages
            .iter()
            .flat_map(|m| &m.blocks)
            .map(|b| match b {
                Block::Text(t) => t.len(),
                Block::ToolResult { content, .. } => content.len(),
                Block::ToolUse { input, .. } => input.to_string().len(),
                Block::Image(img) => img.data.len(),
            })
            .sum()
    };
    assert!(size(1) < size(0), "{} !< {}", size(1), size(0));
}

#[tokio::test]
async fn parallel_reads_land_in_call_order() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[
                read("p1", "a.txt"),
                read("p2", "b.txt"),
                read("p3", "c.txt"),
            ],
        )),
        Ok(text("read all three")),
    ]);
    rig.file("a.txt", &"alpha\n".repeat(2_000));
    rig.file("b.txt", "beta\n");
    rig.file("c.txt", "gamma\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("read them", go()).await.unwrap();
    assert_eq!(r.tool_calls, 3);
    let order: Vec<String> = agent
        .ledger()
        .entries()
        .iter()
        .filter_map(|e| match &e.kind {
            EntryKind::ToolResult { call_id, .. } | EntryKind::Stub { call_id, .. } => {
                Some(call_id.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(order, ["p1", "p2", "p3"]);
    let results = last_user_results(&rig.provider.requests()[1]);
    let ids: Vec<&str> = results.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(ids, ["p1", "p2", "p3"]);
    assert!(results[1].1.contains("beta"));
}

#[tokio::test]
async fn session_resumes_with_stubs_and_the_turn_counter() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("s1", "a.txt")])),
        Ok(text("first")),
        Ok(tools("", &[read("s2", "a.txt")])),
        Ok(text("second")),
        Ok(text("third")),
    ]);
    rig.file("a.txt", "resumable content\n");
    let spill: Arc<dyn SpillStore + Send + Sync> =
        Arc::new(DirSpill::new(rig.ws.join(".govrun/spill")).unwrap());
    // A tiny result cap: every result is truncated, so every one spills.
    let setup = || Setup {
        spill: Some(spill.clone()),
        budget: Budget {
            tool_result_cap: 3,
            ..Budget::default()
        },
        cfg: Box::new(|c| c.max_turns = 3),
        ..Setup::default()
    };
    let path = {
        let mut agent = rig.agent(setup());
        agent.run_turn("one", go()).await.unwrap();
        agent.run_turn("two", go()).await.unwrap();
        agent.session().path().to_path_buf()
    };
    let deps = rig.deps(&setup());
    let mut cfg = rig.config();
    cfg.max_turns = 3;
    let mut agent = Agent::resume(cfg, deps, &path).await.unwrap();
    assert_eq!(agent.ledger().current_turn(), 2);
    let stubs = agent
        .ledger()
        .entries()
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::Stub { .. }))
        .count();
    assert_eq!(stubs, 2);
    let r = agent.run_turn("three", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert_eq!(agent.ledger().current_turn(), 3);
    // The resumed turns count toward max_turns.
    assert!(matches!(
        agent.run_turn("four", go()).await,
        Err(govrun_agent::AgentError::MaxTurns(3))
    ));
    // The resumed request still pairs each earlier tool_use with a result.
    let last = rig.provider.requests().pop().unwrap();
    let uses = last
        .messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter(|b| matches!(b, Block::ToolUse { .. }))
        .count();
    let results = last
        .messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter(|b| matches!(b, Block::ToolResult { content, .. } if content.contains(".govrun/spill/")))
        .count();
    assert_eq!((uses, results), (2, 2));
    let ends = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter(|l| matches!(l, SessionLine::End { .. }))
        .count();
    assert_eq!(ends, 3);
}

#[tokio::test]
async fn provider_error_ends_the_turn_and_logs_the_end() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("x1", "a.txt")])),
        Err(ProviderError::Transport("connection reset".into())),
    ]);
    rig.file("a.txt", "a\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("go", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::ProviderError);
    assert_eq!(r.tool_calls, 1);
    let lines = agent.session().lines().unwrap();
    assert!(matches!(
        lines.last(),
        Some(SessionLine::End {
            stop: StopCause::ProviderError,
            ..
        })
    ));
    assert!(
        rig.observer
            .notes(NoteKind::Error)
            .iter()
            .any(|n| n.contains("connection reset"))
    );
}

#[tokio::test]
async fn a_torn_last_line_is_closed_before_the_next_append() {
    let (_dir, ws) = workspace();
    let path = ws.join("s.jsonl");
    std::fs::write(
        &path,
        "{\"t\":\"user\",\"turn\":1,\"text\":\"a\"}\n{\"t\":\"user\",\"turn\":2,\"text\":\"b\"}\n{\"t\":\"us",
    )
    .unwrap();
    let log = govrun_agent::SessionLog::open(&path).unwrap();
    log.append(&SessionLine::User {
        turn: 3,
        text: "c".into(),
    })
    .unwrap();
    let texts: Vec<String> = log
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::User { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["a", "b", "c"]);
}

#[tokio::test]
async fn the_log_keeps_write_paths_and_error_kinds_not_content() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[
                (
                    "w1",
                    "write",
                    json!({"path": "n.txt", "content": "private body"}),
                ),
                (
                    "e1",
                    "edit",
                    json!({"path": "n.txt", "old": "missing text", "new": "x"}),
                ),
            ],
        )),
        Ok(text("ok")),
    ]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("write", go()).await.unwrap();
    let raw = std::fs::read_to_string(agent.session().path()).unwrap();
    assert!(!raw.contains("private body"), "{raw}");
    assert!(!raw.contains("closest lines"), "{raw}");
    let tools: Vec<(Option<serde_json::Value>, Option<String>, String)> = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Tool {
                input,
                input_summary,
                summary,
                ..
            } => Some((input, input_summary, summary)),
            _ => None,
        })
        .collect();
    assert_eq!(tools[0].0, None);
    assert_eq!(tools[0].1.as_deref(), Some("n.txt (12 bytes)"));
    assert_eq!(tools[1].2, "error: NoMatch");
}

#[tokio::test]
async fn a_read_of_a_missing_file_writes_the_error_marker() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("c1", "missing.rs")])),
        Ok(text("gone")),
    ]);
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("read it", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    // The call is recorded, not blocked: one finish row, and it carries
    // the tool's error without an exit code.
    let finishes: Vec<(Option<i32>, Option<String>)> = rig
        .audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::ToolCall {
                tool,
                exit_code,
                error,
                ..
            } if tool == "read" => Some((exit_code, error)),
            _ => None,
        })
        .collect();
    assert_eq!(finishes.len(), 1);
    let (exit, error) = &finishes[0];
    assert_eq!(*exit, None);
    let error = error.as_deref().expect("the row carries the error");
    assert!(error.starts_with("not found: "), "{error}");
    assert!(error.ends_with("missing.rs"), "{error}");
    let blocked = rig
        .audit
        .kinds()
        .iter()
        .filter(|k| {
            matches!(
                k,
                EventKind::Verdict {
                    verdict: govrun_core::VerdictKind::Deny,
                    ..
                }
            )
        })
        .count();
    assert_eq!(blocked, 0);
}

#[tokio::test]
async fn a_panicking_tool_still_answers_its_call() {
    let rig = Rig::new(vec![
        Ok(tools("", &[("b1", "boom", json!({}))])),
        Ok(text("recovered")),
    ]);
    let mut agent = rig.agent(Setup {
        tools: vec![Arc::new(Boom)],
        ..Setup::default()
    });
    let r = agent.run_turn("go", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    let results = last_user_results(&rig.provider.requests()[1]);
    assert!(
        results[0].1.contains("tool panicked: kaboom"),
        "{}",
        results[0].1
    );
    assert!(results[0].2);
    assert!(
        rig.audit
            .kinds()
            .iter()
            .any(|k| matches!(k, EventKind::ToolCall { .. }))
    );
    assert!(matches!(
        agent.session().lines().unwrap().last(),
        Some(SessionLine::End { .. })
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_stops_a_running_bash_command() {
    let rig = Rig::new(vec![Ok(tools(
        "",
        &[("s1", "bash", json!({"command": "sleep 20"}))],
    ))]);
    let mut agent = rig.agent(Setup::default());
    let cancel = go();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.cancel();
    });
    let started = std::time::Instant::now();
    let r = agent.run_turn("wait", cancel).await.unwrap();
    assert_eq!(r.stop, StopCause::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// An MCP tool whose server never answers.
struct SilentMcp;

#[async_trait::async_trait]
impl govrun_tools::Tool for SilentMcp {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: "mcp__slow__wait".into(),
            description: "waits".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(
        &self,
        _call: &govrun_tools::ToolCall,
        _fence: &govrun_tools::Fence,
    ) -> Result<govrun_tools::Intent, govrun_tools::ToolError> {
        Ok(govrun_tools::Intent {
            kind: govrun_tools::ToolKind::Mcp,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: "slow.wait".into(),
        })
    }
    async fn run(
        &self,
        _call: &govrun_tools::ToolCall,
        _cx: &govrun_tools::ToolCx<'_>,
    ) -> Result<govrun_tools::ToolOutcome, govrun_tools::ToolError> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancel_stops_a_running_mcp_call() {
    let rig = Rig::new(vec![Ok(tools("", &[("m1", "mcp__slow__wait", json!({}))]))]);
    let mut agent = rig.agent(Setup {
        tools: vec![Arc::new(SilentMcp)],
        ..Setup::default()
    });
    let cancel = go();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.cancel();
    });
    let r = tokio::time::timeout(Duration::from_secs(10), agent.run_turn("wait", cancel))
        .await
        .expect("the turn waited on the MCP call after Ctrl-C")
        .unwrap();
    assert_eq!(r.stop, StopCause::Interrupted);
}

#[tokio::test]
async fn cancel_during_an_ask_forgets_the_wait() {
    let rig = Rig::new(vec![Ok(tools(
        "",
        &[("c1", "bash", json!({"command": "touch x.txt"}))],
    ))]);
    let mut agent = rig.agent(Setup {
        mode: Mode::Enforce,
        policy: policy("[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"ask\" }]\n"),
        ..Setup::default()
    });
    let handle = agent.ask_handle();
    let cancel = go();
    let c = cancel.clone();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("go", c).await;
        (agent, r)
    });
    let ask = rig.next_ask("turn").await;
    assert_eq!(handle.pending(), 1);
    cancel.cancel();
    let (_agent, r) = turn.await.unwrap();
    assert_eq!(r.unwrap().stop, StopCause::Interrupted);
    assert_eq!(handle.pending(), 0);
    assert!(!handle.answer(&ask.ask_id, true));
    assert!(!handle.answer("unknown", true));
    assert!(!rig.ws.join("x.txt").exists());
}

async fn compaction_survives_a_dropped_turn() {
    let rig = Rig::new(vec![Ok(text("first answer")), Ok(text("second answer"))]);
    let (started, compacting) = std::sync::mpsc::channel();
    let mut agent = rig.agent(Setup {
        budget: Budget {
            recent_turns: 1,
            ..Budget::default()
        },
        cfg: Box::new(|c| c.window_override = Some(3_700)), // 2k plus the conduct block and the tool specs
        summarizer: Some(Arc::new(Signalled {
            started: std::sync::Mutex::new(started),
            pause: Duration::from_millis(300),
        })),
        ..Setup::default()
    });
    agent.run_turn(&"word ".repeat(1_200), go()).await.unwrap();
    // The compaction must belong to the second turn, not the first.
    assert_eq!(agent.compactions(), 0);
    assert!(compacting.try_recv().is_err());
    let before = agent.ledger().entries().len();
    // The second turn compacts before its model call, then the provider
    // stalls. The summarizer blocks the polling thread, so the turn can
    // only be dropped at its next await: poll it until the summarizer has
    // reported its start and the turn is pending at the stalled call, then
    // drop it. No timer decides anything.
    rig.provider
        .stall_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    {
        let turn = agent.run_turn("short follow-up", go());
        tokio::pin!(turn);
        let began = std::time::Instant::now();
        let mut compacted = false;
        loop {
            let ready = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(turn.as_mut(), cx).is_ready())
            })
            .await;
            assert!(!ready, "the turn finished instead of stalling");
            compacted |= compacting.try_recv().is_ok();
            if compacted && rig.provider.requests().len() == 2 {
                break; // dropped here, mid-turn
            }
            // A wall-clock bound: the summariser may keep another thread busy
            // for a while, so a poll count would run out first.
            assert!(
                began.elapsed() < std::time::Duration::from_secs(20),
                "the second turn never reached its call (compacted {compacted}, requests {})",
                rig.provider.requests().len()
            );
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }
    assert_eq!(agent.compactions(), 1);
    let entries = agent.ledger().entries();
    assert!(entries.iter().any(|e| e.kind == EntryKind::System));
    assert!(entries.iter().any(|e| e.kind == EntryKind::Summary));
    assert!(entries.iter().any(|e| e.text == "short follow-up"));
    assert!(before > 1);
    // The agent keeps working afterwards.
    let r = agent.run_turn("again", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
}

#[tokio::test]
async fn compaction_survives_a_dropped_turn_current_thread() {
    compaction_survives_a_dropped_turn().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compaction_survives_a_dropped_turn_multi_thread() {
    compaction_survives_a_dropped_turn().await;
}

#[tokio::test]
async fn a_spill_that_did_not_land_is_noted_and_named_in_the_stub() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "a.txt")])),
        Ok(tools("", &[read("r2", "b.txt")])),
        Ok(text("done")),
    ]);
    rig.file("a.txt", &"alpha line\n".repeat(50));
    rig.file("b.txt", "b\n");
    let mut agent = rig.agent(Setup {
        spill: Some(Arc::new(LostSpill)),
        budget: Budget {
            tool_result_cap: 3,
            ..Budget::default()
        },
        ..Setup::default()
    });
    let r = agent.run_turn("read", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(
        rig.observer
            .notes(NoteKind::Error)
            .iter()
            .any(|n| n.starts_with("spill failed"))
    );
    let mut seen = 0;
    for req in &rig.provider.requests()[1..] {
        for m in &req.messages {
            for b in &m.blocks {
                if let Block::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = b
                    && tool_use_id == "r1"
                {
                    seen += 1;
                    assert!(content.contains("spill failed"), "{content}");
                    assert!(!content.contains(".govrun/spill/"), "{content}");
                }
            }
        }
    }
    // As the live result, then as a stub after demotion.
    assert_eq!(seen, 2);
    let logged_spill =
        agent.session().lines().unwrap().into_iter().any(
            |l| matches!(l, SessionLine::Tool { call_id, spill: Some(_), .. } if call_id == "r1"),
        );
    assert!(!logged_spill);
}

/// `/model cost update`: the model in use takes the corrected price at
/// once, and the next call is priced with it (what `/cost` shows).
#[tokio::test]
async fn a_corrected_price_counts_from_the_next_call() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two"))]);
    let mut agent = rig.agent(Setup::default());
    let first = agent.run_turn("hi", go()).await.unwrap().cost.total();
    assert!(first > 0);
    let mut info = agent.model().clone();
    // Another model's price never applies to this one.
    let mut other = info.clone();
    other.id = "someone-else".into();
    assert!(!agent.reprice(&other));
    info.output_per_mtok *= 2.0;
    info.input_per_mtok *= 2.0;
    info.source_url = "config".into();
    info.source_date = "2026-10-07".into();
    assert!(agent.reprice(&info));
    assert!(agent.model().is_price_override());
    let before = agent.session_cost();
    let second = agent.run_turn("again", go()).await.unwrap().cost.total();
    assert_eq!(second, first * 2, "{first} then {second}");
    assert_eq!(agent.session_cost(), before + second);
}

/// An audit sink that, when a `ModelCall` row lands, counts the `spend`
/// lines already in the session logs: the row must come first.
struct SpendOrderSink {
    sessions: std::path::PathBuf,
    spend_lines_at_call: std::sync::Mutex<Vec<usize>>,
}

impl govrun_govern::AuditSink for SpendOrderSink {
    fn append(&self, event: &govrun_core::Event) -> std::io::Result<()> {
        if matches!(event.kind, EventKind::ModelCall { .. }) {
            let n = std::fs::read_dir(&self.sessions)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .map(|s| s.lines().filter(|l| l.contains(r#""t":"spend""#)).count())
                .sum();
            self.spend_lines_at_call.lock().unwrap().push(n);
        }
        Ok(())
    }
}

#[tokio::test]
async fn the_model_call_row_is_audited_before_the_spend_line() {
    let rig = Rig::new(vec![Ok(text("Hello there."))]);
    let sink = Arc::new(SpendOrderSink {
        sessions: rig.ws.join(".govrun/sessions"),
        spend_lines_at_call: std::sync::Mutex::new(Vec::new()),
    });
    let setup = Setup::default();
    let mut deps = rig.deps(&setup);
    deps.gate = govrun_govern::Gate::new(
        setup.policy.clone(),
        setup.mode,
        &rig.ws,
        uuid::Uuid::new_v4(),
        Box::new(sink.clone()),
    );
    let mut agent = Agent::from_deps(rig.config(), deps).unwrap();
    agent.run_turn("hi", go()).await.unwrap();
    let path = agent.session().path().to_path_buf();
    let log = std::fs::read_to_string(&path).unwrap();
    assert!(log.contains(r#""t":"spend""#), "{log}");
    // One call, audited while its spend line was not yet written.
    assert_eq!(*sink.spend_lines_at_call.lock().unwrap(), vec![0]);
}
