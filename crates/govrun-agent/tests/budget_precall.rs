//! The session budget is checked before each priced call: a call whose
//! worst case could pass the limit is capped, or not sent.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use govrun_agent::{NoteKind, OutsideSpend, StopCause};
use govrun_context::{Entry, FakeSummarizer, StructuredSummary, Summarizer};
use govrun_core::budget::{Limits, SpendBudget};
use govrun_provider::{
    Block, Catalog, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);
const D: u64 = 1_000_000;

fn go() -> CancellationToken {
    CancellationToken::new()
}

/// Answers once with a reply that uses the whole reply allowance it was
/// given, and a small cache write: the most a call can be billed for
/// when the input estimate holds.
struct FullReply {
    model: ModelInfo,
    requests: Mutex<Vec<Request>>,
}

#[async_trait::async_trait]
impl Provider for FullReply {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        self.requests.lock().unwrap().push(req.clone());
        let usage = Usage {
            input: 0,
            output: req.max_output,
            cache_read: 0,
            cache_write: 500,
        };
        sink.event(StreamEvent::TextDelta("ok".to_string()));
        sink.event(StreamEvent::Done(usage));
        Ok(Response {
            usage_reported: true,
            blocks: vec![Block::Text("ok".to_string())],
            stop: StopReason::EndTurn,
            usage,
            model: MODEL.to_string(),
        })
    }
}

fn bundled() -> ModelInfo {
    Catalog::bundled().get(MODEL).unwrap().clone()
}

#[tokio::test]
async fn a_call_whose_input_could_pass_the_limit_is_never_sent() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_cost_micro_usd = Some(D / 100)),
        ..Setup::default()
    });
    // About 5k tokens at the cache-write price: well over $0.01.
    let big = "word ".repeat(5_000);
    let r = tokio::time::timeout(WAIT, agent.run_turn(&big, go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert!(rig.provider.requests().is_empty(), "the call was sent");
    assert_eq!(agent.session_cost(), 0);
    let notes = rig.observer.notes(NoteKind::Budget);
    assert!(
        notes
            .iter()
            .any(|n| n == "budget: the next call could pass $0.01 · stopped before sending it"),
        "{notes:?}"
    );
    // One note for the stop: the generic line is for the after-call stop.
    assert!(
        !notes.iter().any(|n| n == "turn stopped: budget"),
        "{notes:?}"
    );
}

#[tokio::test]
async fn the_session_budget_stops_a_call_before_it_is_sent() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup::default());
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: Some(D / 100),
            month: None,
        },
        Limits::default(),
        0,
    ));
    let big = "word ".repeat(5_000);
    let r = tokio::time::timeout(WAIT, agent.run_turn(&big, go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert!(rig.provider.requests().is_empty(), "the call was sent");
    let notes = rig.observer.notes(NoteKind::Budget);
    assert!(
        notes
            .iter()
            .any(|n| n == "budget: the next call could pass $0.01 · stopped before sending it · /budget raises it"),
        "{notes:?}"
    );
}

#[tokio::test]
async fn the_reply_allowance_is_capped_to_what_is_left() {
    let mut rig = Rig::new(Vec::new());
    let provider = Arc::new(FullReply {
        model: bundled(),
        requests: Mutex::new(Vec::new()),
    });
    // The rig's fake stays unused; the agent talks to `provider`.
    rig.provider = FakeProvider::new(Vec::new());
    let limit = D / 10; // $0.10: the input fits, a 16k reply at $10/M does not
    let setup = Setup {
        cfg: Box::new(move |c| c.max_cost_micro_usd = Some(limit)),
        ..Setup::default()
    };
    let mut cfg = rig.config();
    (setup.cfg)(&mut cfg);
    let mut deps = rig.deps(&setup);
    deps.provider = provider.clone();
    let mut agent = govrun_agent::Agent::from_deps(cfg, deps).unwrap();
    let r = tokio::time::timeout(WAIT, agent.run_turn("hi", go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    let reqs = provider.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1, "the call was not sent: {:?}", r.stop);
    let max = reqs[0].max_output;
    assert!(max < 16_000, "max_output not capped: {max}");
    assert!(max >= 256, "max_output below the floor: {max}");
    assert!(
        agent.session_cost() <= limit,
        "spent {} of {limit}",
        agent.session_cost()
    );
}

#[tokio::test]
async fn a_model_with_no_price_is_never_stopped_or_capped() {
    let rig = Rig::new(vec![Ok(text("free"))]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_cost_micro_usd = Some(1)),
        ..Setup::default()
    });
    // A local model's price: nothing.
    let mut free = agent.model().clone();
    free.input_per_mtok = 0.0;
    free.output_per_mtok = 0.0;
    free.cache_read_per_mtok = 0.0;
    free.cache_write_per_mtok = 0.0;
    assert!(agent.reprice(&free));
    let big = "word ".repeat(5_000);
    let r = tokio::time::timeout(WAIT, agent.run_turn(&big, go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].max_output, 16_000);
}

#[tokio::test]
async fn no_budget_leaves_the_request_unchanged() {
    let rig = Rig::new(vec![Ok(text("fine"))]);
    let mut agent = rig.agent(Setup::default());
    let big = "word ".repeat(5_000);
    let r = tokio::time::timeout(WAIT, agent.run_turn(&big, go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].max_output, 16_000);
}

/// What a live child still holds is not the parent's to spend.
#[tokio::test]
async fn a_live_childs_reserved_share_is_not_the_parents_to_spend() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup::default());
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: Some(D / 10),
            month: None,
        },
        Limits::default(),
        0,
    ));
    // $0.10 limit, $0.099 held by a live child: $0.001 is left, under
    // the input of the next call.
    agent.set_outside_spend(OutsideSpend {
        other: Arc::new(|| 0),
        children: Arc::new(|| 0),
        reserved: Arc::new(|| 99_000),
    });
    let r = tokio::time::timeout(WAIT, agent.run_turn("hi", go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert!(rig.provider.requests().is_empty(), "the call was sent");
}

/// Records the budget reading the agent hands its summarizer.
#[derive(Default)]
struct RoomSpy {
    left: Mutex<Option<govrun_context::BudgetLeftFn>>,
}

impl RoomSpy {
    fn read(&self) -> Option<u64> {
        let f = self
            .left
            .lock()
            .unwrap()
            .clone()
            .expect("no budget reading");
        f()
    }
}

impl Summarizer for RoomSpy {
    fn summarize(
        &self,
        entries: &[&Entry],
        previous: Option<&StructuredSummary>,
    ) -> StructuredSummary {
        FakeSummarizer::default().summarize(entries, previous)
    }

    fn set_budget_left(&self, left: govrun_context::BudgetLeftFn) {
        *self.left.lock().unwrap() = Some(left);
    }
}

/// The automatic summarizer prices its own call: it is told what is
/// left, the agent's cap, the user's budget, outside spend and live
/// children's shares all counted.
#[tokio::test]
async fn the_summarizer_is_told_what_is_left() {
    let rig = Rig::new(vec![Ok(text("one"))]);
    let spy = Arc::new(RoomSpy::default());
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_cost_micro_usd = Some(D)),
        summarizer: Some(spy.clone()),
        ..Setup::default()
    });
    assert_eq!(spy.read(), Some(D));
    tokio::time::timeout(WAIT, agent.run_turn("hi", go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    let spent = agent.session_cost();
    assert!(spent > 0);
    assert_eq!(spy.read(), Some(D - spent));
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: Some(D / 2),
            month: None,
        },
        Limits::default(),
        0,
    ));
    let outside = Arc::new(AtomicU64::new(1_000));
    let o = outside.clone();
    agent.set_outside_spend(OutsideSpend {
        other: Arc::new(move || o.load(Ordering::Relaxed)),
        children: Arc::new(|| 2_000),
        reserved: Arc::new(|| 3_000),
    });
    assert_eq!(spy.read(), Some(D / 2 - spent - 1_000 - 2_000 - 3_000));
    outside.store(10_000, Ordering::Relaxed);
    assert_eq!(spy.read(), Some(D / 2 - spent - 10_000 - 2_000 - 3_000));
}

/// The agent's own cap (a subagent's share) counts what its own children
/// spent and still hold.
#[tokio::test]
async fn the_own_cap_counts_what_children_spent_and_hold() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_cost_micro_usd = Some(D / 10)),
        ..Setup::default()
    });
    agent.set_outside_spend(OutsideSpend {
        other: Arc::new(|| 0),
        children: Arc::new(|| 50_000),
        reserved: Arc::new(|| 49_000),
    });
    assert_eq!(agent.budget_room(), Some((1_000, D / 10)));
    let r = tokio::time::timeout(WAIT, agent.run_turn("hi", go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert!(rig.provider.requests().is_empty(), "the call was sent");
}

/// The own cap (a bench run's cap, a child's share) counts the spend
/// made for the agent outside its calls: the summarizer's.
#[tokio::test]
async fn the_own_cap_counts_the_summarizers_spend() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.max_cost_micro_usd = Some(D / 10)),
        ..Setup::default()
    });
    let summaries = Arc::new(AtomicU64::new(0));
    let s = summaries.clone();
    agent.set_outside_spend(OutsideSpend {
        other: Arc::new(move || s.load(Ordering::Relaxed)),
        children: Arc::new(|| 0),
        reserved: Arc::new(|| 0),
    });
    summaries.store(99_000, Ordering::Relaxed);
    assert_eq!(agent.budget_room(), Some((1_000, D / 10)));
}

/// The note names how to raise the limit that binds, as the 80 % warning
/// does: the month's is in the config.
#[tokio::test]
async fn the_month_budget_note_says_where_it_is_raised() {
    let rig = Rig::new(vec![Ok(text("never"))]);
    let mut agent = rig.agent(Setup::default());
    agent.set_spend_budget(SpendBudget::new(
        Limits {
            session: Some(D),
            month: Some(2 * D),
        },
        Limits::default(),
        2 * D - D / 100,
    ));
    let big = "word ".repeat(5_000);
    let r = tokio::time::timeout(WAIT, agent.run_turn(&big, go()))
        .await
        .expect("turn within 20 s")
        .unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    let notes = rig.observer.notes(NoteKind::Budget);
    assert!(
        notes.iter().any(|n| n
            == "budget: the next call could pass $2.00 · stopped before sending it · [budget] month_usd in the config raises it"),
        "{notes:?}"
    );
}
