//! Waiting out a provider's usage limit: the turn sleeps until the reset
//! time (or tries again at intervals), then goes on; Esc stops it; the
//! cap and the switch end it as before.

mod common;

use std::time::{Duration, Instant};

use common::*;
use govrun_agent::StopCause;
use govrun_core::EventKind;
use govrun_core::limits::LimitWait;
use govrun_provider::ProviderError;
use tokio_util::sync::CancellationToken;

fn limited(after: Option<Duration>) -> Result<govrun_provider::Response, ProviderError> {
    Err(ProviderError::RateLimited { retry_after: after })
}

fn wait(enabled: bool, max: Duration, every: Duration) -> LimitWait {
    LimitWait {
        enabled,
        max_wait: max,
        retry_every: every,
        jitter_max: Duration::ZERO,
        min_reset_wait: Duration::from_millis(500),
    }
}

fn setup(w: LimitWait) -> Setup {
    Setup {
        cfg: Box::new(move |c| {
            c.limit_wait = w;
            c.sensors = false;
        }),
        ..Setup::default()
    }
}

fn limit_events(rig: &Rig) -> Vec<(String, bool, String)> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::LimitWait {
                provider,
                until,
                reason,
            } => Some((provider, until.is_some(), reason)),
            _ => None,
        })
        .collect()
}

fn limit_flags(rig: &Rig) -> Vec<String> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::Flag { rule, what, .. } if rule == govrun_core::limits::LIMIT_RULE => {
                Some(what)
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_reset_time_is_waited_out_then_the_same_call_goes_again() {
    let rig = Rig::new(vec![
        limited(Some(Duration::from_secs(2))),
        Ok(text("finished after the reset")),
    ]);
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_secs(60),
        Duration::from_secs(300),
    )));
    let t0 = Instant::now();
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
    // One refused call, one after the reset: nothing went out meanwhile,
    // and the second is the same request.
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        format!("{:?}", reqs[0].messages),
        format!("{:?}", reqs[1].messages)
    );
    let lines = rig.observer.limit_lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let first = lines[0].clone().unwrap();
    assert!(
        first.starts_with("waiting for the limit to reset · resumes at ")
            && first.ends_with(" · Esc stops waiting"),
        "{first}"
    );
    assert_eq!(lines[1], None);
    let events = limit_events(&rig);
    assert_eq!(
        events,
        vec![(
            "anthropic".to_string(),
            true,
            govrun_core::limits::REASON_RESET.to_string()
        )]
    );
    let flags = limit_flags(&rig);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with("resumed after a limit · waited "),
        "{flags:?}"
    );
    // The wait is recorded before the call that went through.
    let kinds = rig.audit.kinds();
    let at_wait = kinds
        .iter()
        .position(|k| matches!(k, EventKind::LimitWait { .. }))
        .unwrap();
    let at_call = kinds
        .iter()
        .position(|k| matches!(k, EventKind::ModelCall { .. }))
        .unwrap();
    assert!(at_wait < at_call);
}

#[tokio::test]
async fn a_reset_of_zero_waits_the_floor_and_is_recorded_once() {
    assert_eq!(LimitWait::default().min_reset_wait, Duration::from_secs(30));
    let rig = Rig::new(vec![
        limited(Some(Duration::ZERO)),
        limited(Some(Duration::ZERO)),
        Ok(text("through")),
    ]);
    let mut w = wait(true, Duration::from_secs(60), Duration::from_secs(300));
    w.min_reset_wait = Duration::from_secs(1);
    let mut agent = rig.agent(setup(w));
    let t0 = Instant::now();
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    // Two waits of at least the floor each, never an immediate retry.
    assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
    assert_eq!(rig.provider.requests().len(), 3);
    // One row: the reset time did not move past a round.
    assert_eq!(limit_events(&rig).len(), 1, "{:?}", limit_events(&rig));
}

#[tokio::test]
async fn spend_that_reached_the_budget_during_a_wait_stops_the_turn() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let rig = Rig::new(vec![
        limited(Some(Duration::from_millis(100))),
        Ok(text("never")),
    ]);
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_secs(60),
        Duration::from_secs(300),
    )));
    let outside = Arc::new(AtomicU64::new(0));
    let o = outside.clone();
    agent.set_outside_spend(govrun_agent::OutsideSpend {
        other: Arc::new(move || o.load(Ordering::Relaxed)),
        children: Arc::new(|| 0),
        reserved: Arc::new(|| 0),
    });
    let mut b = agent.spend_budget();
    b.set_session(1_000_000).unwrap();
    agent.set_spend_budget(b);
    // A subagent spends past the limit while the turn waits.
    *rig.observer.on_limit.lock().unwrap() = Some((outside.clone(), 2_000_000));
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::Budget);
    assert_eq!(rig.provider.requests().len(), 1);
}

/// A limit wait, `spent` added outside the turn while it waits, on a
/// $1.00 session budget: the retry is checked again before it goes out.
async fn retry_after_spend(spent: u64) -> (Rig, govrun_agent::TurnReport) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let rig = Rig::new(vec![
        limited(Some(Duration::from_millis(100))),
        Ok(text("through")),
    ]);
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_secs(60),
        Duration::from_secs(300),
    )));
    let outside = Arc::new(AtomicU64::new(0));
    let o = outside.clone();
    agent.set_outside_spend(govrun_agent::OutsideSpend {
        other: Arc::new(move || o.load(Ordering::Relaxed)),
        children: Arc::new(|| 0),
        reserved: Arc::new(|| 0),
    });
    let mut b = agent.spend_budget();
    b.set_session(1_000_000).unwrap();
    agent.set_spend_budget(b);
    *rig.observer.on_limit.lock().unwrap() = Some((outside.clone(), spent));
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        agent.run_turn("long task", CancellationToken::new()),
    )
    .await
    .expect("turn within 20 s")
    .unwrap();
    (rig, r)
}

#[tokio::test]
async fn a_retry_that_could_pass_the_budget_after_a_wait_is_not_sent() {
    // $0.995 spent while waiting: $0.005 is under the retry's input.
    let (rig, r) = retry_after_spend(995_000).await;
    assert_eq!(r.stop, StopCause::Budget);
    assert_eq!(rig.provider.requests().len(), 1, "the retry was sent");
}

#[tokio::test]
async fn a_retry_after_a_wait_is_capped_to_what_is_left_then() {
    // $0.90 spent while waiting: the retry's reply allowance shrinks.
    let (rig, r) = retry_after_spend(900_000).await;
    assert_eq!(r.stop, StopCause::EndTurn);
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[1].max_output < reqs[0].max_output,
        "{} then {}",
        reqs[0].max_output,
        reqs[1].max_output
    );
}

#[tokio::test]
async fn without_a_reset_time_it_tries_at_intervals() {
    let rig = Rig::new(vec![limited(None), limited(None), Ok(text("through"))]);
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_secs(10),
        Duration::from_millis(50),
    )));
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::EndTurn);
    assert_eq!(rig.provider.requests().len(), 3);
    let lines = rig.observer.limit_lines.lock().unwrap().clone();
    assert_eq!(
        lines,
        vec![
            Some("waiting for the limit to clear · tried 1 time · next in 0 s".to_string()),
            Some("waiting for the limit to clear · tried 2 times · next in 0 s".to_string()),
            None,
        ]
    );
    // One event for the wait, not one per try.
    assert_eq!(
        limit_events(&rig),
        vec![(
            "anthropic".to_string(),
            false,
            govrun_core::limits::REASON_UNKNOWN.to_string()
        )]
    );
    assert_eq!(limit_flags(&rig).len(), 1);
}

#[tokio::test]
async fn the_cap_ends_the_wait_and_the_turn_fails_as_before() {
    let rig = Rig::new((0..40).map(|_| limited(None)).collect());
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_millis(150),
        Duration::from_millis(50),
    )));
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::ProviderError);
    let calls = rig.provider.requests().len();
    assert!((2..=6).contains(&calls), "{calls}");
    let flags = limit_flags(&rig);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with("gave up waiting for a limit"),
        "{flags:?}"
    );
    assert!(
        rig.observer
            .notes(govrun_agent::NoteKind::Error)
            .iter()
            .any(|n| n == "model call failed: rate limited"),
        "{:?}",
        rig.observer.notes(govrun_agent::NoteKind::Error)
    );
}

#[tokio::test]
async fn a_reset_past_the_cap_fails_at_once() {
    let rig = Rig::new(vec![limited(Some(Duration::from_secs(3600)))]);
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_secs(60),
        Duration::from_secs(300),
    )));
    let t0 = Instant::now();
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::ProviderError);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(rig.provider.requests().len(), 1);
    // The first try's give-up is recorded too.
    let flags = limit_flags(&rig);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with("gave up waiting for a limit"),
        "{flags:?}"
    );
    assert!(
        rig.observer
            .notes(govrun_agent::NoteKind::Error)
            .iter()
            .any(|n| n.contains("past the wait cap of 1 min")),
        "{:?}",
        rig.observer.notes(govrun_agent::NoteKind::Error)
    );
}

#[tokio::test]
async fn esc_stops_the_wait_and_the_turn() {
    let rig = Rig::new(vec![limited(Some(Duration::from_secs(30))), Ok(text("no"))]);
    let mut agent = rig.agent(setup(wait(
        true,
        Duration::from_secs(60),
        Duration::from_secs(300),
    )));
    let cancel = CancellationToken::new();
    *rig.observer.cancel_on_limit.lock().unwrap() = Some(cancel.clone());
    let t0 = Instant::now();
    let r = agent.run_turn("long task", cancel).await.unwrap();
    assert_eq!(r.stop, StopCause::Interrupted);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(rig.provider.requests().len(), 1);
    let flags = limit_flags(&rig);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert!(
        flags[0].starts_with("stopped waiting for a limit"),
        "{flags:?}"
    );
    let lines = rig.observer.limit_lines.lock().unwrap().clone();
    assert_eq!(lines.last(), Some(&None));
}

#[tokio::test]
async fn switched_off_a_limit_fails_the_turn_as_before() {
    let rig = Rig::new(vec![limited(Some(Duration::from_secs(1))), Ok(text("no"))]);
    let mut agent = rig.agent(setup(wait(
        false,
        Duration::from_secs(60),
        Duration::from_secs(300),
    )));
    let r = agent
        .run_turn("long task", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.stop, StopCause::ProviderError);
    assert_eq!(rig.provider.requests().len(), 1);
    assert!(limit_events(&rig).is_empty());
    assert!(rig.observer.limit_lines.lock().unwrap().is_empty());
}
