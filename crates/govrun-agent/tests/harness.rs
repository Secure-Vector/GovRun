//! The harness hooks with a FakeProvider: guides, the repository map and
//! the sensors after edits, through the real turn loop.

#![cfg_attr(not(unix), allow(unused_imports, dead_code))]

mod common;

use common::*;
use govrun_agent::{Agent, NoteKind, SessionLine, StopCause};
use govrun_context::{EntryKind, Layer};
use govrun_core::EventKind;
use govrun_provider::{Block, Request};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn edit(id: &str, from: &str, to: &str) -> govrun_provider::Response {
    tools(
        "",
        &[(
            leak(id),
            "edit",
            json!({"path": "app.py", "old": from, "new": to}),
        )],
    )
}

fn guides(rig: &Rig) -> Vec<String> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::GuideApplied { source, .. } => Some(source),
            _ => None,
        })
        .collect()
}

fn cached(req: &Request) -> usize {
    req.system.iter().filter(|b| b.cache).count()
}

fn last_user_text(req: &Request) -> String {
    req.messages
        .last()
        .unwrap()
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A workspace whose lint always reports the same ruff rule.
fn failing_lint(rig: &Rig) {
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        "# Brief\n## Rules\n- keep imports tidy\n## Commands\nlint: sh lint.sh\n",
    );
    rig.file(
        "lint.sh",
        "echo 'app.py:1:1: F401 [*] `os` imported but unused'\nexit 1\n",
    );
    rig.file("app.py", "x = 1\n");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_sensor_corrects_then_pins_a_guide_then_pauses() {
    let rig = Rig::new(vec![
        Ok(edit("e1", "x = 1", "x = 2")),
        Ok(edit("e2", "x = 2", "x = 3")),
        Ok(edit("e3", "x = 3", "x = 4")),
        Ok(text("not reached")),
    ]);
    failing_lint(&rig);
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("tidy app.py", go()).await.unwrap();

    // Third fire of F401: the turn pauses.
    assert_eq!(r.stop, StopCause::Stuck);
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 3);

    // SensorRan per sensor round, corrected.
    let ran: Vec<(String, u32, bool)> = rig
        .audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::SensorRan {
                tool,
                findings,
                corrected,
                ..
            } => Some((tool, findings, corrected)),
            _ => None,
        })
        .collect();
    assert_eq!(ran, vec![("lint".to_string(), 1, true); 3]);

    // The correction note is in the next request, after the tool result.
    let note = last_user_text(&reqs[1]);
    assert!(note.contains("F401 · app.py:1"), "{note}");
    assert!(!note.contains("echo"), "no raw output: {note}");

    // L4 sensor results.
    let results = agent
        .ledger()
        .entries()
        .iter()
        .filter(|e| matches!(&e.kind, EntryKind::SensorResult { sensor } if sensor == "lint"))
        .count();
    assert_eq!(results, 3);

    // The second fire pinned one guide into L0: the prefix changed once.
    assert_eq!(cached(&reqs[0]), cached(&reqs[1]));
    assert_eq!(cached(&reqs[2]), cached(&reqs[1]) + 1);
    let guide = agent
        .ledger()
        .entries()
        .iter()
        .find(|e| matches!(&e.kind, EntryKind::Guide { rule } if rule == "sensor:F401"))
        .unwrap();
    assert_eq!(guide.layer, Layer::StablePrefix);
    assert!(guide.pinned);
    assert_eq!(guide.text, "guide: F401 · fixable with `ruff check --fix`");
    assert!(reqs[2].system.iter().any(|b| b.text == guide.text));

    let g = guides(&rig);
    assert!(g.contains(&"sensor:F401".to_string()), "{g:?}");
    assert!(
        rig.observer
            .notes(NoteKind::Guide)
            .contains(&"guide pinned · F401".to_string())
    );
    assert!(
        rig.observer
            .notes(NoteKind::Stuck)
            .contains(&"harness: F401 fired three times · see .govrun/brief.md".to_string())
    );
    // One sensor row per round, each naming the lint's first finding.
    let rows = rig.observer.sensors.lock().unwrap().clone();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| !r.ok && r.command == "sh lint.sh"));
    assert!(
        rows[0].row().starts_with("✗ sh lint.sh · "),
        "{:?}",
        rows[0]
    );

    // Issue lines are in the session log, and a resume restores the ledger
    // and the pinned guide.
    let path = agent.session().path().to_path_buf();
    let lines = govrun_agent::SessionLog::read(&path).unwrap();
    let issues = lines
        .iter()
        .filter(|l| matches!(l, SessionLine::Issue { .. }))
        .count();
    assert_eq!(issues, 3);
    let proposals = agent.issue_proposals();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].count, 3);

    let mut resumed = Agent::resume_rebuild(rig.config(), rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(resumed.issue_proposals(), proposals);
    // The first turn after the resume puts the guide back into L0, after
    // the composed guides, as in the first session.
    resumed.run_turn("go on", go()).await.unwrap();
    let l0 = |a: &Agent| -> Vec<String> {
        a.ledger()
            .entries()
            .iter()
            .filter(|e| e.layer == Layer::StablePrefix)
            .map(|e| format!("{:?}", e.kind))
            .collect()
    };
    assert_eq!(l0(&resumed), l0(&agent));
    let last = rig.provider.requests().pop().unwrap();
    // The last L0 block, before the conduct block that closes the prefix.
    assert_eq!(
        last.system
            .iter()
            .rfind(|b| b.cache && b.text != govrun_govern::floor::CONDUCT)
            .unwrap()
            .text,
        guide.text
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sensors_run_once_per_response_after_the_last_edit() {
    let rig = Rig::new(vec![
        Ok(tools(
            "",
            &[
                (
                    "e1",
                    "edit",
                    json!({"path": "app.py", "old": "x = 1", "new": "x = 2"}),
                ),
                (
                    "e2",
                    "edit",
                    json!({"path": "app.py", "old": "x = 2", "new": "x = 3"}),
                ),
            ],
        )),
        Ok(text("done")),
    ]);
    failing_lint(&rig);
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("edit twice", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert_eq!(rig.observer.sensors.lock().unwrap().len(), 1);
    assert_eq!(
        *rig.observer.sensor_starts.lock().unwrap(),
        vec!["sh lint.sh"]
    );
}

/// A workspace whose lint and type check are slow `sleep`s.
#[cfg(unix)]
fn slow_sensors(rig: &Rig, policy: &str) {
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        "## Commands\n- lint: sleep 30\n- typecheck: sleep 1\n",
    );
    rig.file(".govrun/policy.toml", policy);
    rig.file("app.py", "x = 1\n");
}

#[cfg(unix)]
#[tokio::test]
async fn a_cancelled_sensor_ends_the_turn_as_stopped_by_you() {
    let rig = Rig::new(vec![
        Ok(edit("e1", "x = 1", "x = 2")),
        Ok(text("not reached")),
    ]);
    slow_sensors(&rig, "");
    let cancel = go();
    *rig.observer.cancel_on_sensor.lock().unwrap() = Some(cancel.clone());
    let mut agent = rig.agent(Setup::default());
    let started = std::time::Instant::now();
    let r = agent.run_turn("edit", cancel).await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(r.stop, StopCause::Interrupted);
    assert_eq!(rig.provider.requests().len(), 1);
    assert!(
        rig.observer
            .notes(NoteKind::Error)
            .contains(&govrun_agent::TURN_STOPPED_BY_YOU.to_string())
    );
    // The killed command still gets its row, one-to-one with its start.
    let rows = rig.observer.sensors.lock().unwrap().clone();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].command, "sleep 30");
    assert!(!rows[0].ok);
    assert_eq!(rows[0].first_line, "cancelled");
    assert_eq!(rig.observer.sensor_starts.lock().unwrap().len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn the_sensor_budget_skips_the_rest_with_one_row() {
    let rig = Rig::new(vec![Ok(edit("e1", "x = 1", "x = 2")), Ok(text("done"))]);
    slow_sensors(&rig, "[sensors]\nbudget_secs = 1\n");
    let mut agent = rig.agent(Setup::default());
    let started = std::time::Instant::now();
    let r = agent.run_turn("edit", go()).await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(r.stop, StopCause::EndTurn);
    let rows = rig.observer.sensors.lock().unwrap().clone();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(!rows[0].ok && rows[0].command == "sleep 30");
    assert!(rows[1].skipped);
    assert_eq!(rows[1].row(), "skipped · sensor budget 1 s");
    assert_eq!(rows[1].command, "sleep 1");
    assert_eq!(rows[0].first_line, "cut at budget");
    assert_eq!(rig.observer.sensor_starts.lock().unwrap().len(), rows.len());
}

/// A test cut at the budget was never seen failing: a green run after it
/// does not end the turn as the acceptance check.
#[cfg(unix)]
#[tokio::test]
async fn a_test_cut_at_the_budget_is_not_a_red_acceptance_check() {
    let rig = Rig::new(vec![
        Ok(edit("e1", "one", "two")),
        Ok(tools(
            "",
            &[(
                leak("w1"),
                "write",
                json!({"path": "ok.txt", "content": "ok\n"}),
            )],
        )),
        Ok(text("more edits would follow")),
        Ok(text("done")),
    ]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        "## Commands\n- test: sh slow.sh\n## Options\n- check-first: true\n",
    );
    rig.file(".govrun/policy.toml", "[sensors]\nbudget_secs = 1\n");
    rig.file("slow.sh", "test -f ok.txt && exit 0\nsleep 5\n");
    rig.file("app.py", "def one():\n    pass\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("rename one to two", go()).await.unwrap();
    let rows = rig.observer.sensors.lock().unwrap().clone();
    assert_eq!(rows[0].first_line, "cut at budget", "{rows:?}");
    assert!(rows.iter().any(|v| v.ok), "{rows:?}");
    assert_eq!(rig.provider.requests().len(), 3);
    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(
        !rig.observer
            .notes(NoteKind::Sensor)
            .contains(&"acceptance check green".to_string())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sensors_off_in_the_policy_run_nothing() {
    let rig = Rig::new(vec![Ok(edit("e1", "x = 1", "x = 2")), Ok(text("done"))]);
    failing_lint(&rig);
    rig.file(".govrun/policy.toml", "[sensors]\nenabled = false\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("edit", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(rig.observer.sensor_starts.lock().unwrap().is_empty());
    assert!(rig.observer.sensors.lock().unwrap().is_empty());
    // Off by the repository's policy, not the user's: said once.
    assert_eq!(
        rig.observer.notes(NoteKind::Sensor),
        vec!["sensors off · repo policy".to_string()]
    );
    assert!(
        !rig.audit
            .kinds()
            .into_iter()
            .any(|k| matches!(k, EventKind::SensorRan { .. }))
    );
}

#[test]
fn sensor_settings_parse_from_the_policy() {
    use govrun_agent::harness::{SensorSettings, sensor_settings_from_toml};
    use std::time::Duration;
    assert_eq!(
        sensor_settings_from_toml("[model]\nwindow = 1\n").unwrap(),
        SensorSettings::default()
    );
    assert_eq!(SensorSettings::default().budget, Duration::from_secs(60));
    let s = sensor_settings_from_toml("[sensors]\nenabled = false\nbudget_secs = 5\n").unwrap();
    assert!(!s.enabled);
    assert_eq!(s.budget, Duration::from_secs(5));
    assert!(sensor_settings_from_toml("[sensors]\nbudget_secs = 0\n").is_err());
    assert!(sensor_settings_from_toml("[sensors]\nbudget = 5\n").is_err());
    assert!(sensor_settings_from_toml("[sensors]\nenabled = \"no\"\n").is_err());
}

#[test]
fn the_user_config_wins_over_the_repo_policy_key_by_key() {
    use govrun_agent::harness::{SensorKeys, resolve_sensor_settings};
    use std::time::Duration;
    let keys = |enabled, budget_secs| SensorKeys {
        enabled,
        budget_secs,
    };
    // Repo off, user silent: off, and the pane is told.
    let s = resolve_sensor_settings(&keys(Some(false), Some(5)), &keys(None, None));
    assert!(!s.enabled && s.off_by_repo);
    assert_eq!(s.budget, Duration::from_secs(5));
    // User on wins over repo off; user budget wins.
    let s = resolve_sensor_settings(&keys(Some(false), Some(5)), &keys(Some(true), Some(90)));
    assert!(s.enabled && !s.off_by_repo);
    assert_eq!(s.budget, Duration::from_secs(90));
    // User off: off, but not the repo's doing.
    let s = resolve_sensor_settings(&keys(None, None), &keys(Some(false), None));
    assert!(!s.enabled && !s.off_by_repo);
    assert_eq!(s.budget, Duration::from_secs(60));
    // A zero user budget counts as unset.
    let s = resolve_sensor_settings(&keys(None, Some(7)), &keys(None, Some(0)));
    assert_eq!(s.budget, Duration::from_secs(7));
}

#[tokio::test]
async fn guides_go_into_l0_once_per_session_and_the_map_into_l1() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two"))]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        "## Goal\nShip it.\n## Rules\n- small diffs\n",
    );
    std::fs::create_dir_all(rig.ws.join("src")).unwrap();
    rig.file("src/lib.rs", "pub fn alpha() {}\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("look at src/lib.rs", go()).await.unwrap();
    agent.run_turn("and again", go()).await.unwrap();

    let reqs = rig.provider.requests();
    let sys: Vec<&str> = reqs[0].system.iter().map(|b| b.text.as_str()).collect();
    assert!(
        sys.iter()
            .any(|t| t.contains("Ship it.") && t.contains("- small diffs"))
    );
    assert!(sys.iter().any(|t| t.starts_with("How to work here:")));
    let l1 = reqs[0].system.iter().find(|b| !b.cache).unwrap();
    assert!(
        l1.text.contains("src/lib.rs (1 lines): alpha"),
        "{}",
        l1.text
    );
    // Same prefix on the second turn: the cache holds.
    assert_eq!(
        reqs[0].system.iter().filter(|b| b.cache).count(),
        reqs[1].system.iter().filter(|b| b.cache).count()
    );
    let g = guides(&rig);
    assert_eq!(g.iter().filter(|s| *s == "brief").count(), 1, "{g:?}");
    assert_eq!(g.iter().filter(|s| *s == "tools").count(), 1, "{g:?}");
    assert_eq!(g.iter().filter(|s| *s == "repo-map").count(), 1, "{g:?}");
}

#[tokio::test]
async fn the_harness_is_off_when_sensors_are_off() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.sensors = false),
        ..Setup::default()
    });
    agent.run_turn("hi", go()).await.unwrap();
    assert!(guides(&rig).is_empty());
    assert!(
        !agent
            .ledger()
            .entries()
            .iter()
            .any(|e| matches!(e.kind, EntryKind::Guide { .. } | EntryKind::RepoMap))
    );
    assert!(!rig.ws.join(".govrun/map.json").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_missing_linter_never_reaches_stuck() {
    let rig = Rig::new(vec![
        Ok(edit("e1", "x = 1", "x = 2")),
        Ok(edit("e2", "x = 2", "x = 3")),
        Ok(edit("e3", "x = 3", "x = 4")),
        Ok(text("done")),
    ]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        "## Commands\nlint: ruff-that-is-not-installed check\n",
    );
    rig.file("app.py", "x = 1\n");
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("tidy app.py", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(agent.issue_proposals().is_empty());
    assert!(rig.observer.notes(NoteKind::Guide).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn secrets_in_sensor_output_never_reach_the_model_or_the_log() {
    let rig = Rig::new(vec![Ok(edit("e1", "x = 1", "x = 2")), Ok(text("done"))]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(".govrun/brief.md", "## Commands\ntest: sh t.sh\n");
    rig.file(
        "t.sh",
        "echo 'test t ... FAILED'\necho \"thread 't' panicked at app.py:1:1:\"\necho 'token sk-ant-api03-abcdefghijklmnop'\nexit 101\n",
    );
    rig.file("app.py", "x = 1\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("edit app.py", go()).await.unwrap();
    let note = last_user_text(&rig.provider.requests()[1]);
    assert!(note.contains("test:t"), "{note}");
    assert!(!note.contains("sk-ant-"), "{note}");
    let log = std::fs::read_to_string(agent.session().path()).unwrap();
    assert!(!log.contains("sk-ant-"), "session log leaks a secret");
    assert!(
        agent
            .ledger()
            .entries()
            .iter()
            .all(|e| !e.text.contains("sk-ant-"))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_workspace_reached_through_a_symlink_still_pins_at_fire_two() {
    let rig = Rig::new(vec![
        Ok(edit("e1", "x = 1", "x = 2")),
        Ok(edit("e2", "x = 2", "x = 3")),
        Ok(text("done")),
    ]);
    failing_lint(&rig);
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("ws");
    std::os::unix::fs::symlink(&rig.ws, &link).unwrap();
    let mut agent = rig.agent(Setup {
        cfg: Box::new(move |c| c.workspace = link.clone()),
        ..Setup::default()
    });
    let r = agent.run_turn("tidy app.py", go()).await.unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(
        rig.observer
            .notes(NoteKind::Guide)
            .contains(&"guide pinned · F401".to_string())
    );
}

async fn check_first_run(option: bool, ok_exists: bool) -> (Rig, govrun_agent::TurnReport) {
    let rig = Rig::new(vec![
        Ok(edit("e1", "one", "two")),
        Ok(tools(
            "",
            &[(
                leak("w1"),
                "write",
                json!({"path": "ok.txt", "content": "ok\n"}),
            )],
        )),
        Ok(text("more edits would follow")),
        Ok(text("done")),
    ]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    rig.file(
        ".govrun/brief.md",
        &format!("## Commands\n- test: test -f ok.txt\n## Options\n- check-first: {option}\n"),
    );
    rig.file("app.py", "def one():\n    pass\n");
    if ok_exists {
        rig.file("ok.txt", "already\n");
    }
    let mut agent = rig.agent(Setup::default());
    let r = agent.run_turn("rename one to two", go()).await.unwrap();
    (rig, r)
}

#[cfg(unix)]
#[tokio::test]
async fn check_first_prefaces_the_task_and_green_after_red_ends_the_turn() {
    // Red (ok.txt missing after the edit), then green (written): the turn ends.
    let (rig, r) = check_first_run(true, false).await;
    let reqs = rig.provider.requests();
    let first = format!("{:?}", reqs[0].messages);
    assert!(
        first.contains("Before editing, write the acceptance check"),
        "{first}"
    );
    assert_eq!(r.stop, govrun_agent::StopCause::EndTurn);
    assert_eq!(reqs.len(), 2, "the turn went on after the check was green");
    assert!(
        rig.observer
            .notes(NoteKind::Sensor)
            .contains(&"acceptance check green".to_string())
    );
    // The runs are in the session log for doctor and /gc.
    let dir = rig.ws.join(".govrun/sessions");
    // The log, not its `.lock` sibling.
    let path = dir
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .unwrap();
    let log = std::fs::read_to_string(path).unwrap();
    assert!(log.contains("\"t\":\"sensor\""), "{log}");

    // Green from the start was never seen failing: the turn goes on.
    let (rig, _) = check_first_run(true, true).await;
    assert_eq!(rig.provider.requests().len(), 3);
    assert!(
        !rig.observer
            .notes(NoteKind::Sensor)
            .contains(&"acceptance check green".to_string())
    );

    // Option off: no preface, no stop.
    let (rig, r) = check_first_run(false, false).await;
    let reqs = rig.provider.requests();
    assert!(!format!("{:?}", reqs[0].messages).contains("acceptance check"));
    assert_eq!(r.stop, govrun_agent::StopCause::EndTurn);
    assert_eq!(reqs.len(), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn each_sensor_command_is_audited_as_a_started_finished_pair() {
    let rig = Rig::new(vec![Ok(edit("e1", "x = 1", "x = 2")), Ok(text("done"))]);
    failing_lint(&rig);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("tidy app.py", go()).await.unwrap();
    let kinds = rig.audit.kinds();
    let started: Vec<&String> = kinds
        .iter()
        .filter_map(|k| match k {
            EventKind::SensorStarted { command } => Some(command),
            _ => None,
        })
        .collect();
    let finished: Vec<(&String, bool)> = kinds
        .iter()
        .filter_map(|k| match k {
            EventKind::SensorFinished { command, ok, .. } => Some((command, *ok)),
            _ => None,
        })
        .collect();
    assert!(!started.is_empty(), "{kinds:?}");
    assert_eq!(started.len(), finished.len(), "{kinds:?}");
    let lint = finished
        .iter()
        .find(|(c, _)| c.contains("lint.sh"))
        .unwrap_or_else(|| panic!("{kinds:?}"));
    assert!(!lint.1, "the failing lint is not ok");
    let s = kinds
        .iter()
        .position(
            |k| matches!(k, EventKind::SensorStarted { command } if command.contains("lint.sh")),
        )
        .unwrap();
    let f = kinds
        .iter()
        .position(|k| matches!(k, EventKind::SensorFinished { command, .. } if command.contains("lint.sh")))
        .unwrap();
    assert!(s < f);
}
