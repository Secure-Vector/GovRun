//! The loop's observer, feeding the pane over a channel.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use govrun_agent::observer::SensorView;
use govrun_agent::{AskView, NoteKind, StatusLine, ToolCallView, TurnObserver};

/// `/rewind`'s answer from the loop: the turn the session went back to
/// before, the last turn it forgot, the pane item the cut starts at, and
/// the files: restored, restored over the user's own later edits, not
/// restored (why), and the `/undo u<j>` that brings them back.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rewound {
    pub to_turn: u32,
    pub last_turn: u32,
    pub item: usize,
    pub restored: u32,
    pub edited: u32,
    pub failed: Vec<String>,
    pub undo: Option<usize>,
}

/// `/clear`'s hand-over from the loop to the harness and the pane.
#[derive(Debug, Clone, PartialEq)]
pub struct Cleared {
    /// The session that ended: its task and its id.
    pub old_task: uuid::Uuid,
    pub old_session: String,
    /// The session that began.
    pub new_task: uuid::Uuid,
    pub session: String,
    /// Why the old session's receipt could not be saved (set by the
    /// harness, which writes it); `None` when it was.
    pub receipt_error: Option<String>,
}

/// `/cd`'s hand-over from the loop to the harness and the pane: the old
/// session ended (as [`Cleared`] says) and a new one began in `workspace`.
#[derive(Debug, Clone, PartialEq)]
pub struct Moved {
    pub cleared: Cleared,
    /// The folder the new session works in (canonical).
    pub workspace: std::path::PathBuf,
}

/// One earlier turn of a resumed session: what was asked and the text of
/// the answer (empty when the turn was cut before one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayRow {
    pub user: String,
    pub answer: String,
}

/// What the pane is told, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneEvent {
    /// A resumed session's last turns, oldest first, out of `turns`: shown
    /// again, not re-logged and not sent to the model.
    Replay {
        rows: Vec<ReplayRow>,
        turns: usize,
    },
    /// Model text as it streams.
    Text(String),
    ToolStarted(ToolCallView),
    /// The latest output line of a running call, for the line under its row.
    ToolLive {
        call_id: String,
        line: String,
    },
    /// A call settled: its outcome summary and the gate's verdict word.
    ToolFinished {
        call: ToolCallView,
        summary: String,
        verdict: String,
    },
    Status(StatusLine),
    /// A destination row reached the audit: the drawer's Egress list.
    /// `named` when the call only named it (not a connection seen).
    Egress {
        host: String,
        port: u16,
        named: bool,
    },
    /// A model call went out: the dots show until its first token.
    CallStarted,
    /// The model began writing a call to this tool (its name only):
    /// `preparing <tool>` with the time until the call starts.
    ToolPreparing(String),
    /// The loop's automatic compaction started (`true`) or ended.
    Compacting(bool),
    /// The provider was rate limited: retry `retry` of `of` goes out
    /// after `wait`.
    RateLimited {
        retry: u32,
        of: u32,
        wait: std::time::Duration,
    },
    Context(String),
    Ask(AskView),
    Note(NoteKind, String),
    /// A turn ended: the stop word, and the session totals after it.
    TurnDone {
        stop: String,
        totals: Totals,
    },
    /// A command outside a turn finished (`/compact`, `/model`).
    Totals(Totals),
    /// A `!<command>` run outside a turn finished.
    RunDone {
        totals: Totals,
    },
    /// A line for the transcript from the harness itself (slash output).
    Info(String),
    /// A line the harness says on its own, not part of the conversation
    /// (the app link, a copy, a key set): the row under the status line
    /// and the drawer's Notices, never the transcript.
    Notice(String),
    /// `/help`'s first screen (`true`: collapsed); the pane lays it out
    /// at the transcript's width when it draws.
    HelpScreen(bool),
    /// A quiet line for the transcript: something the harness skipped
    /// (`precedent · recall skipped (timeout)`).
    Muted(String),
    /// The gate's mode changed (`/mode`): `true` enforces.
    Mode(bool),
    /// Auto-approve changed (`/auto`, `/manual`).
    AutoApprove(bool),
    /// The session changed (`/resume`): its id.
    Session(String),
    /// The number the next turn takes: the agent's (after a resume of a
    /// rewound session it differs from the turns run).
    NextTurn(u32),
    /// `/clear`: the old session ended and a new one began (see
    /// [`Cleared`]).
    Cleared(Box<Cleared>),
    /// `/rewind`: the session went back to before a turn (see
    /// [`Rewound`]).
    Rewound(Box<Rewound>),
    /// `/cd`: the session ended and a new one began in another folder (see
    /// [`Moved`]).
    Moved(Box<Moved>),
    /// The remembered facts, read off the UI thread, as `(id, line)`.
    MemoryList(Vec<(String, String)>),
    /// A compaction plan and its receipt, for the transcript card.
    CompactCard(Vec<String>),
    /// The precedent recall for the first task, if anything matched.
    Precedent(Vec<crate::pane::PrecedentRow>, String),
    /// No provider serves the model asked for: the pane opens `/provider`.
    NeedProvider,
    /// A plan run's status line (`/run`).
    PlanLine(String),
    /// The learn report's proposals, for the `/learn` list.
    LearnList(Vec<crate::pane::LearnRow>),
    /// A sensor command started after an edit (`cargo clippy -p x`).
    SensorStarted {
        command: String,
    },
    /// A sensor command ended (or the budget skipped the rest): its row.
    SensorFinished(SensorView),
    /// A line queued while the turn ran went into it (steering).
    Steered(String),
    /// The turn stopped before a model call saw these steered lines.
    SteerReturned(Vec<String>),
    /// A fatal error: the harness exits after showing it.
    Fatal(String),
    /// A decision call made outside the loop (`/decide test`).
    Decision(crate::pane::DecisionRow),
    /// The `decided:` line of a question the user asked with `/decide`:
    /// the quiet transcript always shows it (an agent's own consultation
    /// is in the drawer's Decisions).
    UserDecided(String),
    /// `/receipt`: the session's receipt, one transcript message.
    Receipt(Box<crate::receipt::Receipt>),
    /// Work sent off the pane's thread (a slash command's read) is done.
    Idle,
    /// The loop started work beside the turn (the turn-end checkpoint);
    /// its `Idle` follows.
    Waiting,
    /// A goal's proof after a turn (`/goal`): the check command's result
    /// (`None` when the goal has no check) and whether the turn changed
    /// files. A `RunDone` follows it.
    GoalProof(Box<GoalProof>),
    /// The turn-end checkpoint's score: its level (`None`: no score), its
    /// confidence and the model's short name.
    CheckpointLevel(govrun_govern::decided::CheckpointScore),
    /// The turn waits out a usage limit: the waiting line; `None` when
    /// the wait ended.
    LimitWait(Option<String>),
    /// A subagent started or stopped waiting out a usage limit.
    ChildLimitWait {
        child: String,
        waiting: bool,
    },
}

/// What the loop found for a goal's proof.
#[derive(Debug, Clone, PartialEq)]
pub struct GoalProof {
    pub check: Option<govrun_agent::goal_tool::GoalCheck>,
    pub files_changed: bool,
}

/// Session totals the status line and `/cost` read.
#[derive(Debug, Clone, PartialEq)]
pub struct Totals {
    pub cost_micro_usd: u64,
    pub turns: u32,
    pub compactions: u32,
    pub facts: usize,
    pub model: String,
    pub context_line: String,
    /// The model's prices are known (a catalog entry); `false` prints
    /// `price unknown` instead of `$0`.
    pub priced: bool,
    /// The model is priced and every price is zero (see
    /// [`crate::wiring::free`]): `/cost` and the strip read `free`.
    pub free: bool,
    /// The model's context window in tokens (0: unknown).
    pub window: u32,
    /// Where automatic compaction starts, in percent of the window.
    pub soft_cap: u8,
    /// The reasoning effort the next call carries (`None`: the provider's
    /// own default).
    pub effort: Option<govrun_provider::Effort>,
    /// The levels the model maps, one bit per level in
    /// [`govrun_provider::Effort::ALL`] order (see [`effort_mask`]);
    /// `/effort` mutes the others. A mask, so the totals stay small.
    pub effort_maps: u8,
    /// `cache 82%` (the agent's cache stats), empty until known.
    pub cache_status: String,
    /// `cache reads 412k · writes 38k · saved ≈ $0.91` (`/cost`).
    pub cache_drawer: String,
    /// `select 4 · write 1 · compress 6 · isolate 1 · ≈ 61k saved`.
    pub strategy_line: String,
    /// The last strategist decisions, oldest first, one line each.
    pub strategy_last: Vec<String>,
    /// The session's working notes: (key, text).
    pub notes: Vec<(String, String)>,
    /// What the session's savers kept off the bill (`/cost`, the row
    /// under the input, the drawer).
    /// Boxed: the ledger is the largest part and rides in every event.
    pub savings: Box<govrun_core::savings::SavingsLedger>,
    /// The session's spend budget (`/budget`, `$0.42 of $2.00`).
    pub budget: govrun_core::budget::SpendBudget,
    /// The spend the budget counts: the agent's calls, the summarizer's
    /// and the subagents'.
    pub budget_spent: u64,
    /// The summarizer's and decision calls' part of `cost_micro_usd`.
    pub summarizer_micro_usd: u64,
    /// Every subagent's spend (not in `cost_micro_usd`): the pane adds it
    /// for the session total, reading the team live when it has one.
    pub children_micro_usd: u64,
}

/// A [`TurnObserver`] that forwards everything to the pane.
/// An event and the instant it was sent: the pane's step timeline reads
/// the send time, never the time the pane got round to it.
pub type Stamped = (Instant, PaneEvent);

/// The sending end of the pane's channel; every event is stamped as it
/// is sent.
#[derive(Debug, Clone)]
pub struct EventTx(Sender<Stamped>);

impl EventTx {
    /// Sends `e` stamped now; false when the pane is gone.
    pub fn send(&self, e: PaneEvent) -> bool {
        self.0.send((Instant::now(), e)).is_ok()
    }
}

/// A new stamped channel.
pub fn channel() -> (EventTx, Receiver<Stamped>) {
    let (tx, rx) = std::sync::mpsc::channel();
    (EventTx(tx), rx)
}

pub struct ChannelObserver {
    tx: Mutex<EventTx>,
}

impl ChannelObserver {
    pub fn new(tx: EventTx) -> Self {
        Self { tx: Mutex::new(tx) }
    }

    fn send(&self, e: PaneEvent) {
        if let Ok(tx) = self.tx.lock() {
            // The pane is gone only when the harness is exiting.
            let _ = tx.send(e);
        }
    }
}

/// An audit sink that tells the pane each destination row once it is
/// written (the drawer's live Egress list). The row is written first, a
/// row that was not written is not told, and the inner sink's answer is
/// returned as it is.
pub struct EgressTap {
    inner: std::sync::Arc<dyn govrun_govern::AuditSink>,
    tx: Mutex<EventTx>,
}

impl EgressTap {
    pub fn new(inner: std::sync::Arc<dyn govrun_govern::AuditSink>, tx: EventTx) -> EgressTap {
        EgressTap {
            inner,
            tx: Mutex::new(tx),
        }
    }
}

impl govrun_govern::AuditSink for EgressTap {
    fn append(&self, event: &govrun_core::Event) -> std::io::Result<()> {
        let r = self.inner.append(event);
        // Listed only once it is in the audit.
        if r.is_ok()
            && let govrun_core::EventKind::NetworkDestination {
                host, port, source, ..
            } = &event.kind
            && let Ok(tx) = self.tx.lock()
        {
            let _ = tx.send(PaneEvent::Egress {
                host: host.clone(),
                port: *port,
                named: source.is_named(),
            });
        }
        r
    }

    fn health(&self) -> Option<std::sync::Arc<govrun_audit::AuditHealth>> {
        self.inner.health()
    }

    fn location(&self) -> Option<std::path::PathBuf> {
        self.inner.location()
    }
}

impl TurnObserver for ChannelObserver {
    fn text_delta(&self, s: &str) {
        self.send(PaneEvent::Text(s.to_string()));
    }

    fn tool_started(&self, call: &ToolCallView) {
        self.send(PaneEvent::ToolStarted(call.clone()));
    }

    fn tool_live(&self, call_id: &str, line: &str) {
        self.send(PaneEvent::ToolLive {
            call_id: call_id.to_string(),
            line: line.to_string(),
        });
    }

    fn tool_finished(&self, call: &ToolCallView, outcome_summary: &str, verdict: &str) {
        self.send(PaneEvent::ToolFinished {
            call: call.clone(),
            summary: outcome_summary.to_string(),
            verdict: verdict.to_string(),
        });
    }

    fn status(&self, line: StatusLine) {
        self.send(PaneEvent::Status(line));
    }

    fn call_started(&self) {
        self.send(PaneEvent::CallStarted);
    }

    fn tool_preparing(&self, tool: &str) {
        self.send(PaneEvent::ToolPreparing(tool.to_string()));
    }

    fn compacting(&self, on: bool) {
        self.send(PaneEvent::Compacting(on));
    }

    fn rate_limited(&self, retry: u32, of: u32, wait: std::time::Duration) {
        self.send(PaneEvent::RateLimited { retry, of, wait });
    }

    fn decision_call(
        &self,
        purpose: &str,
        answers: &[govrun_core::AuditAnswer],
        cost_usd: f64,
        latency_ms: u64,
    ) {
        self.send(PaneEvent::Decision(crate::pane::DecisionRow::from_parts(
            purpose, answers, cost_usd, latency_ms,
        )));
    }

    fn context_line(&self, line: &str) {
        self.send(PaneEvent::Context(line.to_string()));
    }

    fn ask(&self, ask: AskView) {
        self.send(PaneEvent::Ask(ask));
    }

    /// The pane shows `ask_user` questions (a run no one watches refuses
    /// them in the harness, see `Harness::take`).
    fn can_ask(&self) -> bool {
        true
    }

    fn note(&self, kind: NoteKind, text: &str) {
        self.send(PaneEvent::Note(kind, text.to_string()));
    }

    fn sensor_started(&self, command: &str) {
        self.send(PaneEvent::SensorStarted {
            command: command.to_string(),
        });
    }

    fn sensor_finished(&self, view: &SensorView) {
        self.send(PaneEvent::SensorFinished(view.clone()));
    }

    fn steered(&self, text: &str) {
        self.send(PaneEvent::Steered(text.to_string()));
    }

    fn steer_returned(&self, lines: &[String]) {
        self.send(PaneEvent::SteerReturned(lines.to_vec()));
    }

    fn limit_wait(&self, line: Option<&str>) {
        self.send(PaneEvent::LimitWait(line.map(str::to_string)));
    }

    fn child_limit_wait(&self, child: &str, waiting: bool) {
        self.send(PaneEvent::ChildLimitWait {
            child: child.to_string(),
            waiting,
        });
    }
}

/// The [`Totals::effort_maps`] mask of a model: bit `i` set when a
/// request at `Effort::ALL[i]` carries a parameter
/// ([`govrun_provider::ModelInfo::effort_param`]). Give it the provider's
/// own `model()`, which knows the wire it was built for, so the footer and
/// `/effort` agree with what is sent.
pub fn effort_mask(model: &govrun_provider::ModelInfo) -> u8 {
    govrun_provider::Effort::ALL
        .iter()
        .enumerate()
        .filter(|(_, l)| model.effort_param(**l).is_some())
        .fold(0, |m, (i, _)| m | (1 << i))
}

impl Totals {
    /// The footer word, as [`govrun_agent::Agent::effort_status`] gives
    /// it: `effort –` when unset, `effort <level>` when the model maps the
    /// level, `effort n/a` when it cannot.
    pub fn effort_status(&self) -> String {
        match self.effort {
            None => "effort –".to_string(),
            Some(l) => {
                let i = govrun_provider::Effort::ALL.iter().position(|x| *x == l);
                if i.is_some_and(|i| self.effort_maps & (1 << i) != 0) {
                    format!("effort {l}")
                } else {
                    "effort n/a".to_string()
                }
            }
        }
    }
}

impl Default for Totals {
    fn default() -> Self {
        Totals {
            cost_micro_usd: 0,
            turns: 0,
            compactions: 0,
            facts: 0,
            model: String::new(),
            context_line: String::new(),
            priced: true,
            free: false,
            window: 0,
            soft_cap: 60,
            effort: None,
            effort_maps: 0,
            cache_status: String::new(),
            cache_drawer: String::new(),
            strategy_line: String::new(),
            strategy_last: Vec::new(),
            notes: Vec::new(),
            savings: Default::default(),
            budget: Default::default(),
            budget_spent: 0,
            summarizer_micro_usd: 0,
            children_micro_usd: 0,
        }
    }
}

#[cfg(test)]
mod effort_tests {
    use super::*;
    use govrun_provider::{Effort, EffortMap, ModelInfo, ProviderKind};

    fn model(effort: EffortMap, reasoning: bool) -> ModelInfo {
        let mut m = ModelInfo::from_override("m", 100_000);
        m.effort = effort;
        m.reasoning = reasoning;
        m
    }

    /// The mask is `effort_param`, level by level: a reasoning map on a
    /// model that does not reason, or a map for another wire, sends
    /// nothing, so the footer says `effort n/a`.
    #[test]
    fn the_effort_mask_follows_what_the_request_carries() {
        let cases = [
            model(EffortMap::AnthropicEffort, false),
            model(EffortMap::OpenaiReasoning, true),
            model(EffortMap::OpenaiReasoning, false),
            model(EffortMap::AnthropicEffort, false).on_wire(ProviderKind::Openai),
            model(EffortMap::None, true),
        ];
        for m in &cases {
            let mask = effort_mask(m);
            for (i, l) in Effort::ALL.iter().enumerate() {
                assert_eq!(
                    mask & (1 << i) != 0,
                    m.effort_param(*l).is_some(),
                    "{:?} {l}",
                    m.effort
                );
            }
        }
        assert_ne!(effort_mask(&cases[0]), 0);
        assert_ne!(effort_mask(&cases[1]), 0);
        assert_eq!(effort_mask(&cases[2]), 0);
        assert_eq!(effort_mask(&cases[3]), 0);
        let t = Totals {
            effort: Some(Effort::High),
            effort_maps: effort_mask(&cases[2]),
            ..Totals::default()
        };
        assert_eq!(t.effort_status(), "effort n/a");
    }
}

#[cfg(test)]
mod egress_tap_tests {
    use super::*;
    use govrun_core::{DestSource, Event, EventKind};
    use govrun_govern::{AuditSink, VecSink};
    use std::sync::Arc;

    struct Broken;
    impl AuditSink for Broken {
        fn append(&self, _: &Event) -> std::io::Result<()> {
            Err(std::io::Error::other("disk full"))
        }
    }

    #[test]
    fn a_destination_row_that_was_not_written_is_not_listed() {
        let (tx, rx) = channel();
        let tap = EgressTap::new(Arc::new(Broken), tx);
        let r = tap.append(&Event {
            id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind: EventKind::NetworkDestination {
                host: "example.com".into(),
                port: 443,
                initiator: "bash".into(),
                source: DestSource::Named,
            },
            prev: None,
        });
        assert!(r.is_err());
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn a_destination_row_is_written_then_told_to_the_pane() {
        let inner = Arc::new(VecSink::default());
        let (tx, rx) = channel();
        let tap = EgressTap::new(inner.clone(), tx);
        let ev = |kind| Event {
            id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind,
            prev: None,
        };
        tap.append(&ev(EventKind::NetworkDestination {
            host: "example.com".into(),
            port: 443,
            initiator: "bash".into(),
            source: DestSource::Named,
        }))
        .unwrap();
        tap.append(&ev(EventKind::UsageMissing {
            provider: "p".into(),
            model: "m".into(),
        }))
        .unwrap();
        assert_eq!(inner.kinds().len(), 2);
        let told: Vec<PaneEvent> = rx.try_iter().map(|(_, e)| e).collect();
        assert_eq!(
            told,
            [PaneEvent::Egress {
                host: "example.com".into(),
                port: 443,
                named: true,
            }]
        );
    }
}
