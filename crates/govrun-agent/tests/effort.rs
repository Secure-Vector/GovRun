mod common;

use common::*;
use govrun_agent::{Agent, SessionLine};
use govrun_provider::{Catalog, Effort, EffortMap, Provider};
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn every_turn_request_carries_the_configured_level() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("e1", "a.txt")])),
        Ok(text("done")),
    ]);
    rig.file("a.txt", "x\n");
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.effort = Some(Effort::High)),
        ..Setup::default()
    });
    assert_eq!(agent.effort(), Some(Effort::High));
    agent.run_turn("go", go()).await.unwrap();
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs.iter().all(|r| r.effort == Some(Effort::High)));
}

#[tokio::test]
async fn unset_effort_sends_none() {
    let rig = Rig::new(vec![Ok(text("done"))]);
    let mut agent = rig.agent(Setup::default());
    assert_eq!(agent.effort(), None);
    agent.run_turn("go", go()).await.unwrap();
    assert_eq!(rig.provider.requests()[0].effort, None);
}

#[tokio::test]
async fn set_effort_takes_effect_on_the_next_call_not_the_sent_one() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two")), Ok(text("three"))]);
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("one", go()).await.unwrap();
    agent.set_effort(Some(Effort::Low));
    // The call already sent keeps the level it went out with.
    assert_eq!(rig.provider.requests()[0].effort, None);
    agent.run_turn("two", go()).await.unwrap();
    agent.set_effort(None);
    agent.run_turn("three", go()).await.unwrap();
    let levels: Vec<_> = rig.provider.requests().iter().map(|r| r.effort).collect();
    assert_eq!(levels, [None, Some(Effort::Low), None]);
    // Each change is a model line in the log.
    let starts: Vec<_> = agent
        .session()
        .lines()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            SessionLine::Start { effort, .. } => Some(effort),
            _ => None,
        })
        .collect();
    assert_eq!(starts, [None, Some(Effort::Low), None]);
}

#[test]
fn effort_status_gives_the_three_words() {
    // The bundled model maps every level.
    let rig = Rig::new(vec![]);
    assert_eq!(rig.provider.model().effort, EffortMap::AnthropicEffort);
    let mut agent = rig.agent(Setup::default());
    assert_eq!(agent.effort_status(), "effort –");
    for level in Effort::ALL {
        agent.set_effort(Some(level));
        assert_eq!(agent.effort_status(), format!("effort {level}"));
    }
    // A model that cannot map a level: set, but nothing is sent.
    let mut rig = Rig::new(vec![]);
    let mut model = Catalog::bundled().get(MODEL).unwrap().clone();
    model.effort = EffortMap::None;
    rig.provider = FakeProvider::with_model(model, vec![]);
    let mut agent = rig.agent(Setup::default());
    assert_eq!(agent.effort_status(), "effort –");
    agent.set_effort(Some(Effort::High));
    assert_eq!(agent.effort_status(), "effort n/a");
    agent.set_effort(None);
    assert_eq!(agent.effort_status(), "effort –");
}

#[tokio::test]
async fn resume_restores_the_logged_level() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two"))]);
    let path = {
        let mut agent = rig.agent(Setup::default());
        agent.set_effort(Some(Effort::Max));
        agent.run_turn("one", go()).await.unwrap();
        agent.session().path().to_path_buf()
    };
    let mut agent = Agent::resume(rig.config(), rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(agent.effort(), Some(Effort::Max));
    agent.run_turn("two", go()).await.unwrap();
    assert_eq!(
        rig.provider.requests().last().unwrap().effort,
        Some(Effort::Max)
    );
}

#[tokio::test]
async fn an_old_log_without_the_field_still_resumes() {
    let rig = Rig::new(vec![Ok(text("again"))]);
    let path = rig.ws.join(".govrun/sessions/old.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old = [
        r#"{"t":"start","model":"claude-sonnet-5","window":200000,"cwd":"/w","ts":"2026-01-01T00:00:00Z"}"#,
        r#"{"t":"user","turn":1,"text":"hello"}"#,
        r#"{"t":"assistant","turn":1,"blocks":[{"Text":"hi"}]}"#,
    ];
    std::fs::write(&path, old.join("\n") + "\n").unwrap();
    let lines = govrun_agent::SessionLog::read(&path).unwrap();
    assert!(matches!(
        lines.first(),
        Some(SessionLine::Start { effort: None, .. })
    ));
    // No level in the log: the configured one stands.
    let mut cfg = rig.config();
    cfg.effort = Some(Effort::Medium);
    let mut agent = Agent::resume(cfg, rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(agent.turns_run(), 1);
    assert_eq!(agent.effort(), Some(Effort::Medium));
    agent.run_turn("again", go()).await.unwrap();
    assert_eq!(rig.provider.requests()[0].effort, Some(Effort::Medium));
    // A line without the field is also written without it.
    let text = serde_json::to_string(&SessionLine::Start {
        model: "m".into(),
        window: 1,
        cwd: "/".into(),
        ts: "t".into(),
        effort: None,
        effort_off: false,
        provider: None,
    })
    .unwrap();
    assert!(!text.contains("effort"), "{text}");
}

#[tokio::test]
async fn the_cached_prefix_is_the_same_with_and_without_an_effort() {
    let rig = Rig::new(vec![Ok(text("a")), Ok(text("b"))]);
    let mut plain = rig.agent(Setup::default());
    plain.run_turn("same task", go()).await.unwrap();
    let mut high = rig.agent(Setup {
        cfg: Box::new(|c| c.effort = Some(Effort::Max)),
        ..Setup::default()
    });
    high.run_turn("same task", go()).await.unwrap();
    let reqs = rig.provider.requests();
    let (a, b) = (&reqs[0], &reqs[1]);
    assert_eq!((a.effort, b.effort), (None, Some(Effort::Max)));
    assert_eq!(
        serde_json::to_vec(&a.system).unwrap(),
        serde_json::to_vec(&b.system).unwrap()
    );
    assert_eq!(
        serde_json::to_vec(&a.tools).unwrap(),
        serde_json::to_vec(&b.tools).unwrap()
    );
    assert_eq!(a.messages, b.messages);
}

#[tokio::test]
async fn effort_off_survives_a_resume() {
    let rig = Rig::new(vec![Ok(text("one")), Ok(text("two")), Ok(text("three"))]);
    let path = {
        let mut agent = rig.agent(Setup::default());
        agent.set_effort(Some(Effort::High));
        agent.run_turn("one", go()).await.unwrap();
        agent.set_effort(None);
        agent.session().path().to_path_buf()
    };
    let lines = govrun_agent::SessionLog::read(&path).unwrap();
    assert_eq!(govrun_agent::session::effort(&lines), Some(None));
    // The config names a level; the logged off wins.
    let mut cfg = rig.config();
    cfg.effort = Some(Effort::Max);
    let mut agent = Agent::resume(cfg, rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(agent.effort(), None);
    agent.run_turn("two", go()).await.unwrap();
    assert_eq!(rig.provider.requests().last().unwrap().effort, None);
    drop(agent);
    // A second resume still sees the off the first one carried forward.
    let mut cfg = rig.config();
    cfg.effort = Some(Effort::Max);
    let agent = Agent::resume(cfg, rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(agent.effort(), None);
}

#[tokio::test]
async fn a_set_level_survives_a_resume_over_the_config() {
    let rig = Rig::new(vec![Ok(text("one"))]);
    let path = {
        let mut agent = rig.agent(Setup::default());
        agent.set_effort(Some(Effort::High));
        agent.session().path().to_path_buf()
    };
    let mut cfg = rig.config();
    cfg.effort = Some(Effort::Low);
    let agent = Agent::resume(cfg, rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(agent.effort(), Some(Effort::High));
}

#[tokio::test]
async fn a_log_that_never_set_effort_keeps_the_configured_level() {
    let rig = Rig::new(vec![]);
    let path = {
        let agent = rig.agent(Setup::default());
        agent.session().path().to_path_buf()
    };
    let lines = govrun_agent::SessionLog::read(&path).unwrap();
    assert_eq!(govrun_agent::session::effort(&lines), None);
    let mut cfg = rig.config();
    cfg.effort = Some(Effort::Medium);
    let agent = Agent::resume(cfg, rig.deps(&Setup::default()), &path)
        .await
        .unwrap();
    assert_eq!(agent.effort(), Some(Effort::Medium));
}

#[test]
fn the_off_mark_round_trips_and_old_lines_read_as_unmarked() {
    let off = SessionLine::Start {
        model: "m".into(),
        window: 1,
        cwd: "/".into(),
        ts: "t".into(),
        effort: None,
        effort_off: true,
        provider: None,
    };
    let text = serde_json::to_string(&off).unwrap();
    assert!(text.contains(r#""effort_off":true"#), "{text}");
    assert_eq!(serde_json::from_str::<SessionLine>(&text).unwrap(), off);
    let old: SessionLine = serde_json::from_str(
        r#"{"t":"start","model":"m","window":1,"cwd":"/","ts":"t","effort":"high"}"#,
    )
    .unwrap();
    assert!(matches!(
        old,
        SessionLine::Start {
            effort: Some(Effort::High),
            effort_off: false,
            ..
        }
    ));
}

#[cfg(unix)]
#[test]
fn a_symlinked_log_path_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("elsewhere.jsonl");
    std::fs::write(&target, "").unwrap();
    let link = dir.path().join("sessions/s.jsonl");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(govrun_agent::SessionLog::open(&link).is_err());
    // The target was not touched.
    assert_eq!(std::fs::read(&target).unwrap(), b"");
    // A plain path still opens.
    govrun_agent::SessionLog::open(&dir.path().join("sessions/ok.jsonl")).unwrap();
}

#[tokio::test]
async fn the_start_line_records_the_provider() {
    let rig = Rig::new(vec![Ok(text("done"))]);
    let agent = rig.agent(Setup::default());
    let lines = agent.session().lines().unwrap();
    let want = govrun_agent::session::provider_name(agent.model());
    assert!(
        matches!(lines.first(), Some(SessionLine::Start { provider: Some(p), .. }) if *p == want),
        "{lines:?}"
    );
    let cat = Catalog::bundled();
    let name = |id: &str| govrun_agent::session::provider_name(cat.get(id).unwrap());
    assert_eq!(name("claude-opus-5-5"), "anthropic");
    assert_eq!(name("us.anthropic.claude-opus-5-5"), "bedrock");
    assert_eq!(name("deepseek-v4-pro"), "deepseek");
    // An older line reads without it.
    let old: SessionLine =
        serde_json::from_str(r#"{"t":"start","model":"m","window":1,"cwd":"/","ts":"t"}"#).unwrap();
    assert!(matches!(old, SessionLine::Start { provider: None, .. }));
}
