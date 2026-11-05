//! The context strategist in the tool loop: the same work with fewer
//! tokens, and never at the cost of data the model insists on or data
//! that went stale.

mod common;

use std::sync::Arc;

use common::*;
use govrun_agent::{Agent, SessionLine};
use govrun_context::{Heuristic, TokenCounter};
use govrun_provider::{Request, ToolSpec};
use govrun_strategy::{Mode, Strategy};
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn tokens(req: &Request) -> u64 {
    u64::from(govrun_agent::render::estimate(req, |s| Heuristic.count(s)))
}

/// About 60 KB of Rust: 300 functions on long lines (read returns it all,
/// the outline lists the functions).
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

fn call(id: &str, tool: &str, input: Value) -> (&'static str, &'static str, Value) {
    (leak(id), leak(tool), input)
}

fn results(rig: &Rig) -> Vec<String> {
    rig.provider
        .requests()
        .iter()
        .flat_map(last_user_results)
        .map(|(_, content, _)| content)
        .collect()
}

fn agent_with(rig: &Rig, mode: Mode, tools: Vec<Arc<dyn Tool>>) -> Agent {
    rig.agent(Setup {
        cfg: Box::new(move |c| c.strategy.mode = mode),
        tools,
        ..Setup::default()
    })
}

/// About 1.8k tokens of Rust in one file (under the result cap).
fn mid_rs(tag: &str) -> String {
    (0..85)
        .map(|i| {
            format!(
                "pub fn {tag}_{i:02}() -> u32 {{ {i} + {} }}\n",
                "1 + ".repeat(12)
            )
        })
        .collect()
}

/// One scripted task: the model keeps re-reading three files while it
/// works, then edits one and runs the tests. Returns the request tokens
/// and the edits and commands it made.
async fn task(mode: Mode) -> (u64, Vec<(String, Value)>) {
    let mut script = Vec::new();
    for (i, f) in ["a", "b", "c"].iter().cycle().take(18).enumerate() {
        script.push(Ok(tools(
            "",
            &[call(
                &format!("r{i}"),
                "read",
                json!({"path": format!("{f}.rs")}),
            )],
        )));
    }
    script.push(Ok(tools(
        "",
        &[call("g1", "grep", json!({"pattern": "fn a_0"}))],
    )));
    script.push(Ok(tools(
        "",
        &[call(
            "e1",
            "edit",
            json!({"path": "small.rs", "old": "one", "new": "two"}),
        )],
    )));
    script.push(Ok(tools(
        "",
        &[call("b1", "bash", json!({"command": "echo tests-ok"}))],
    )));
    script.push(Ok(text("done")));
    let rig = Rig::new(script);
    for f in ["a", "b", "c"] {
        rig.file(&format!("{f}.rs"), &mid_rs(f));
    }
    rig.file("small.rs", "pub fn one() {}\n");
    // Re-reading is the pattern under test, not a stuck loop.
    let mut agent = rig.agent(Setup {
        cfg: Box::new(move |c| {
            c.strategy.mode = mode;
            c.stuck_repeat = 50;
        }),
        ..Setup::default()
    });
    agent.run_turn("change one to two", go()).await.unwrap();
    let total = rig.provider.requests().iter().map(tokens).sum();
    let acts = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Tool {
                tool,
                input,
                input_summary,
                ..
            } if tool == "edit" || tool == "bash" => {
                Some((tool, input.unwrap_or_else(|| json!(input_summary))))
            }
            _ => None,
        })
        .collect();
    assert_eq!(rig.read("small.rs"), "pub fn two() {}\n");
    (total, acts)
}

#[tokio::test]
async fn the_same_edits_and_commands_with_at_least_30_percent_fewer_tokens() {
    let (on, on_acts) = task(Mode::Auto).await;
    let (off, off_acts) = task(Mode::Off).await;
    eprintln!("request tokens: strategist on {on}, off {off}");
    assert_eq!(on_acts, off_acts);
    assert_eq!(on_acts.len(), 2, "{on_acts:?}");
    assert!(on * 10 <= off * 7, "on {on}, off {off}");
}

#[tokio::test]
async fn whole_true_gets_the_full_file() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[call("r1", "read", json!({"path": "big.rs", "whole": true}))],
        )),
        Ok(text("done")),
    ]);
    rig.file("big.rs", &big_rs());
    let mut agent = agent_with(&rig, Mode::Auto, Vec::new());
    agent.run_turn("read it all", go()).await.unwrap();
    let r = results(&rig).pop().unwrap();
    assert!(r.contains("pub fn f299()"), "{}", &r[..200.min(r.len())]);
    assert!(!r.starts_with("select ·"));
}

#[tokio::test]
async fn a_big_read_becomes_an_outline_with_a_hint() {
    let rig = Rig::new(vec![
        Ok(tools("", &[call("r1", "read", json!({"path": "big.rs"}))])),
        Ok(text("done")),
    ]);
    rig.file("big.rs", &big_rs());
    let mut agent = agent_with(&rig, Mode::Auto, Vec::new());
    agent.run_turn("look", go()).await.unwrap();
    let r = results(&rig).pop().unwrap();
    assert!(r.starts_with("select · outline-first for big.rs ("), "{r}");
    assert!(r.contains("f000"));
    assert!(r.ends_with("read again with a range for the part you need"));
    assert!(r.len() < 20_000);
    assert_eq!(agent.strategy_stats().count(Strategy::Select), 1);
}

#[tokio::test]
async fn advise_mode_runs_the_read_and_adds_the_note() {
    let rig = Rig::new(vec![
        Ok(tools("", &[call("r1", "read", json!({"path": "big.rs"}))])),
        Ok(text("done")),
    ]);
    rig.file("big.rs", &big_rs());
    let mut agent = agent_with(&rig, Mode::Advise, Vec::new());
    agent.run_turn("look", go()).await.unwrap();
    let r = results(&rig).pop().unwrap();
    assert!(r.contains("pub fn f299()"));
    assert!(
        r.trim_end()
            .ends_with("read again with a range for the part you need"),
        "{}",
        &r[r.len() - 200..]
    );
}

#[tokio::test]
async fn a_re_read_is_served_until_an_edit_makes_it_stale() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[call("r1", "read", json!({"path": "small.rs"}))],
        )),
        Ok(tools(
            "",
            &[call("r2", "read", json!({"path": "small.rs"}))],
        )),
        Ok(tools(
            "",
            &[call(
                "e1",
                "edit",
                json!({"path": "small.rs", "old": "one", "new": "two"}),
            )],
        )),
        Ok(tools(
            "",
            &[call("r3", "read", json!({"path": "small.rs"}))],
        )),
        Ok(text("done")),
    ]);
    rig.file("small.rs", "pub fn one() {}\n");
    let mut agent = agent_with(&rig, Mode::Auto, Vec::new());
    agent.run_turn("edit it", go()).await.unwrap();
    let r = results(&rig);
    assert!(r[0].contains("pub fn one()"));
    assert!(r[1].contains("already in context (turn 1)"), "{}", r[1]);
    assert!(r[3].contains("pub fn two()"), "stale: {}", r[3]);
    assert!(!r[3].contains("already in context"));
    // The served read went through the gate with its own verdict.
    let verdicts: Vec<String> = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Tool { verdict, .. } => Some(verdict),
            _ => None,
        })
        .collect();
    assert_eq!(verdicts[1], "served from context");
}

#[tokio::test]
async fn searches_carry_the_real_row_count_and_every_decision_is_logged() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[call("g1", "grep", json!({"pattern": "fn f00"}))],
        )),
        Ok(text("done")),
    ]);
    rig.file("big.rs", &big_rs());
    let mut agent = agent_with(&rig, Mode::Auto, Vec::new());
    agent.run_turn("search", go()).await.unwrap();
    let r = results(&rig).pop().unwrap();
    assert!(
        r.starts_with("compress · grep results capped and TOON-encoded (10 → 10 rows)"),
        "{r}"
    );
    let stats = agent.strategy_stats();
    assert_eq!(stats.count(Strategy::Compress), 1);
    assert!(
        stats
            .drawer()
            .starts_with("select 0 · write 0 · compress 1 · isolate 0 · ≈ ")
    );
    assert_eq!(stats.last(10)[0].line, r.lines().next().unwrap());
    let logged: Vec<String> = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Strategy { strategy, line, .. } => Some(format!("{strategy}: {line}")),
            _ => None,
        })
        .collect();
    assert_eq!(logged.len(), 1);
    assert!(logged[0].starts_with("compress: compress · grep"));
    assert!(
        rig.observer
            .notes(govrun_agent::NoteKind::Compaction)
            .iter()
            .any(|n| n.starts_with("compress · grep"))
    );
}

/// Stands in for the team's `agent` tool.
struct Child;

#[async_trait::async_trait]
impl Tool for Child {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent".into(),
            description: "subagent".into(),
            input_schema: json!({"type": "object"}),
            cache: true,
        }
    }
    fn intent(&self, _call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: vec![fence.workspace().to_path_buf()],
            writes: false,
            network: None,
            shape: None,
            summary: "agent".into(),
        })
    }
    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let task = call.input["task"].as_str().unwrap_or("").to_string();
        let text = format!("child found it · task had {} lines", task.lines().count());
        Ok(ToolOutcome {
            summary: "agent explore".into(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: std::time::Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

#[tokio::test]
async fn a_burst_of_reads_moves_to_a_child_once_per_turn() {
    let reads: Vec<_> = (1..=8)
        .map(|i| {
            call(
                &format!("r{i}"),
                "read",
                json!({"path": format!("f{i}.txt")}),
            )
        })
        .collect();
    let rig = Rig::new(vec![Ok(tools("looking around", &reads)), Ok(text("done"))]);
    for i in 1..=8 {
        rig.file(&format!("f{i}.txt"), &format!("file {i}\n"));
    }
    let mut agent = agent_with(&rig, Mode::Auto, vec![Arc::new(Child)]);
    agent.run_turn("explore", go()).await.unwrap();
    let r = results(&rig);
    assert_eq!(r.len(), 8);
    assert!(
        r[6].starts_with("isolate · 6 read-only calls moved to a child agent"),
        "{}",
        r[6]
    );
    assert!(r[6].contains("child found it"));
    assert!(r[7].contains("file 8"), "only once per turn: {}", r[7]);
    assert_eq!(agent.strategy_stats().count(Strategy::Isolate), 1);
}

#[tokio::test]
async fn without_the_agent_tool_a_burst_just_runs() {
    let reads: Vec<_> = (1..=8)
        .map(|i| {
            call(
                &format!("r{i}"),
                "read",
                json!({"path": format!("f{i}.txt")}),
            )
        })
        .collect();
    let rig = Rig::new(vec![Ok(tools("", &reads)), Ok(text("done"))]);
    for i in 1..=8 {
        rig.file(&format!("f{i}.txt"), &format!("file {i}\n"));
    }
    let mut agent = agent_with(&rig, Mode::Auto, Vec::new());
    agent.run_turn("explore", go()).await.unwrap();
    let r = results(&rig);
    assert!(r[6].contains("file 7"));
    assert_eq!(agent.strategy_stats().count(Strategy::Isolate), 0);
}

fn numbered_file(n: usize, width: usize) -> String {
    (1..=n)
        .map(|i| format!("row {i:04} {}\n", "x".repeat(width)))
        .collect()
}

fn read_call(id: &str, input: Value) -> govrun_provider::Response {
    tools("", &[call(id, "read", input)])
}

#[tokio::test]
async fn only_the_lines_a_read_showed_are_served_from_context() {
    // 1,000 lines: a rangeless read shows the outline and lines 1-200.
    let rig = Rig::new(vec![
        Ok(read_call("a", json!({"path": "long.txt"}))),
        Ok(read_call(
            "b",
            json!({"path": "long.txt", "start": 600, "end": 700}),
        )),
        Ok(read_call(
            "c",
            json!({"path": "long.txt", "start": 10, "end": 20}),
        )),
        Ok(read_call("d", json!({"path": "long.txt", "start": 500}))),
        Ok(read_call(
            "e",
            json!({"path": "long.txt", "start": 500, "end": 800}),
        )),
        Ok(read_call(
            "f",
            json!({"path": "long.txt", "start": 520, "end": 600}),
        )),
        Ok(text("done")),
    ]);
    rig.file("long.txt", &numbered_file(1_000, 0));
    let mut agent = agent_with(&rig, Mode::Auto, Vec::new());
    agent.run_turn("read around", go()).await.unwrap();
    let r = results(&rig);
    assert!(
        r[1].contains("row 0650"),
        "600-700 must really be read: {}",
        r[1]
    );
    assert!(r[2].contains("already in context"), "{}", r[2]);
    // `start` alone shows a window (500-699), not the rest of the file.
    assert!(
        r[4].contains("row 0750"),
        "500-800 must really be read: {}",
        r[4]
    );
    assert!(r[5].contains("already in context"), "{}", r[5]);
}

#[tokio::test]
async fn a_read_stopped_by_the_byte_cap_covers_only_what_it_showed() {
    let rig = Rig::new(vec![
        Ok(read_call(
            "a",
            json!({"path": "wide.txt", "start": 1, "end": 100}),
        )),
        Ok(read_call(
            "b",
            json!({"path": "wide.txt", "start": 1, "end": 100}),
        )),
        Ok(read_call(
            "c",
            json!({"path": "wide.txt", "start": 1, "end": 10}),
        )),
        Ok(text("done")),
    ]);
    rig.file("wide.txt", &numbered_file(300, 40));
    let s = Setup::default();
    let mut deps = rig.deps(&s);
    let limits = govrun_tools::Limits {
        read_max_bytes: 2_000,
        ..govrun_tools::Limits::default()
    };
    deps.toolbox = govrun_tools::Toolbox::new(
        limits,
        govrun_tools::Fence::new(&rig.ws).unwrap(),
        rig.spill.clone(),
    );
    let mut agent = Agent::from_deps(rig.config(), deps).unwrap();
    agent.run_turn("read", go()).await.unwrap();
    let r = results(&rig);
    assert!(r[0].contains("stopped"), "{}", r[0]);
    assert!(!r[1].contains("already in context"), "{}", r[1]);
    assert!(r[2].contains("already in context"), "{}", r[2]);
}

#[tokio::test]
async fn a_ranged_re_read_of_a_trimmed_result_runs_as_asked() {
    let rig = Rig::new(vec![
        Ok(read_call("a", json!({"path": "mid.txt"}))),
        Ok(read_call(
            "b",
            json!({"path": "mid.txt", "start": 70, "end": 80}),
        )),
        Ok(text("done")),
    ]);
    rig.file("mid.txt", &numbered_file(150, 100));
    let spill: Arc<dyn govrun_context::SpillStore + Send + Sync> =
        Arc::new(govrun_context::DirSpill::new(rig.ws.join(".govrun/spill")).unwrap());
    let mut agent = rig.agent(Setup {
        spill: Some(spill),
        ..Setup::default()
    });
    agent.run_turn("read twice", go()).await.unwrap();
    let r = results(&rig);
    // The first result was trimmed to head and tail on the way in.
    assert!(!r[0].contains("row 0075"), "not trimmed: the test is moot");
    // The re-read is neither served nor sent to the spill: the model's own
    // range of the file, middle included.
    assert!(!r[1].contains("already in context"), "{}", r[1]);
    assert!(!r[1].starts_with("select ·"), "{}", r[1]);
    assert!(r[1].contains("row 0075"), "{}", r[1]);
}

#[tokio::test]
async fn the_models_own_call_is_gated_before_a_rewrite() {
    let reads: Vec<_> = (1..=7)
        .map(|i| {
            let path = if i == 7 {
                "secret/f7.txt".to_string()
            } else {
                format!("f{i}.txt")
            };
            call(&format!("r{i}"), "read", json!({ "path": path }))
        })
        .collect();
    let rig = Rig::new(vec![Ok(tools("", &reads)), Ok(text("done"))]);
    for i in 1..=6 {
        rig.file(&format!("f{i}.txt"), &format!("file {i}\n"));
    }
    std::fs::create_dir_all(rig.ws.join("secret")).unwrap();
    rig.file("secret/f7.txt", "hidden\n");
    let mut agent = rig.agent(Setup {
        mode: govrun_govern::Mode::Enforce,
        policy: policy(
            "[tiers]\nrules = [{ match = { tool = \"read\", path = \"secret/**\" }, verdict = \"deny\", reason = \"secret\" }]\n",
        ),
        tools: vec![Arc::new(Child)],
        ..Setup::default()
    });
    agent.run_turn("explore", go()).await.unwrap();
    let r = results(&rig);
    assert!(!r[6].contains("child found it"), "{}", r[6]);
    assert!(!r[6].contains("hidden"));
    assert_eq!(agent.strategy_stats().count(Strategy::Isolate), 0);
}

#[tokio::test]
async fn a_pause_shows_the_models_call_not_the_rewrite() {
    let reads: Vec<_> = (1..=7)
        .map(|i| {
            call(
                &format!("r{i}"),
                "read",
                json!({"path": format!("f{i}.txt")}),
            )
        })
        .collect();
    let rig = Rig::new(vec![Ok(tools("", &reads)), Ok(text("done"))]);
    for i in 1..=7 {
        rig.file(&format!("f{i}.txt"), &format!("file {i}\n"));
    }
    let mut agent = rig.agent(Setup {
        mode: govrun_govern::Mode::Enforce,
        policy: policy(
            "[tiers]\nrules = [{ match = { tool = \"read\", path = \"f7.txt\" }, verdict = \"ask\" }]\n",
        ),
        tools: vec![Arc::new(Child)],
        ..Setup::default()
    });
    let handle = agent.ask_handle();
    let turn = tokio::spawn(async move {
        let r = agent.run_turn("explore", go()).await;
        (agent, r)
    });
    let ask = loop {
        if let Some(a) = rig.observer.asks().pop() {
            break a;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    assert_eq!(ask.tool, "read");
    handle.answer(&ask.ask_id, true);
    let (agent, r) = turn.await.unwrap();
    r.unwrap();
    assert_eq!(rig.observer.asks().len(), 1, "the rewrite asked again");
    assert_eq!(agent.strategy_stats().count(Strategy::Isolate), 1);
}

#[tokio::test]
async fn advise_mode_never_shapes_a_search() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[call("g1", "grep", json!({"pattern": "fn f00"}))],
        )),
        Ok(text("done")),
    ]);
    rig.file("big.rs", &big_rs());
    let mut agent = agent_with(&rig, Mode::Advise, Vec::new());
    agent.run_turn("search", go()).await.unwrap();
    let r = results(&rig).pop().unwrap();
    assert!(!r.starts_with("compress ·"), "{r}");
    assert!(
        r.trim_end()
            .ends_with("compress · grep results capped and TOON-encoded (10 → 10 rows)"),
        "{r}"
    );
}

#[tokio::test]
async fn context_in_the_policy_file_sets_the_strategist() {
    let rig = Rig::new(vec![
        Ok(tools("", &[call("r1", "read", json!({"path": "big.rs"}))])),
        Ok(text("done")),
    ]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(".govrun/policy.toml", "[context]\nstrategy = \"advise\"\n");
    rig.file("big.rs", &big_rs());
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("look", go()).await.unwrap();
    let r = results(&rig).pop().unwrap();
    // Advise: the whole file, with the note.
    assert!(r.contains("pub fn f299()"));
    assert!(
        r.trim_end()
            .ends_with("read again with a range for the part you need")
    );
}

/// An `agent` tool whose spawn always fails (too deep).
struct Refusing;

#[async_trait::async_trait]
impl Tool for Refusing {
    fn spec(&self) -> ToolSpec {
        Child.spec()
    }
    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        Child.intent(call, fence)
    }
    async fn run(&self, _call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::BadInput(
            "too deep: a child here would sit at level 3".into(),
        ))
    }
}

async fn burst(tool: Arc<dyn Tool>, depth_ok: Option<bool>) -> (Vec<String>, u32) {
    let reads: Vec<_> = (1..=7)
        .map(|i| {
            call(
                &format!("r{i}"),
                "read",
                json!({"path": format!("f{i}.txt")}),
            )
        })
        .collect();
    let rig = Rig::new(vec![Ok(tools("", &reads)), Ok(text("done"))]);
    for i in 1..=7 {
        rig.file(&format!("f{i}.txt"), &format!("file {i}\n"));
    }
    let mut agent = agent_with(&rig, Mode::Auto, vec![tool]);
    if let Some(ok) = depth_ok {
        agent.set_isolate_depth_check(Arc::new(move || ok));
    }
    agent.run_turn("explore", go()).await.unwrap();
    (
        results(&rig),
        agent.strategy_stats().count(Strategy::Isolate),
    )
}

#[tokio::test]
async fn a_child_that_cannot_start_falls_back_to_the_call() {
    let (r, isolated) = burst(Arc::new(Refusing), None).await;
    assert!(r[6].contains("file 7"), "{}", r[6]);
    assert_eq!(isolated, 0);
}

#[tokio::test]
async fn the_teams_depth_check_stops_isolation() {
    let (r, isolated) = burst(Arc::new(Child), Some(false)).await;
    assert!(r[6].contains("file 7"), "{}", r[6]);
    assert_eq!(isolated, 0);
    let (r, isolated) = burst(Arc::new(Child), Some(true)).await;
    assert!(r[6].contains("child found it"));
    assert_eq!(isolated, 1);
}
