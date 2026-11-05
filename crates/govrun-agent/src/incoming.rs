//! Text that reaches an agent from outside its own turn: messages from
//! other agents of its team, and records it must keep in its log.
//!
//! The host gives the agent an [`IncomingSource`]; the turn loop drains it
//! at the top of every tool round, before the next model call, so a
//! message lands in the running turn without restarting it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use govrun_context::{EntryKind, Layer};
use govrun_govern::Gate;

use crate::Agent;
use crate::observer::TurnObserver;
use crate::session::SessionLine;

/// One item for the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// Shown to the model as a user-role block (already framed by the
    /// sender), and kept in the session log as a `mail:` note.
    Message(String),
    /// Kept in the session log only (a note line such as `mail: sent ...`
    /// or `board: ...`), so a resumed session sees it.
    Record(String),
    /// A line the user typed while the turn ran (steering): a plain user
    /// message after the pending tool results, logged as a user line so a
    /// resumed session replays it in place.
    Steer(String),
    /// A note the user can see in the transcript that the model also
    /// reads (`decided: …` from `/decide`): into the context as a note,
    /// and kept in the session log as itself, so a resumed session has it.
    Note(String),
}

/// Where an agent's incoming items wait until its next tool round.
pub trait IncomingSource: Send + Sync {
    /// Takes everything waiting, in arrival order.
    fn drain(&self) -> Vec<Incoming>;

    /// Puts drained items back at the front, in order (a stopped turn
    /// did not take them); returns what this source does not keep.
    fn put_back(&self, items: Vec<Incoming>) -> Vec<Incoming> {
        items
    }
}

/// Notes for the model's next step (`decided: …`), in order. The harness
/// pushes, the loop takes them at its next step, so a note added between
/// turns reaches the next turn's context. Clones share one queue.
#[derive(Debug, Clone, Default)]
pub struct NoteQueue(Arc<Mutex<VecDeque<String>>>);

impl NoteQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, note: String) {
        if let Ok(mut q) = self.0.lock() {
            q.push_back(note);
        }
    }

    /// Drops every note waiting (`/clear`, `/resume`).
    pub fn clear(&self) {
        if let Ok(mut q) = self.0.lock() {
            q.clear();
        }
    }

    /// The notes waiting, oldest first, without taking them.
    pub fn waiting(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }
}

impl IncomingSource for NoteQueue {
    fn drain(&self) -> Vec<Incoming> {
        self.0
            .lock()
            .map(|mut q| q.drain(..).map(Incoming::Note).collect())
            .unwrap_or_default()
    }

    fn put_back(&self, items: Vec<Incoming>) -> Vec<Incoming> {
        let mut rest = Vec::new();
        if let Ok(mut q) = self.0.lock() {
            for item in items.into_iter().rev() {
                match item {
                    Incoming::Note(t) => q.push_front(t),
                    other => rest.insert(0, other),
                }
            }
        }
        rest
    }
}

/// The note prefix incoming items carry in the session log.
pub const MAIL_PREFIX: &str = "mail: ";

/// How many typed lines may wait for the running turn.
pub const STEER_MAX: usize = 8;

/// Lines the user typed while a turn runs, in order. The pane pushes, the
/// loop takes them at its next step ([`Incoming::Steer`]); a turn that ends
/// with lines left starts a new turn with them. Clones share one queue.
#[derive(Debug, Clone, Default)]
pub struct SteerQueue(Arc<Mutex<VecDeque<String>>>);

impl SteerQueue {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<String>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queues `text`; false (and nothing queued) when [`STEER_MAX`] wait.
    pub fn push(&self, text: &str) -> bool {
        let mut q = self.lock();
        if q.len() >= STEER_MAX {
            return false;
        }
        q.push_back(text.to_string());
        true
    }

    /// Takes back the last queued line.
    pub fn pop_last(&self) -> Option<String> {
        self.lock().pop_back()
    }

    /// Takes every queued line, oldest first.
    pub fn take_all(&self) -> Vec<String> {
        self.lock().drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
}

impl IncomingSource for SteerQueue {
    fn drain(&self) -> Vec<Incoming> {
        self.take_all().into_iter().map(Incoming::Steer).collect()
    }

    fn put_back(&self, items: Vec<Incoming>) -> Vec<Incoming> {
        let mut rest = Vec::new();
        let mut q = self.lock();
        for item in items.into_iter().rev() {
            match item {
                Incoming::Steer(text) => q.push_front(text),
                other => rest.push(other),
            }
        }
        rest.reverse();
        rest
    }
}

/// Two sources drained as one, the first one's items first.
struct Both(Arc<dyn IncomingSource>, Arc<dyn IncomingSource>);

impl IncomingSource for Both {
    fn drain(&self) -> Vec<Incoming> {
        let mut out = self.0.drain();
        out.extend(self.1.drain());
        out
    }

    fn put_back(&self, items: Vec<Incoming>) -> Vec<Incoming> {
        let rest = self.0.put_back(items);
        self.1.put_back(rest)
    }
}

impl Agent {
    /// Sets the source drained at the top of every tool round.
    pub fn set_incoming(&mut self, source: Arc<dyn IncomingSource>) {
        self.incoming = Some(source);
    }

    /// Adds a source beside the one set (a team's mailbox keeps working);
    /// the one set drains first.
    pub fn add_incoming(&mut self, source: Arc<dyn IncomingSource>) {
        self.incoming = Some(match self.incoming.take() {
            Some(first) => Arc::new(Both(first, source)),
            None => source,
        });
    }

    /// The agent's gate, shared (a team records its children through it).
    pub fn gate_handle(&self) -> Arc<Gate> {
        self.gate.clone()
    }

    /// The agent's observer, shared.
    pub fn observer_handle(&self) -> Arc<dyn TurnObserver> {
        self.observer.clone()
    }

    /// Changes the turn limit (0 = unlimited); a team raises it by one to
    /// give a finished child a steering turn.
    pub fn set_max_turns(&mut self, max_turns: u32) {
        self.cfg.max_turns = max_turns;
    }

    /// Drains the incoming source into the ledger and the session log.
    /// Returns the steered lines taken.
    /// A steered `!<command>` line runs the command for the user here,
    /// before the next model call ([`crate::user_run`]).
    pub(crate) async fn take_incoming(
        &mut self,
        turn: u32,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Vec<String> {
        let Some(source) = self.incoming.clone() else {
            return Vec::new();
        };
        let mut steered = Vec::new();
        let mut items = source.drain().into_iter();
        while let Some(item) = items.next() {
            // Stopped (Ctrl-C during a run): no further command is gated
            // or run; the typed lines go back to the queue untaken.
            if cancel.is_cancelled() && matches!(&item, Incoming::Steer(_)) {
                let (lines, others): (Vec<_>, Vec<_>) = std::iter::once(item)
                    .chain(items.by_ref())
                    .partition(|i| matches!(i, Incoming::Steer(_)));
                source.put_back(lines);
                items = others.into_iter();
                continue;
            }
            let line = match item {
                Incoming::Message(text) => {
                    self.ledger.push(
                        Layer::RecentWindow,
                        EntryKind::Sensor {
                            tool: "mail".to_string(),
                        },
                        text.as_str(),
                        None,
                    );
                    format!("{MAIL_PREFIX}{text}")
                }
                Incoming::Record(text) => text,
                Incoming::Note(text) => {
                    self.ledger.push(
                        Layer::RecentWindow,
                        EntryKind::Sensor {
                            tool: "decide".to_string(),
                        },
                        text.as_str(),
                        None,
                    );
                    text
                }
                Incoming::Steer(text) if crate::user_run::run_command(&text).is_some() => {
                    self.observer.steered(&text);
                    let command = crate::user_run::run_command(&text)
                        .unwrap_or_default()
                        .to_string();
                    self.run_user_command_at(&command, turn, cancel).await;
                    steered.push(text);
                    continue;
                }
                Incoming::Steer(text) => {
                    self.ledger.push(
                        Layer::RecentWindow,
                        EntryKind::UserTurn,
                        text.as_str(),
                        None,
                    );
                    self.observer.steered(&text);
                    steered.push(text.clone());
                    self.log(SessionLine::User { turn, text }).await;
                    continue;
                }
            };
            self.log(SessionLine::Note { turn, text: line }).await;
        }
        steered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Vec<Incoming>);

    impl IncomingSource for Fixed {
        fn drain(&self) -> Vec<Incoming> {
            self.0.clone()
        }
    }

    #[test]
    fn the_steer_queue_holds_eight_in_order_and_gives_back_the_last() {
        let q = SteerQueue::new();
        for i in 0..STEER_MAX {
            assert!(q.push(&format!("l{i}")));
        }
        assert!(!q.push("ninth"), "the ninth is refused");
        assert_eq!(q.pop_last().as_deref(), Some("l7"));
        let shared = q.clone();
        let items = shared.drain();
        assert_eq!(items.len(), 7);
        assert_eq!(items[0], Incoming::Steer("l0".into()));
        assert!(q.is_empty(), "clones share one queue");
    }

    #[test]
    fn two_sources_drain_as_one_the_first_first() {
        let q = SteerQueue::new();
        q.push("typed");
        let both = Both(
            Arc::new(Fixed(vec![Incoming::Message("mail".into())])),
            Arc::new(q),
        );
        assert_eq!(
            both.drain(),
            vec![
                Incoming::Message("mail".into()),
                Incoming::Steer("typed".into())
            ]
        );
    }
}
