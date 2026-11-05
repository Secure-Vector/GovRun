//! What a tool running inside a turn may learn about the agent running it.
//!
//! The turn loop sets a [`TurnScope`] for the duration of each turn, so a
//! tool that starts more work (a subagent) can tie that work to the turn's
//! cancel token, the calling agent's task id and its spend limit without
//! the tool trait carrying any of it.

use std::sync::Arc;

use govrun_govern::Gate;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::observer::TurnObserver;

/// The calling agent, as seen from a tool it runs.
#[derive(Clone)]
pub struct TurnScope {
    /// The calling agent's task id (its gate's task id).
    pub task_id: Uuid,
    /// The model the calling agent runs on.
    pub model: String,
    /// The turn's cancel token.
    pub cancel: CancellationToken,
    /// Spend left under the agent's budget when the turn began, in
    /// micro-dollars; `None` when the agent has no budget.
    pub budget_remaining: Option<u64>,
    /// The same, read when asked (`None`: use `budget_remaining`): the
    /// agent's spend and budget as they stand then.
    pub budget_left: Option<BudgetLeft>,
    /// The calling agent's observer.
    pub observer: Arc<dyn TurnObserver>,
    /// The calling agent's gate.
    pub gate: Arc<Gate>,
    /// The calling agent's ask handle: where an `ask_user` question
    /// waits for its reply.
    pub asks: crate::AskHandle,
}

/// Spend left under an agent's budget, read when called.
pub type BudgetLeft = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

tokio::task_local! {
    static TURN: TurnScope;
}

/// The scope of the turn the current task is running, if any.
pub fn current() -> Option<TurnScope> {
    TURN.try_with(|s| s.clone()).ok()
}

/// Runs `fut` with `scope` as the current turn.
pub(crate) async fn within<F: std::future::Future>(scope: TurnScope, fut: F) -> F::Output {
    TURN.scope(scope, fut).await
}
