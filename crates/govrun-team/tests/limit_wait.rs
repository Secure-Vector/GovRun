//! A child hitting a usage limit waits as its parent would, under the
//! parent's cap, and the parent hears that a child waits.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{MODEL, ledger};
use govrun_agent::{
    AgentConfig, AgentDeps, AskView, InMemory, NoteKind, StatusLine, StopCause, ToolCallView,
    TurnObserver,
};
use govrun_context::{Budget, FakeSummarizer, MemSpill, SpillStore};
use govrun_core::limits::LimitWait;
use govrun_govern::{Gate, Mode, Policy, VecSink};
use govrun_provider::{
    Block, Catalog, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use govrun_team::{ChildObserver, ChildSpec};
use govrun_tools::{Fence, Limits, Toolbox};
use tokio_util::sync::CancellationToken;

/// Refuses for a limit as scripted, then answers.
struct Limited {
    model: ModelInfo,
    script: Mutex<VecDeque<Option<Duration>>>,
    calls: Mutex<u32>,
}

#[async_trait::async_trait]
impl Provider for Limited {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        _req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        *self.calls.lock().unwrap() += 1;
        if let Some(after) = self.script.lock().unwrap().pop_front() {
            return Err(ProviderError::RateLimited { retry_after: after });
        }
        let usage = Usage {
            input: 0,
            output: 2,
            cache_read: 0,
            cache_write: 0,
        };
        sink.event(StreamEvent::TextDelta("child done".into()));
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("child done".into())],
            stop: StopReason::EndTurn,
            usage,
            model: MODEL.into(),
        })
    }
}

/// The parent's observer: only the children's limit waits.
#[derive(Default)]
struct Parent(Mutex<Vec<(String, bool)>>);

impl TurnObserver for Parent {
    fn text_delta(&self, _s: &str) {}
    fn tool_started(&self, _c: &ToolCallView) {}
    fn tool_finished(&self, _c: &ToolCallView, _o: &str, _v: &str) {}
    fn status(&self, _l: StatusLine) {}
    fn context_line(&self, _l: &str) {}
    fn ask(&self, _a: AskView) {}
    fn note(&self, _k: NoteKind, _t: &str) {}
    fn child_limit_wait(&self, child: &str, waiting: bool) {
        self.0.lock().unwrap().push((child.to_string(), waiting));
    }
}

async fn run_child(script: Vec<Option<Duration>>) -> (StopCause, Arc<Parent>, u32, Duration) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    let parent = Arc::new(Parent::default());
    let id = uuid::Uuid::new_v4();
    let spec = ChildSpec {
        id,
        parent: uuid::Uuid::new_v4(),
        name: "explore-1".into(),
        task: "look around".into(),
        model: MODEL.into(),
        tools: vec!["read".into()],
        budget_micro_usd: None,
        max_turns: 1,
        depth: 1,
        session_log: ws.join(".govrun/sessions/p.explore-1.jsonl"),
        observer: Arc::new(ChildObserver::new("explore-1", parent.clone())),
        lease: None,
        extra_tools: Vec::new(),
        floor: None,
    };
    let provider = Arc::new(Limited {
        model: Catalog::bundled().get(MODEL).unwrap().clone(),
        script: Mutex::new(script.into()),
        calls: Mutex::new(0),
    });
    let spill: Arc<dyn SpillStore + Send + Sync> = Arc::new(MemSpill::default());
    let deps = AgentDeps {
        provider: provider.clone(),
        toolbox: Toolbox::new(Limits::default(), Fence::new(&ws).unwrap(), spill.clone()),
        gate: Gate::new(
            Policy::default(),
            Mode::Observe,
            &ws,
            id,
            Box::new(Arc::new(VecSink::default())),
        ),
        ledger: ledger(Budget::default()),
        spill,
        memory: Arc::new(InMemory::default()),
        summarizer: Arc::new(FakeSummarizer::default()),
        observer: Arc::new(govrun_agent::NullObserver),
    };
    // The parent's config: a one-second cap the child inherits.
    let mut base = AgentConfig::new(&ws, MODEL);
    base.sensors = false;
    base.limit_wait = LimitWait {
        enabled: true,
        max_wait: Duration::from_secs(1),
        retry_every: Duration::from_millis(50),
        jitter_max: Duration::ZERO,
        min_reset_wait: Duration::ZERO,
    };
    assert_eq!(spec.config(&base).limit_wait, base.limit_wait);
    let mut child = spec.build(base, deps).unwrap();
    let t0 = Instant::now();
    let r = child
        .run_turn("look around", CancellationToken::new())
        .await
        .unwrap();
    let calls = *provider.calls.lock().unwrap();
    (r.stop, parent, calls, t0.elapsed())
}

#[tokio::test]
async fn a_child_waits_out_a_limit_and_the_parent_hears_it() {
    let (stop, parent, calls, _) = run_child(vec![Some(Duration::from_millis(200))]).await;
    assert_eq!(stop, StopCause::EndTurn);
    assert_eq!(calls, 2);
    assert_eq!(
        parent.0.lock().unwrap().clone(),
        vec![
            ("explore-1".to_string(), true),
            ("explore-1".to_string(), false)
        ]
    );
}

#[tokio::test]
async fn a_child_waits_only_under_the_parents_cap() {
    // The reset is an hour away; the parent's cap is a second.
    let (stop, parent, calls, took) = run_child(vec![Some(Duration::from_secs(3600))]).await;
    assert_eq!(stop, StopCause::ProviderError);
    assert_eq!(calls, 1);
    assert!(took < Duration::from_secs(5));
    assert!(parent.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_session_childs_wait_lines_reach_the_parent_and_stay_out_of_its_stderr() {
    let parent = Arc::new(Parent::default());
    let observer = ChildObserver::new("explore-2", parent.clone());
    let mark = govrun_team::runner::LIMIT_WAIT_MARK;
    let err = format!("noise\n{mark}on\nmore\n{mark}off\n");
    let kept = govrun_team::runner::read_err(Some(err.as_bytes()), &observer)
        .await
        .unwrap();
    assert_eq!(kept, "noise\nmore\n");
    assert_eq!(
        parent.0.lock().unwrap().clone(),
        vec![
            ("explore-2".to_string(), true),
            ("explore-2".to_string(), false)
        ]
    );
}
