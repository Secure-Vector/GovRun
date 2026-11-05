//! Context engineering: a byte-stable cached prefix, the prompt-cache
//! numbers, the `note` tool (the write strategy), and the strategies on
//! against off on the same scripted task.

mod common;

use common::*;
use govrun_agent::{Agent, SessionLine};
use govrun_context::{Budget, CompactOpts, EntryKind, Heuristic, TokenCounter};
use govrun_provider::{Request, Response, Usage};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn tokens(req: &Request) -> u32 {
    govrun_agent::render::estimate(req, |s| Heuristic.count(s))
}

fn prefix_through_l1(req: &Request) -> String {
    serde_json::to_string(&(&req.system, &req.tools)).unwrap()
}

#[tokio::test]
async fn the_prefix_is_byte_stable_over_twelve_turns() {
    let mut script = Vec::new();
    for t in 1..=12 {
        script.push(Ok(tools("", &[read(&format!("r{t}"), "src/lib.rs")])));
        script.push(Ok(text(&format!("answer {t}"))));
    }
    let rig = Rig::new(script);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        "## Goal\nShip it.\n## Rules\n- small diffs\n",
    );
    std::fs::create_dir_all(rig.ws.join("src")).unwrap();
    rig.file("src/lib.rs", "pub fn alpha() {}\npub fn beta() {}\n");
    let mut agent = rig.agent(Setup::default());
    for t in 1..=12 {
        let input = if t % 3 == 0 {
            format!("turn {t}: look at src/lib.rs again")
        } else {
            format!("turn {t}")
        };
        agent.run_turn(&input, go()).await.unwrap();
    }
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 24);
    // L0, the tool specs and L1: identical bytes on every request.
    let first = prefix_through_l1(&reqs[0]);
    for (i, r) in reqs.iter().enumerate() {
        assert_eq!(prefix_through_l1(r), first, "request {i}");
    }
    // Every request extends the one before it: the conversation through
    // the previous request's last block (where its breakpoint sat) is
    // untouched, inside a tool loop and across turns.
    for i in 1..reqs.len() {
        let (prev, next) = (&reqs[i - 1], &reqs[i]);
        let n = prev.messages.len();
        assert_eq!(next.messages[..n], prev.messages[..], "request {i}");
    }
    // Across a turn the next message is the previous turn's answer.
    for t in 0..11 {
        let n = reqs[2 * t + 1].messages.len();
        assert_eq!(
            reqs[2 * t + 2].messages[n].blocks,
            vec![govrun_provider::Block::Text(format!("answer {}", t + 1))]
        );
    }
}

#[tokio::test]
async fn cache_numbers_follow_the_providers_usage() {
    let with_cache = |input, cache_read, cache_write| Response {
        usage: Usage {
            input,
            output: 5,
            cache_read,
            cache_write,
        },
        ..text("ok")
    };
    let rig = Rig::new(vec![
        Ok(with_cache(9_000, 0, 40_000)),
        Ok(with_cache(1_000, 40_000, 0)),
    ]);
    let mut agent = rig.agent(Setup::default());
    assert_eq!(agent.cache_stats().status(), "cache –");
    agent.run_turn("one", go()).await.unwrap();
    agent.run_turn("two", go()).await.unwrap();
    let c = agent.cache_stats();
    assert_eq!(
        (c.cache_read, c.cache_write, c.uncached),
        (40_000, 40_000, 10_000)
    );
    assert_eq!(c.status(), "cache 80%");
    // 40k × ($2.00 − $0.20) per million tokens.
    assert_eq!(c.saved_micro_usd, 72_000);
    assert_eq!(c.drawer(), "cache reads 40k · writes 40k · saved ≈ $0.07");
}

fn note(id: &str, input: Value) -> (&'static str, &'static str, Value) {
    (leak(id), "note", input)
}

#[tokio::test]
async fn notes_live_in_the_context_and_on_disk_and_survive_compaction_and_resume() {
    let secret = format!("sk-ant-api03-{}", "N".repeat(40));
    let mut script = vec![
        Ok(tools(
            "",
            &[note(
                "n1",
                json!({"key": "auth", "text": "auth lives in src/auth.rs; tokens rotate hourly"}),
            )],
        )),
        Ok(tools(
            "",
            &[note("n2", json!({"text": format!("the key was {secret}")}))],
        )),
        Ok(text("noted")),
    ];
    for t in 2..=6 {
        script.push(Ok(text(&format!("reply {t}"))));
    }
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.window_override = Some(20_000)),
        budget: Budget {
            soft_cap_pct: 95,
            ..Budget::default()
        },
        ..Setup::default()
    });
    assert!(rig.provider.requests().is_empty() && agent.notes().is_empty());
    agent.run_turn("remember things", go()).await.unwrap();
    let reqs = rig.provider.requests();
    // The spec tells the model when to use the tool.
    let spec = reqs[0].tools.iter().find(|t| t.name == "note").unwrap();
    assert!(spec.description.contains("after a long read"));
    // The third call sees both notes at the tail of its final message.
    let tail = reqs[2].messages.last().unwrap().blocks.last().unwrap();
    let seen = format!("{tail:?}");
    assert!(seen.contains("Your notes"), "{seen}");
    assert!(seen.contains("[auth] auth lives in src/auth.rs"));
    assert!(!seen.contains(&secret));
    assert_eq!(agent.notes().len(), 2);

    let file = std::fs::read_to_string(rig.ws.join(".govrun/notes").join(format!(
                "{}.md",
                agent.session().path().file_stem().unwrap().to_string_lossy()
            )))
    .unwrap();
    assert!(file.contains("- [auth] auth lives in src/auth.rs"));
    assert!(!file.contains(&secret));

    for t in 2..=6 {
        agent
            .run_turn(&format!("user{t} {}", "w ".repeat(2_500)), go())
            .await
            .unwrap();
    }
    let dry = agent.compact_plan(&CompactOpts::default());
    assert!(
        dry.keeps.contains(&"notes 2".to_string()),
        "{:?}",
        dry.keeps
    );
    let (_, r) = agent.compact(CompactOpts::default()).await;
    assert!(r.folded.is_some());
    let kept = agent
        .ledger()
        .entries()
        .iter()
        .find(|e| e.kind == EntryKind::Notes)
        .expect("notes survive compaction");
    assert!(kept.text.contains("[auth] auth lives in src/auth.rs"));

    let resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        agent.session().path(),
    )
    .await
    .unwrap();
    assert_eq!(resumed.notes().len(), 2);
    assert_eq!(resumed.ledger().notes_count(), 2);
}

/// One scripted task: eight turns, each reading a ~3k-token file and then
/// answering. Returns the total request tokens and the tool sequence.
async fn task(strategies: bool) -> (u64, Vec<(String, Value)>) {
    let mut script = Vec::new();
    for t in 1..=8 {
        script.push(Ok(tools(
            "",
            &[read(&format!("r{t}"), &format!("f{t}.txt"))],
        )));
        script.push(Ok(text(&format!("file {t} read"))));
    }
    let rig = Rig::new(script);
    for t in 1..=8 {
        let body: String = (0..300)
            .map(|i| format!("file {t} line {i:04} with some words\n"))
            .collect();
        rig.file(&format!("f{t}.txt"), &body);
    }
    let mut agent = rig.agent(Setup {
        cfg: Box::new(move |c| c.context_strategies = strategies),
        // Demotion at any context use, as the batch rule alone did.
        budget: Budget {
            demote_at_pct: 0,
            ..Budget::default()
        },
        ..Setup::default()
    });
    for t in 1..=8 {
        agent
            .run_turn(&format!("read f{t}.txt"), go())
            .await
            .unwrap();
    }
    let total = rig
        .provider
        .requests()
        .iter()
        .map(|r| u64::from(tokens(r)))
        .sum();
    let calls = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Tool { tool, input, .. } => Some((tool, input.unwrap_or(Value::Null))),
            _ => None,
        })
        .collect();
    (total, calls)
}

#[tokio::test]
async fn the_strategies_save_a_quarter_of_the_tokens_with_the_same_tool_sequence() {
    let (on, on_calls) = task(true).await;
    let (off, off_calls) = task(false).await;
    eprintln!("request tokens: on {on}, off {off}");
    assert_eq!(on_calls, off_calls);
    assert_eq!(on_calls.len(), 8);
    assert!(
        on * 4 <= off * 3,
        "on {on} tokens, off {off} tokens: saved {}%",
        100 - on * 100 / off
    );
}

#[test]
fn a_large_l1_is_cached_and_a_small_one_is_not() {
    use govrun_context::{Layer, Ledger};
    let mut l = Ledger::new(Budget::default(), Heuristic);
    l.push(Layer::StablePrefix, EntryKind::System, "rules", None);
    l.push(Layer::MemoryDigest, EntryKind::MemoryDigest, "facts", None);
    let small = govrun_agent::render::system(&l.assemble());
    // L0, then the conduct block (cached with the prefix), then L1.
    assert_eq!(small[1].text, govrun_govern::floor::CONDUCT);
    assert!(small[0].cache && small[1].cache && !small[2].cache);
    l.push(
        Layer::MemoryDigest,
        EntryKind::RepoMap,
        "src/lib.rs: alpha beta gamma\n".repeat(200),
        None,
    );
    let large = govrun_agent::render::system(&l.assemble());
    assert_eq!(large.len(), 3);
    assert!(large[0].cache && large[1].cache && large[2].cache);
}

fn note_results(rig: &Rig) -> Vec<(String, bool)> {
    rig.provider
        .requests()
        .iter()
        .flat_map(last_user_results)
        .map(|(_, content, is_error)| (content, is_error))
        .collect()
}

#[tokio::test]
async fn bad_note_keys_and_missing_clears_are_tool_errors() {
    let huge = "k".repeat(50_000);
    let rig = Rig::new(vec![
        Ok(tools("", &[note("a", json!({"key": huge, "text": "x"}))])),
        Ok(tools(
            "",
            &[note("b", json!({"key": "a]\n- [x", "text": "x"}))],
        )),
        Ok(tools(
            "",
            &[note("c", json!({"key": "earlier", "text": "x"}))],
        )),
        Ok(tools(
            "",
            &[note("d", json!({"key": "gone", "clear": true}))],
        )),
        Ok(text("done")),
    ]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("try keys", go()).await.unwrap();
    assert!(agent.notes().is_empty());
    let results = note_results(&rig);
    assert_eq!(results.len(), 4, "{results:?}");
    for (content, is_error) in &results[..3] {
        assert!(*is_error, "{content}");
        assert!(content.contains("letters, digits"), "{content}");
        assert!(content.len() < 400, "the key was echoed back");
    }
    assert!(results[3].1 && results[3].0.contains("no note gone"));
}

#[tokio::test]
async fn folding_is_reported_on_the_result_line() {
    let mut script: Vec<_> = (0..41)
        .map(|i| {
            Ok(tools(
                "",
                &[note(&format!("n{i}"), json!({"text": format!("fact {i}")}))],
            ))
        })
        .collect();
    script.push(Ok(text("done")));
    let rig = Rig::new(script);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_tool_calls_per_turn = 100),
        ..Setup::default()
    });
    agent.run_turn("note a lot", go()).await.unwrap();
    assert_eq!(agent.notes().len(), 40);
    let last = note_results(&rig).pop().unwrap().0;
    assert!(last.ends_with("folded 2 earlier notes"), "{last}");
}

#[cfg(unix)]
fn notes_file(rig: &Rig, agent: &Agent) -> std::path::PathBuf {
    rig.ws.join(".govrun/notes").join(format!(
        "{}.md",
        agent
            .session()
            .path()
            .file_stem()
            .unwrap()
            .to_string_lossy()
    ))
}

#[cfg(unix)]
#[tokio::test]
async fn the_notes_file_is_private_and_replaced_atomically() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new(vec![
        Ok(tools("", &[note("a", json!({"text": "one"}))])),
        Ok(tools("", &[note("b", json!({"text": "two"}))])),
        Ok(text("done")),
    ]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("note twice", go()).await.unwrap();
    let path = notes_file(&rig, &agent);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(std::fs::read_to_string(&path).unwrap().contains("- two"));
    let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_notes_directory_is_refused() {
    let outside = tempfile::tempdir().unwrap();
    let rig = Rig::new(vec![
        Ok(tools("", &[note("a", json!({"text": "secret plan"}))])),
        Ok(text("done")),
    ]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    std::os::unix::fs::symlink(outside.path(), rig.ws.join(".govrun/notes")).unwrap();
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("note it", go()).await.unwrap();
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    let errs = rig.observer.notes(govrun_agent::NoteKind::Error);
    assert!(
        errs.iter().any(
            |n| n.starts_with("notes file write failed") && n.contains("outside the workspace")
        ),
        "{errs:?}"
    );
    // The note itself still reached the context.
    assert_eq!(agent.notes().len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_notes_file_is_not_read_on_resume() {
    let outside = tempfile::tempdir().unwrap();
    let rig = Rig::new(vec![Ok(text("hi"))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hello", go()).await.unwrap();
    let path = notes_file(&rig, &agent);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let planted = outside.path().join("elsewhere.md");
    std::fs::write(&planted, "# Notes\n\n- [k] planted from outside\n").unwrap();
    std::os::unix::fs::symlink(&planted, &path).unwrap();
    let resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        agent.session().path(),
    )
    .await
    .unwrap();
    assert!(resumed.notes().is_empty());
    assert!(
        !resumed
            .ledger()
            .entries()
            .iter()
            .any(|e| e.text.contains("planted from outside"))
    );
}

#[tokio::test]
async fn a_mid_turn_demotion_rewrites_only_from_the_demoted_result_on() {
    // A result over the demotion batch (1k tokens), seen, then two more calls.
    let body: String = (0..120)
        .map(|i| format!("line {i:03} of the big file with some words\n"))
        .collect();
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "big.txt")])),
        Ok(tools("", &[read("r2", "small.txt")])),
        Ok(tools("", &[read("r3", "other.txt")])),
        Ok(text("done")),
    ]);
    rig.file("big.txt", &body);
    rig.file("small.txt", "small\n");
    rig.file("other.txt", "other\n");
    // Demotion at any context use, as the batch rule alone did.
    let mut agent = rig.agent(Setup {
        budget: Budget {
            demote_at_pct: 0,
            ..Budget::default()
        },
        ..Setup::default()
    });
    agent.run_turn("read three", go()).await.unwrap();
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 4);
    // The demotion fired: the big result is a stub from the third request on.
    let has_big = |r: &Request| format!("{:?}", r.messages).contains("line 119 of the big file");
    assert!(has_big(&reqs[1]));
    assert!(!has_big(&reqs[2]), "the big result was not demoted");
    // L0, tools and L1 never move.
    let first = prefix_through_l1(&reqs[0]);
    assert!(reqs.iter().all(|r| prefix_through_l1(r) == first));
    // Steps without a demotion extend the previous request exactly.
    for i in [1, 3] {
        let n = reqs[i - 1].messages.len();
        assert_eq!(
            reqs[i].messages[..n],
            reqs[i - 1].messages[..],
            "request {i}"
        );
    }
    // At the demotion step, everything before the demoted result holds;
    // only the message carrying it (and what follows) is rewritten.
    let at = reqs[1]
        .messages
        .iter()
        .position(|m| format!("{:?}", m.blocks).contains("line 119 of the big file"))
        .unwrap();
    assert_eq!(reqs[2].messages[..at], reqs[1].messages[..at]);
    assert_ne!(reqs[2].messages[at], reqs[1].messages[at]);
}

#[tokio::test]
async fn the_task_start_hook_runs_once_per_new_task_and_feeds_l1() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two")), Ok(text("three"))]);
    let fired = Arc::new(AtomicU32::new(0));
    let seen: Arc<std::sync::Mutex<Vec<govrun_agent::TaskStart>>> = Arc::default();
    let mut agent = rig.agent(Setup::default());
    let (f, s) = (fired.clone(), seen.clone());
    agent.on_task_start(Box::new(move |start| {
        f.fetch_add(1, Ordering::SeqCst);
        s.lock().unwrap().push(start.clone());
        Some("precedent: sessions live in src/auth/session.rs".to_string())
    }));
    agent.run_turn("fix the login bug", go()).await.unwrap();
    agent.run_turn("and the logout", go()).await.unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    let start = seen.lock().unwrap()[0].clone();
    assert_eq!(start.task, "fix the login bug");
    assert_eq!(start.workspace, rig.config().workspace);
    let reqs = rig.provider.requests();
    for r in &reqs {
        assert!(
            r.system.iter().any(|b| b
                .text
                .contains("precedent: sessions live in src/auth/session.rs")),
            "L1 must carry the recall for the whole task"
        );
    }
    // A resumed session is not a new task.
    let mut resumed = Agent::resume_rebuild(
        rig.config(),
        rig.deps(&Setup::default()),
        agent.session().path(),
    )
    .await
    .unwrap();
    let f = fired.clone();
    resumed.on_task_start(Box::new(move |_| {
        f.fetch_add(1, Ordering::SeqCst);
        None
    }));
    resumed.run_turn("continue", go()).await.unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn clear_note_goes_through_the_tools_checks() {
    use govrun_agent::note_tool::NoteError;
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[note("n1", json!({"key": "plan", "text": "edit a.rs"}))],
        )),
        Ok(text("done")),
    ]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("plan", go()).await.unwrap();
    assert_eq!(agent.notes().len(), 1);
    assert_eq!(
        agent.clear_note("nope").await,
        Err(NoteError::NotFound("nope".into()))
    );
    assert!(matches!(
        agent.clear_note("bad]\n- [x").await,
        Err(NoteError::BadKey(_))
    ));
    assert_eq!(agent.clear_note("plan").await, Ok(()));
    assert!(agent.notes().is_empty());
    assert_eq!(agent.ledger().notes_count(), 0);
}
