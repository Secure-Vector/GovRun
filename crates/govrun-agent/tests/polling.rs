//! Waiting and looking again is not a loop: the stuck detector stops a
//! genuine repeat, never an agent that waits between identical looks.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use govrun_agent::goal_tool::{GoalBoard, GoalSlot};
use govrun_agent::{NoteKind, StopCause};
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

const SNAPSHOT: &str = "mcp__playwright__browser_snapshot";
const WAIT_FOR: &str = "mcp__playwright__browser_wait_for";

/// A tool that answers the same text every time and counts its runs.
struct Same {
    name: &'static str,
    runs: Arc<AtomicU64>,
}

impl Same {
    fn new(name: &'static str) -> Arc<Same> {
        Arc::new(Same {
            name,
            runs: Arc::default(),
        })
    }
}

#[async_trait::async_trait]
impl Tool for Same {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: self.name.into(),
            description: "answers the same page".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: self.name.into(),
        })
    }
    async fn run(&self, _call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let text = "White to move".to_string();
        Ok(ToolOutcome {
            summary: text.clone(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

/// One response per call, in order, then the model's last words.
fn script(
    calls: &[&'static str],
) -> Vec<Result<govrun_provider::Response, govrun_provider::ProviderError>> {
    let mut s: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(i, name)| Ok(tools("", &[(leak(&format!("c{i}")), name, json!({}))])))
        .collect();
    s.push(Ok(text("Still White's move.")));
    s
}

fn repeat_notes(rig: &Rig) -> Vec<String> {
    rig.observer
        .notes(NoteKind::Stuck)
        .into_iter()
        .filter(|n| n.starts_with("The same call"))
        .collect()
}

#[tokio::test]
async fn an_mcp_wait_between_identical_looks_is_never_stuck() {
    let calls = [
        SNAPSHOT, WAIT_FOR, SNAPSHOT, WAIT_FOR, SNAPSHOT, WAIT_FOR, SNAPSHOT, WAIT_FOR, SNAPSHOT,
        WAIT_FOR, SNAPSHOT,
    ];
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT), Same::new(WAIT_FOR)],
        ..Setup::default()
    });
    let r = agent.run_turn("wait for White", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn, "{:?}", repeat_notes(&rig));
    assert_eq!(r.tool_calls, calls.len() as u32);
    assert!(repeat_notes(&rig).is_empty(), "{:?}", repeat_notes(&rig));
}

#[tokio::test]
async fn the_built_in_wait_between_identical_looks_is_never_stuck() {
    let calls = [
        SNAPSHOT, "wait", SNAPSHOT, "wait", SNAPSHOT, "wait", SNAPSHOT, "wait", SNAPSHOT,
    ];
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT), Same::new("wait")],
        ..Setup::default()
    });
    let r = agent.run_turn("wait for White", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn, "{:?}", repeat_notes(&rig));
    assert!(repeat_notes(&rig).is_empty());
}

/// A tool that takes six seconds of the test clock and answers its own
/// input (so it is never a repeat itself).
struct Slow(Arc<AtomicU64>);

#[async_trait::async_trait]
impl Tool for Slow {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: "slow_build".into(),
            description: "builds for a while".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: "slow_build".into(),
        })
    }
    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        self.0.fetch_add(6, Ordering::SeqCst);
        let text = format!("built {}", call.id);
        Ok(ToolOutcome {
            summary: text.clone(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

#[tokio::test]
async fn identical_looks_with_long_tool_work_between_start_the_count_over() {
    let mut s = Vec::new();
    for i in 0..4 {
        s.push(Ok(tools(
            "",
            &[(leak(&format!("l{i}")), SNAPSHOT, json!({}))],
        )));
        s.push(Ok(tools(
            "",
            &[(leak(&format!("b{i}")), "slow_build", json!({"n": i}))],
        )));
    }
    s.push(Ok(text("done")));
    let rig = Rig::new(s);
    let secs = Arc::new(AtomicU64::new(0));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT), Arc::new(Slow(secs.clone()))],
        ..Setup::default()
    });
    // The clock moves only while the slow tool runs.
    let base = Instant::now();
    agent.set_clock(Arc::new(move || {
        base + Duration::from_secs(secs.load(Ordering::SeqCst))
    }));
    let r = agent.run_turn("build and look", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn, "{:?}", repeat_notes(&rig));
    assert!(repeat_notes(&rig).is_empty());
}

#[tokio::test]
async fn time_between_model_calls_does_not_make_a_repeat_new() {
    // Model latency (or an ask's answer): ten seconds pass between the
    // batches, none inside a tool. The same quick look is still a loop.
    let calls = [SNAPSHOT; 5];
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT)],
        ..Setup::default()
    });
    let base = Instant::now();
    let reads = Arc::new(AtomicU64::new(0));
    // Every other read (a batch's start) is ten seconds on.
    agent.set_clock(Arc::new(move || {
        let n = reads.fetch_add(1, Ordering::SeqCst);
        base + Duration::from_secs(10 * (n / 2))
    }));
    let r = agent.run_turn("look", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Stuck, "{:?}", repeat_notes(&rig));
}

#[tokio::test]
async fn identical_looks_in_quick_succession_still_note_then_stop_stuck() {
    let calls = [SNAPSHOT; 5];
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT)],
        ..Setup::default()
    });
    // The clock stands still: every look is at once.
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("look", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Stuck);
    assert_eq!(r.tool_calls, 4);
    let notes = repeat_notes(&rig);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("3 times"));
}

#[tokio::test]
async fn a_look_wait_pair_repeated_without_time_passing_is_not_a_reset_by_other_calls() {
    // A non-waiting call between identical looks does not reset them
    // once its own result stops being new: `grep_like`'s first answer is
    // new information, so the stop lands one pair later than when every
    // call counted regardless of its result.
    let calls = [
        SNAPSHOT,
        "grep_like",
        SNAPSHOT,
        "grep_like",
        SNAPSHOT,
        "grep_like",
        SNAPSHOT,
        "grep_like",
    ];
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT), Same::new("grep_like")],
        ..Setup::default()
    });
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("look", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Stuck);
}

fn board(run: bool, goal_waits: u32) -> GoalSlot {
    Arc::new(Mutex::new(GoalBoard {
        run,
        goal_waits,
        ..GoalBoard::default()
    }))
}

#[tokio::test]
async fn a_waiting_mcp_tool_counts_against_the_goals_waits_and_is_refused_past_them() {
    let wait_for = Same::new(WAIT_FOR);
    let rig = Rig::new(script(&[WAIT_FOR, WAIT_FOR]));
    let mut agent = rig.agent(Setup {
        tools: vec![wait_for.clone()],
        ..Setup::default()
    });
    let slot = board(true, govrun_agent::wait_tool::WAITS_PER_GOAL - 1);
    agent.set_goal_board(slot.clone());
    agent.run_turn("wait for White", go()).await.unwrap();
    // The first ran and was counted; the second was refused unrun.
    assert_eq!(wait_for.runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        slot.lock().unwrap().goal_waits,
        govrun_agent::wait_tool::WAITS_PER_GOAL
    );
    let reqs = rig.provider.requests();
    let results = last_user_results(reqs.last().unwrap());
    assert!(
        results
            .iter()
            .any(|(_, t, _)| t.contains(govrun_agent::wait_tool::MCP_WAITS_SPENT)),
        "{results:?}"
    );
    // A waiting call this turn is on the board for the goal loop.
    assert!(slot.lock().unwrap().waited);
}

#[tokio::test]
async fn no_waiting_call_leaves_the_board_unwaited() {
    let rig = Rig::new(script(&[SNAPSHOT]));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT)],
        ..Setup::default()
    });
    let slot = board(true, 0);
    slot.lock().unwrap().waited = true;
    agent.set_goal_board(slot.clone());
    agent.run_turn("look", go()).await.unwrap();
    assert!(!slot.lock().unwrap().waited);
    assert_eq!(slot.lock().unwrap().goal_waits, 0);
}

const CLICK: &str = "mcp__playwright__browser_click";
const SHOT: &str = "mcp__playwright__browser_take_screenshot";
const MOVE: &str = "mcp__playwright__browser_move";

/// A page whose state changes on each click or move: a click answers the
/// same sentence every time, a screenshot the same sentence with an
/// image of the board as it is now, a snapshot the board as text, a move
/// its own input.
struct Page {
    name: &'static str,
    board: Arc<AtomicU64>,
}

impl Page {
    fn set(board: &Arc<AtomicU64>) -> Vec<Arc<dyn Tool>> {
        [CLICK, SHOT, SNAPSHOT, MOVE]
            .into_iter()
            .map(|name| {
                Arc::new(Page {
                    name,
                    board: board.clone(),
                }) as Arc<dyn Tool>
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl Tool for Page {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: self.name.into(),
            description: "the page".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: self.name.into(),
        })
    }
    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let mut image = None;
        let text = match self.name {
            CLICK => {
                self.board.fetch_add(1, Ordering::SeqCst);
                "Clicked".to_string()
            }
            MOVE => {
                self.board.fetch_add(1, Ordering::SeqCst);
                format!("moved {}", call.input)
            }
            SNAPSHOT => format!("board {}", self.board.load(Ordering::SeqCst)),
            _ => {
                // The same sentence; the picture is of the board now.
                let n = self.board.load(Ordering::SeqCst) as u8;
                let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
                data.extend([n; 16]);
                image = Some(govrun_tools::images::ToolImage {
                    path: std::path::PathBuf::from("page.png"),
                    prepared: govrun_provider::images::Prepared {
                        image: govrun_provider::Image {
                            media: govrun_provider::ImageMedia::Png,
                            data: Arc::new(data),
                        },
                        width: 2,
                        height: 2,
                        source_bytes: 24,
                        sha256: format!("{n:064}"),
                        resized: false,
                    },
                });
                "Took the screenshot".to_string()
            }
        };
        Ok(ToolOutcome {
            summary: text.clone(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image,
        })
    }
}

/// One response per (tool, input), in order, then the model's last words.
fn script_with(
    calls: &[(&'static str, serde_json::Value)],
) -> Vec<Result<govrun_provider::Response, govrun_provider::ProviderError>> {
    let mut s: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, input))| Ok(tools("", &[(leak(&format!("c{i}")), name, input.clone())])))
        .collect();
    s.push(Ok(text("Black to move.")));
    s
}

#[tokio::test]
async fn a_screenshot_after_each_click_is_never_stuck() {
    // The click answers the same sentence each time and the screenshot's
    // input never changes, but each picture differs: the page changed.
    let mut calls = Vec::new();
    for _ in 0..5 {
        calls.push((CLICK, json!({"ref": "e2"})));
        calls.push((SHOT, json!({})));
    }
    let rig = Rig::new(script_with(&calls));
    let board = Arc::new(AtomicU64::new(0));
    let mut agent = rig.agent(Setup {
        tools: Page::set(&board),
        ..Setup::default()
    });
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("play", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn, "{:?}", repeat_notes(&rig));
    assert!(repeat_notes(&rig).is_empty(), "{:?}", repeat_notes(&rig));
}

#[tokio::test]
async fn looks_again_in_a_long_turn_count_only_since_the_last_change() {
    // Two looks before each move, many moves in one turn, no time passing.
    let mut calls = Vec::new();
    for i in 0..4 {
        calls.push((SNAPSHOT, json!({})));
        calls.push((SNAPSHOT, json!({})));
        calls.push((MOVE, json!({"to": i})));
    }
    calls.push((SNAPSHOT, json!({})));
    calls.push((SNAPSHOT, json!({})));
    let rig = Rig::new(script_with(&calls));
    let board = Arc::new(AtomicU64::new(0));
    let mut agent = rig.agent(Setup {
        tools: Page::set(&board),
        ..Setup::default()
    });
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("play", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn, "{:?}", repeat_notes(&rig));
    assert!(repeat_notes(&rig).is_empty(), "{:?}", repeat_notes(&rig));
}

#[tokio::test]
async fn an_alternating_pair_with_unchanging_results_is_still_stopped() {
    // A, B, A, B: each answers the same every time, so nothing changed
    // between the repeats: the note at the third, the stop one after.
    let calls = [SNAPSHOT, "grep_like"].repeat(8);
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![Same::new(SNAPSHOT), Same::new("grep_like")],
        ..Setup::default()
    });
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("look", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Stuck);
    // At most one pair after the note (both answer the same text here, so
    // the second's first answer is not even new).
    assert!(r.tool_calls <= 8, "{}", r.tool_calls);
    let notes = repeat_notes(&rig);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("3 times"));
}

/// A tool whose answer changes on every call (a clock), same input.
struct Clock(Arc<AtomicU64>);

#[async_trait::async_trait]
impl Tool for Clock {
    fn spec(&self) -> govrun_provider::ToolSpec {
        govrun_provider::ToolSpec {
            name: "clock".into(),
            description: "tells the time".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }
    }
    fn intent(&self, _call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        Ok(Intent {
            kind: ToolKind::Read,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: "clock".into(),
        })
    }
    async fn run(&self, _call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let text = format!("12:00:{:02}", self.0.fetch_add(1, Ordering::SeqCst));
        Ok(ToolOutcome {
            summary: text.clone(),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

#[tokio::test]
async fn a_clock_between_identical_calls_does_not_hide_the_loop() {
    // B, T, B, T, ... with T different every time: T's changes reset the
    // others at most twice in a row, so B's loop is still noted, then
    // stopped.
    let calls = [SNAPSHOT, "clock"].repeat(10);
    let rig = Rig::new(script(&calls));
    let mut agent = rig.agent(Setup {
        tools: vec![
            Same::new(SNAPSHOT),
            Arc::new(Clock(Arc::default())) as Arc<dyn Tool>,
        ],
        ..Setup::default()
    });
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("look", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::Stuck, "{:?}", repeat_notes(&rig));
    let notes = repeat_notes(&rig);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("3 times"));
}

#[tokio::test]
async fn the_real_games_click_look_wait_pattern_is_never_stuck() {
    // click X, snapshot, click Y, snapshot, wait, snapshot, snapshot,
    // over and over: the board changes only after a click.
    let mut calls = Vec::new();
    for i in 0..6 {
        calls.push((MOVE, json!({"ref": format!("x{i}")})));
        calls.push((SNAPSHOT, json!({})));
        calls.push((MOVE, json!({"ref": format!("y{i}")})));
        calls.push((SNAPSHOT, json!({})));
        calls.push((WAIT_FOR, json!({"time": 2})));
        calls.push((SNAPSHOT, json!({})));
        calls.push((SNAPSHOT, json!({})));
    }
    let rig = Rig::new(script_with(&calls));
    let board = Arc::new(AtomicU64::new(0));
    let mut tools = Page::set(&board);
    tools.push(Same::new(WAIT_FOR));
    let mut agent = rig.agent(Setup {
        tools,
        cfg: Box::new(|c| c.max_tool_calls_per_turn = 200),
        ..Setup::default()
    });
    let at = Instant::now();
    agent.set_clock(Arc::new(move || at));
    let r = agent.run_turn("play", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn, "{:?}", repeat_notes(&rig));
    assert!(repeat_notes(&rig).is_empty(), "{:?}", repeat_notes(&rig));
}
