//! The `ask_user` tool's side in the loop: a question is shown through the
//! observer as an ask row of kind `question` (the [`AskView`] whose tool is
//! `ask_user`), and the reply comes back through the agent's [`AskHandle`]
//! on a channel of its own: a policy ask answers allow or deny, a question
//! answers with the user's pick or text, so the two cannot share one.
//!
//! It is not a policy ask: the gate never sees it, the decision model is
//! never delegated it, and the phone never receives it.

use std::sync::Arc;

use async_trait::async_trait;
use govrun_tools::tools::ask_user::{self, Asker, Question, Reply};

use crate::observer::AskView;
use crate::scope;

/// The `tool` of a question's [`AskView`].
pub const QUESTION_TOOL: &str = ask_user::ASK_USER;

/// The ask id of the question raised by tool call `call_id`.
pub fn question_id(call_id: &str) -> String {
    format!("q-{call_id}")
}

/// The row for `q`: `summary` is the question (redacted), `subject` the
/// options one per line (empty for a free-text question).
pub fn question_view(ask_id: &str, q: &Question) -> AskView {
    let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    AskView {
        ask_id: ask_id.to_string(),
        tool: QUESTION_TOOL.to_string(),
        summary: govrun_core::secrets::redact(&one(&q.question)).0,
        subject: q
            .options
            .iter()
            .map(|o| govrun_core::secrets::redact(&one(o)).0)
            .collect::<Vec<_>>()
            .join("\n"),
        reason: None,
        decision: None,
    }
}

/// Whether `a` is a question and not a policy ask.
pub fn is_question(a: &AskView) -> bool {
    a.tool == QUESTION_TOOL
}

/// The options of a question row, in order; empty for free text.
pub fn question_options(a: &AskView) -> Vec<String> {
    if !is_question(a) || a.subject.trim().is_empty() {
        return Vec::new();
    }
    a.subject.lines().map(str::to_string).collect()
}

/// Asks through the running turn's observer. Where the observer cannot
/// show a question (a headless run, a child, a test recorder) the answer is
/// at once "no one to ask".
pub struct ScopeAsker;

#[async_trait]
impl Asker for ScopeAsker {
    async fn ask(&self, call_id: &str, q: &Question) -> Reply {
        let Some(scope) = scope::current() else {
            return Reply::NoOne(ask_user::NO_ONE.to_string());
        };
        if !scope.observer.can_ask() {
            return Reply::NoOne(ask_user::NO_ONE.to_string());
        }
        let id = question_id(call_id);
        let rx = match scope.asks.open_question(&id) {
            Ok(rx) => rx,
            Err(reply) => return reply,
        };
        scope.observer.ask(question_view(&id, q));
        tokio::select! {
            r = rx => r.unwrap_or(Reply::Skipped),
            _ = scope.cancel.cancelled() => {
                scope.asks.forget_question(&id);
                Reply::Skipped
            }
        }
    }
}

/// An asker that always says no one can answer, with `why`: a child agent.
pub struct NoOneAsker(pub &'static str);

#[async_trait]
impl Asker for NoOneAsker {
    async fn ask(&self, _call_id: &str, _q: &Question) -> Reply {
        Reply::NoOne(self.0.to_string())
    }
}

/// `ask_user`, asking through the turn's observer.
pub fn source() -> Arc<ask_user::AskUserSource> {
    Arc::new(ask_user::AskUserSource(Arc::new(ScopeAsker)))
}

/// `ask_user` for an agent no one can answer for (a child).
pub fn source_refusing(why: &'static str) -> Arc<ask_user::AskUserSource> {
    Arc::new(ask_user::AskUserSource(Arc::new(NoOneAsker(why))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AskHandle;

    #[test]
    fn a_second_question_while_one_is_open_is_busy() {
        let asks = AskHandle::default();
        let rx = asks.open_question("q-c1").unwrap();
        assert_eq!(asks.question_open().as_deref(), Some("q-c1"));
        // A second `ask_user` is answered `busy` and the first stays open.
        assert_eq!(asks.open_question("q-c2").unwrap_err(), Reply::Busy);
        assert_eq!(asks.question_open().as_deref(), Some("q-c1"));
        let q = Question {
            question: "x?".into(),
            options: Vec::new(),
            default: None,
        };
        let busy = ask_user::result_json(&q, &Reply::Busy);
        assert_eq!(busy["reason"], "busy");
        assert_eq!(busy["skipped"], true);
        // A reply for another id changes nothing; the right one lands once.
        assert!(!asks.reply_question("q-c2", Reply::Skipped));
        assert!(asks.reply_question("q-c1", Reply::Pick(1)));
        assert!(!asks.reply_question("q-c1", Reply::Pick(1)));
        assert_eq!(rx.blocking_recv().unwrap(), Reply::Pick(1));
        // Closed: the next one opens.
        assert!(asks.open_question("q-c3").is_ok());
    }

    #[test]
    fn the_row_carries_the_options_and_is_not_a_policy_ask() {
        let q = Question {
            question: "which\nmodule?".into(),
            options: vec!["auth".into(), "billing".into()],
            default: None,
        };
        let v = question_view("q-c1", &q);
        assert!(is_question(&v));
        assert_eq!(v.summary, "which module?");
        assert_eq!(question_options(&v), vec!["auth", "billing"]);
        assert!(
            question_options(&AskView {
                tool: "bash".into(),
                subject: "ls\ncat".into(),
                ..v
            })
            .is_empty()
        );
    }
}
