//! The instruction is the first cached block of every request, and the
//! prompt-cache breakpoint stays where it was. Alone in its own test
//! binary: it sets `GOVRUN_HOME`, so no parallel test shares the process.

use std::sync::{Arc, Mutex};

use govrun_native::wiring::{BuildInput, SYSTEM_PROMPT, TeamSetup, build};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamSink, Usage,
};
use govrun_tui::brand::AGENT_PROMPT;
use tokio_util::sync::CancellationToken;

/// Records every request; answers `done`.
struct Capture {
    model: ModelInfo,
    seen: Arc<Mutex<Vec<Request>>>,
}

#[async_trait::async_trait]
impl Provider for Capture {
    fn model(&self) -> &ModelInfo {
        &self.model
    }
    async fn complete(
        &self,
        req: &Request,
        _sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.seen.lock().unwrap().push(req.clone());
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("done".into())],
            stop: StopReason::EndTurn,
            usage: Usage::default(),
            model: self.model.id.clone(),
        })
    }
}

#[tokio::test]
async fn the_prompt_is_the_first_cached_block_and_the_breakpoint_stays_put() {
    // A `&'static str`, the same one the harness sends.
    let _: &'static str = AGENT_PROMPT;
    assert!(std::ptr::eq(SYSTEM_PROMPT, AGENT_PROMPT));

    let home = tempfile::tempdir().unwrap();
    // The only test in this binary: point the config folder at an empty
    // one, never the real user's.
    unsafe { std::env::set_var("GOVRUN_HOME", home.path()) };
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let seen: Arc<Mutex<Vec<Request>>> = Arc::default();
    let s = seen.clone();
    let built = build(BuildInput {
        workspace: ws.to_path_buf(),
        user_config: Some(home.path().join("config.toml")),
        model: "claude-sonnet-5".into(),
        enforce: true,
        auto_approve: false,
        manual: false,
        user_auto: None,
        auto_fallback: false,
        child: false,
        task_id: uuid::Uuid::new_v4(),
        audit: Arc::new(govrun_govern::VecSink::default()),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        observer: Arc::new(govrun_agent::NullObserver),
        providers: Arc::new(move |info: &ModelInfo| {
            Ok(Arc::new(Capture {
                model: info.clone(),
                seen: s.clone(),
            }) as Arc<dyn Provider>)
        }),
        cancel: Arc::new(Mutex::new(CancellationToken::new())),
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        mode: None,
        summary_cost: None,
        team: TeamSetup::Off,
        permissions: Default::default(),
        limit_wait: Default::default(),
        decision: Default::default(),
        goal: Default::default(),
        jobs: Default::default(),
        remember: None,
    })
    .unwrap();
    let model = built.deps.provider.model().clone();
    let mut agent = govrun_agent::Agent::from_deps(built.cfg, built.deps).unwrap();
    agent
        .run_turn("hi", CancellationToken::new())
        .await
        .unwrap();

    let req = seen.lock().unwrap()[0].clone();
    assert_eq!(req.system[0].text, AGENT_PROMPT, "first system block");
    assert!(req.system[0].cache, "inside the cached prefix");
    // On the wire: no breakpoint on the prompt itself; the prefix's one
    // breakpoint sits on the floor's conduct block, after it.
    let body = govrun_provider::anthropic::request_body(&model, &req);
    let sys = body["system"].as_array().unwrap();
    assert_eq!(sys[0]["text"], AGENT_PROMPT);
    assert!(sys[0].get("cache_control").is_none(), "{:?}", sys[0]);
    let marked: Vec<usize> = (0..sys.len())
        .filter(|&i| sys[i].get("cache_control").is_some())
        .collect();
    assert_eq!(marked.len(), 1, "one system breakpoint: {marked:?}");
    assert_eq!(
        sys[marked[0]]["text"],
        govrun_govern::floor::CONDUCT,
        "the breakpoint closes the prefix at the conduct block"
    );
}
