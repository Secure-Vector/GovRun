//! A task's tool calls, folded from its events: one entry per call, so a
//! count of calls always equals the rows that list them.
//!
//! A call is recorded as up to three events: `ToolCallStarted` from the
//! pre-tool hook, a `Verdict` (or `VerdictUnavailable`) when the app was
//! asked, and the finished `ToolCall`. All of them fold into one [`Call`].
//! A denied call never runs, so its verdict closes it (an observed
//! `would block` still runs, so its finish folds in). An observed call
//! no rule decided carries an explicit `recorded` verdict (see
//! [`RECORDED_RULE`](crate::event::RECORDED_RULE)); older records without
//! one fold to `none`.

use crate::event::{
    ASK_PURPOSE_PREFIX, Event, EventKind, INTERRUPTED_REASON, USER_VERDICT, VerdictKind,
    is_recorded_verdict, is_user_verdict,
};

/// The [`Call::word`] of a call whose ask ended unanswered because the
/// turn was stopped: it never ran and it is not a block.
pub const NOT_RUN: &str = "not run";

/// The error marker of a call `/decide review` held until the agent asked
/// the decision model: the gate let it through, it did not run, and it is
/// not a failure. Readers show it as held and never count it as an error.
pub const HELD_REVIEW: &str = "held · review";

/// One tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub tool: String,
    /// What decided it: `allow`, `block`, `ask`, `user` (the user ran it
    /// from the harness input), `recorded` (observed, no
    /// rule decided it, and the audit says so), `unchecked` (the app's
    /// rules did not load), `not run` (its ask was open when the turn was
    /// stopped; see [`NOT_RUN`]), `none` (it ran and no verdict decided
    /// it: an older record), or `running` (started, no verdict, no finish
    /// yet).
    pub word: &'static str,
    /// The rule or reason for a decided call; the command or first path
    /// otherwise.
    pub detail: String,
    /// The pre-tool hook recorded its start.
    pub started: bool,
    /// It finished, or a deny closed it.
    pub finished: bool,
    /// A verdict (or an app error) is recorded for it.
    pub decided: bool,
    /// The decision model scored or answered its ask: a `Decision` row
    /// with purpose `ask:<id>` names the ask the call paused on. The
    /// `/decide` questions and the checkpoint are not calls.
    pub scored: bool,
    /// It put an image into the model's context: an `Image` row with
    /// source `agent` came while the read ran (the `img` tag).
    pub image: bool,
}

impl Call {
    /// True while the call started and has neither finished nor been
    /// decided: shown as `running`, or `not finished` once the task ended.
    pub fn is_running(&self) -> bool {
        self.word == "running"
    }
}

fn verdict_word(v: VerdictKind) -> &'static str {
    match v {
        VerdictKind::Allow => "allow",
        VerdictKind::Deny => "block",
        VerdictKind::Ask => "ask",
    }
}

/// Folds `events` into calls, oldest first. Tool events written after the
/// task's finish (a killed engine's relay) did not run as part of the task
/// and are skipped.
pub fn calls(events: &[Event]) -> Vec<Call> {
    let mut out: Vec<Call> = Vec::new();
    let mut ended = false;
    // The tool each ask id paused, from its `Ask` row.
    let mut ask_tools: Vec<(String, String)> = Vec::new();
    for e in events {
        match &e.kind {
            EventKind::TaskFinished { .. } => ended = true,
            EventKind::Ask { tool, ask_id, .. } if !ended => {
                ask_tools.push((ask_id.clone(), tool.clone()));
            }
            // The decision model's reading of an ask marks its call.
            EventKind::Decision { purpose, .. } if !ended => {
                if let Some(id) = purpose.strip_prefix(ASK_PURPOSE_PREFIX)
                    && let Some((_, tool)) = ask_tools.iter().find(|(a, _)| a == id)
                    && let Some(c) = out
                        .iter_mut()
                        .rev()
                        .find(|c| c.tool == *tool && !c.finished && !c.scored)
                {
                    c.scored = true;
                }
            }
            // An image the `read` tool put into the context marks its call.
            EventKind::Image { source, .. } if !ended && source == "agent" => {
                if let Some(c) = out
                    .iter_mut()
                    .rev()
                    .find(|c| c.tool == "read" && !c.finished && !c.image)
                {
                    c.image = true;
                }
            }
            EventKind::ToolCallStarted { tool, summary, .. } if !ended => {
                // A verdict that arrived before its start stands for it.
                if let Some(c) = out
                    .iter_mut()
                    .find(|c| c.tool == *tool && c.decided && !c.started)
                {
                    c.started = true;
                    if c.detail.is_empty() {
                        c.detail = summary.clone();
                    }
                    continue;
                }
                out.push(Call {
                    tool: tool.clone(),
                    word: "running",
                    detail: summary.clone(),
                    started: true,
                    finished: false,
                    decided: false,
                    scored: false,
                    image: false,
                });
            }
            EventKind::Verdict {
                tool,
                verdict,
                rule,
                ..
            } if is_recorded_verdict(*verdict, rule.as_deref()) => {
                // The detail stays the command, as for a call nothing decided.
                decide(&mut out, tool, "recorded", None)
            }
            EventKind::Verdict {
                tool,
                verdict,
                rule,
                ..
            } if is_user_verdict(*verdict, rule.as_deref()) => {
                // The detail stays the command the user ran.
                decide(&mut out, tool, USER_VERDICT, None)
            }
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Deny,
                reason: Some(reason),
                ..
            } if reason == INTERRUPTED_REASON => {
                // The turn was stopped while its ask was open: the call
                // never ran, and nobody blocked it.
                decide(&mut out, tool, NOT_RUN, Some(reason.clone()))
            }
            EventKind::Verdict {
                tool,
                verdict,
                rule,
                ..
            } => decide(&mut out, tool, verdict_word(*verdict), rule.clone()),
            EventKind::VerdictUnavailable { tool, reason } => {
                decide(&mut out, tool, "unchecked", Some(reason.clone()))
            }
            EventKind::ToolCall {
                tool,
                command,
                paths,
                ..
            } if !ended => {
                let detail = command
                    .clone()
                    .or_else(|| paths.first().cloned())
                    .unwrap_or_default();
                // The oldest open call of this tool is the one done: a
                // started one first, else one decided before any start.
                let at = out
                    .iter()
                    .position(|c| c.tool == *tool && c.started && !c.finished)
                    .or_else(|| {
                        out.iter()
                            .position(|c| c.tool == *tool && c.decided && !c.finished)
                    });
                match at {
                    Some(i) => {
                        let c = &mut out[i];
                        c.finished = true;
                        let running = c.is_running();
                        if running {
                            c.word = "none";
                        }
                        if (running || c.word == "recorded") && !detail.is_empty() {
                            c.detail = detail;
                        }
                    }
                    None => out.push(Call {
                        tool: tool.clone(),
                        word: "none",
                        detail,
                        started: false,
                        finished: true,
                        decided: false,
                        scored: false,
                        image: false,
                    }),
                }
            }
            _ => {}
        }
    }
    out
}

/// Records a verdict on the latest started, undecided call of `tool`, or
/// as a call of its own when none is open.
fn decide(out: &mut Vec<Call>, tool: &str, word: &'static str, reason: Option<String>) {
    // An enforced block never runs; an observed one (`would block · …`)
    // still runs, and its finish folds in.
    let observed = reason.as_deref().is_some_and(|r| r.starts_with("would "));
    let closes = (word == "block" && !observed) || word == NOT_RUN;
    let open = |c: &Call| c.tool == tool && c.started && !c.finished;
    // An undecided call first; else one paused on an ask, which the
    // answer's verdict (the native harness writes one) decides.
    let at = out
        .iter()
        .rposition(|c| open(c) && !c.decided)
        .or_else(|| out.iter().rposition(|c| open(c) && c.word == "ask"));
    if let Some(c) = at.map(|i| &mut out[i]) {
        c.word = word;
        c.decided = true;
        if let Some(r) = reason.filter(|r| !r.is_empty()) {
            c.detail = r;
        }
        // A blocked call never runs.
        c.finished |= closes;
        return;
    }
    out.push(Call {
        tool: tool.to_string(),
        word,
        detail: reason.unwrap_or_default(),
        started: false,
        finished: closes,
        decided: true,
        scored: false,
        image: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use uuid::Uuid;

    fn ev(kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::nil(),
            at: Utc::now(),
            kind,
        }
    }

    fn started(tool: &str) -> Event {
        ev(EventKind::ToolCallStarted {
            tool: tool.into(),
            summary: "ls".into(),
            subject: String::new(),
        })
    }

    fn done(tool: &str) -> Event {
        ev(EventKind::ToolCall {
            tool: tool.into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: None,
            bytes_returned: 0,
            error: None,
        })
    }

    fn deny(tool: &str) -> Event {
        ev(EventKind::Verdict {
            tool: tool.into(),
            verdict: VerdictKind::Deny,
            rule: Some("no".into()),
            reason: None,
        })
    }

    #[test]
    fn a_started_then_finished_call_is_one_call() {
        let c = calls(&[started("Bash"), done("Bash")]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].word, "none");
        assert!(c[0].finished);
    }

    #[test]
    fn a_call_still_running_is_one_running_call() {
        let c = calls(&[started("Bash"), done("Bash"), started("Bash")]);
        assert_eq!(c.len(), 2);
        assert!(c[1].is_running());
    }

    #[test]
    fn a_denied_call_is_one_call_in_either_order() {
        let c = calls(&[started("Bash"), deny("Bash")]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].word, "block");
        assert!(c[0].finished);
        // The verdict written before the start still stands for it.
        let c = calls(&[deny("Bash"), started("Bash")]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].word, "block");
    }

    #[test]
    fn an_allowed_call_folds_its_finish() {
        let allow = ev(EventKind::Verdict {
            tool: "Bash".into(),
            verdict: VerdictKind::Allow,
            rule: None,
            reason: None,
        });
        let c = calls(&[started("Bash"), allow, done("Bash")]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].word, "allow");
        assert_eq!(c[0].detail, "ls");
    }

    #[test]
    fn calls_after_the_finish_did_not_run() {
        let fin = ev(EventKind::TaskFinished {
            cost_usd: 0.0,
            files_changed: 0,
            flags: 0,
            exit_code: Some(0),
            reason: None,
            error: None,
        });
        assert!(calls(&[fin, started("Bash"), done("Bash")]).is_empty());
    }

    #[test]
    fn an_answered_ask_is_one_call_decided_by_the_answer() {
        let task_id = uuid::Uuid::new_v4();
        let ev = |kind| Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id,
            at: chrono::Utc::now(),
            kind,
        };
        let events = vec![
            ev(EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "rm -rf build".into(),
                subject: String::new(),
            }),
            ev(EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: Some("policy rule 2".into()),
                reason: None,
            }),
            ev(EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Allow,
                rule: Some("user".into()),
                reason: None,
            }),
        ];
        let c = calls(&events);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!((c[0].word, c[0].detail.as_str()), ("allow", "user"));
    }

    #[test]
    fn an_ask_cut_by_a_stop_reads_not_run_and_is_no_block() {
        let events = vec![
            ev(EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "bash · read".into(),
                subject: "bash · ls".into(),
            }),
            ev(EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: Some("policy rule 1".into()),
                reason: None,
            }),
            ev(EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Deny,
                rule: None,
                reason: Some(INTERRUPTED_REASON.into()),
            }),
        ];
        let c = calls(&events);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!((c[0].word, c[0].detail.as_str()), (NOT_RUN, "interrupted"));
        assert!(c[0].finished && c[0].decided);
        assert!(!c.iter().any(|c| c.word == "block"));
    }

    #[test]
    fn an_observed_would_block_folds_its_finish_into_one_call() {
        let would = ev(EventKind::Verdict {
            tool: "Bash".into(),
            verdict: VerdictKind::Deny,
            rule: Some("would block · policy rule 1".into()),
            reason: None,
        });
        let c = calls(&[started("Bash"), would, done("Bash")]);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].word, "block");
        assert!(c[0].finished);
    }

    #[test]
    fn an_observed_default_call_reads_recorded_and_an_old_one_none() {
        let recorded = ev(EventKind::Verdict {
            tool: "Bash".into(),
            verdict: VerdictKind::Allow,
            rule: Some(crate::event::RECORDED_RULE.into()),
            reason: None,
        });
        let c = calls(&[started("Bash"), recorded, done("Bash")]);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!((c[0].word, c[0].detail.as_str()), ("recorded", "ls"));
        assert!(c[0].finished && c[0].decided);
        // A record written before the explicit verdict still reads.
        let c = calls(&[started("Bash"), done("Bash")]);
        assert_eq!((c.len(), c[0].word), (1, "none"));
    }

    #[test]
    fn a_user_run_call_reads_user_with_its_command() {
        let user = ev(EventKind::Verdict {
            tool: "Bash".into(),
            verdict: VerdictKind::Allow,
            rule: Some(crate::event::USER_RULE.into()),
            reason: None,
        });
        let c = calls(&[started("Bash"), user, done("Bash")]);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!((c[0].word, c[0].detail.as_str()), (USER_VERDICT, "ls"));
        assert!(c[0].finished && c[0].decided);
    }
}
