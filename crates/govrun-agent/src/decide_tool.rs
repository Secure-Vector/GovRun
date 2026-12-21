//! The `decide` tool: the agent asks the session's decision model one
//! bounded question about a state it supplies and gets the typed answer as
//! JSON. Offered only while a decision model is picked (and, for a model
//! the repository named, confirmed). It has no side effect: it writes
//! nothing and runs nothing, so it is never excluded from delegation.
//!
//! It is governed like any other tool: the loop gates the call (a
//! `ToolCallStarted`, a verdict, an ask when a rule says so), the state is
//! scrubbed of secrets before it is sent, the client keeps its pinned
//! host, and the call is audited (`Decision`, purpose `agent`) and counted
//! in the spend.

use std::sync::Arc;
use std::time::Duration;

use govrun_govern::DecisionRouting;
use govrun_govern::decided::{self, Form};
use govrun_provider::{DecisionRequest, State, ToolSpec};
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde::Deserialize;

use crate::observer::NoteKind;

/// The tool's name.
pub const DECIDE_TOOL: &str = "decide";

/// The reason a call stopped by the user returns.
pub const STOPPED: &str = "stopped before an answer";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    question: String,
    kind: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    levels: Vec<String>,
    #[serde(default)]
    state: String,
}

fn parse(call: &ToolCall) -> Result<(Input, Form), ToolError> {
    let input: Input = serde_json::from_value(call.input.clone())
        .map_err(|e| ToolError::BadInput(e.to_string()))?;
    if input.question.trim().is_empty() {
        return Err(ToolError::BadInput("question is empty".into()));
    }
    let form = match input.kind.as_str() {
        "choice" => Form::Choice(input.options.clone()),
        "yes_no" => Form::YesNo,
        "score" => Form::Score(input.levels.clone()),
        other => {
            return Err(ToolError::BadInput(format!(
                "kind {other:?}: use choice, yes_no or score"
            )));
        }
    };
    Ok((input, form))
}

/// Offers `decide` while the session's decision model can be called.
pub struct DecideSource {
    routing: DecisionRouting,
}

impl DecideSource {
    pub fn new(routing: DecisionRouting) -> DecideSource {
        DecideSource { routing }
    }
}

impl govrun_tools::ToolSource for DecideSource {
    fn specs(&self) -> Vec<ToolSpec> {
        if self.routing.tool_model().is_some() {
            vec![govrun_tools::spec::decide()]
        } else {
            Vec::new()
        }
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == DECIDE_TOOL && self.routing.tool_model().is_some()).then(|| {
            Arc::new(DecideTool {
                routing: self.routing.clone(),
            }) as Arc<dyn Tool>
        })
    }
}

/// One `decide` call.
pub struct DecideTool {
    routing: DecisionRouting,
}

/// The result of a call that got no answer: `{"answer": null, "error":
/// "<reason>"}`.
fn failed(reason: &str) -> ToolOutcome {
    let v = serde_json::json!({"answer": serde_json::Value::Null, "error": reason});
    let text = v.to_string();
    outcome(text, format!("no answer · {reason}"))
}

fn outcome(text: String, summary: String) -> ToolOutcome {
    ToolOutcome {
        summary,
        bytes: text.len(),
        text,
        files_touched: Vec::new(),
        duration: Duration::ZERO,
        redactions: 0,
        shape: None,
        redirects: Vec::new(),
        change: None,
        image: None,
    }
}

#[async_trait::async_trait]
impl Tool for DecideTool {
    fn spec(&self) -> ToolSpec {
        govrun_tools::spec::decide()
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let (input, _) = parse(call)?;
        let q: String = govrun_core::secrets::redact(input.question.trim())
            .0
            .chars()
            .take(80)
            .collect();
        let chars = input.state.chars().count();
        let size = if chars >= 1000 {
            format!("{}k chars", chars / 1000)
        } else {
            format!("{chars} chars")
        };
        Ok(Intent {
            kind: ToolKind::Decide,
            paths: Vec::new(),
            // Nothing is written, nothing is run. The state goes to the
            // decision model's pinned host, declared here so a policy's
            // host rules see it and can deny it.
            writes: false,
            network: self.routing.tool_model().and_then(|m| m.host()),
            shape: None,
            summary: format!("decide {q} · {size}"),
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let (input, form) = parse(call)?;
        // Too many or too long options or levels: a typed error, no call.
        if let Err(why) = form.check() {
            return Ok(failed(&why));
        }
        let scope = crate::scope::current();
        let note = |line: &str| {
            if let Some(s) = &scope {
                s.observer.note(NoteKind::Decision, line);
            }
        };
        // Review on: a consultation that got no answer lifts the hold on
        // the next steps all the same, with one line.
        let not_consulted = || {
            if self.routing.review_consult_failed() {
                note(crate::review::NOT_CONSULTED);
            }
        };
        let Some(model) = self.routing.tool_model() else {
            let reason = match self.routing.unavailable() {
                Some(0) => "the decision model is unavailable: no answer".to_string(),
                Some(status) => format!("the decision model is unavailable: {status}"),
                None => "no decision model is picked for this session".to_string(),
            };
            not_consulted();
            return Ok(failed(&reason));
        };
        // Review on: a consultation needs the state to judge; one with
        // next to none is refused, is not sent, and covers no step.
        if self.routing.review() && input.state.trim().chars().count() < crate::review::STATE_MIN {
            return Ok(failed(crate::review::NO_STATE));
        }
        // Review on: a turn's calls are capped; the rest get no answer and
        // no step is held for the rest of the turn.
        if !self.routing.take_review_call() {
            if self.routing.review_cap_reached() {
                note(&crate::review::cap_line());
            }
            return Ok(failed(govrun_govern::decide::REVIEW_LIMIT));
        }
        let (state, cut) = decided::capped_state(&input.state);
        let levels = match &form {
            Form::Score(l) => l.len(),
            _ => 0,
        };
        let req = DecisionRequest {
            model: model.model().to_string(),
            state: match state {
                State::Text(t) if t.trim().is_empty() => State::Text("(no state given)".into()),
                s => s,
            },
            questions: vec![decided::question(
                decided::QUESTION_ID,
                &input.question,
                &form,
            )],
        };
        // The call runs in its own task: a stop returns at once, and an
        // answer that still arrives (and is billed) is audited all the
        // same. The client holds its own deadline; this one is a backstop.
        let wait = govrun_provider::DECISION_DEADLINE + Duration::from_secs(1);
        let gate = scope.as_ref().map(|s| s.gate.clone());
        let (m, r) = (model.clone(), req.clone());
        let audited = gate.clone();
        let task = tokio::spawn(async move {
            let out = tokio::time::timeout(wait, m.decide(&r)).await;
            if let (Ok(Ok(resp)), Some(g)) = (&out, &audited) {
                g.decision_asked(
                    m.audit_route(),
                    vec![decided::QUESTION_ID.to_string()],
                    resp,
                    decided::AGENT_PURPOSE,
                );
            }
            out
        });
        let joined = match scope.as_ref().map(|s| s.cancel.clone()) {
            Some(cancel) => tokio::select! {
                r = task => r,
                _ = cancel.cancelled() => {
                    return Ok(failed(STOPPED));
                }
            },
            None => task.await,
        };
        let Ok(result) = joined else {
            not_consulted();
            return Ok(failed("the call did not finish"));
        };
        // A failure never stops the turn: the agent gets a typed null with
        // the reason, and the LLM goes on.
        let resp = match result {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                let reason = decided::reason(&e);
                if let Some(line) = self.routing.failed(&e) {
                    note(&line);
                }
                note(&decided::no_answer_line(&input.question, &reason));
                not_consulted();
                return Ok(failed(&reason));
            }
            Err(_) => {
                if let Some(line) = self.routing.timed_out() {
                    note(&line);
                }
                note(&decided::no_answer_line(
                    &input.question,
                    decided::DEADLINE_REASON,
                ));
                not_consulted();
                return Ok(failed(decided::DEADLINE_REASON));
            }
        };
        self.routing.review_consulted();
        if gate.is_none() {
            self.routing.answered();
        }
        let line = decided::decided_line(&input.question, &resp, levels);
        if let Some(s) = &scope {
            s.observer.decision_call(
                decided::AGENT_PURPOSE,
                &resp.audit_answers(),
                resp.cost_usd.unwrap_or(0.0),
                resp.latency_ms,
            );
        }
        note(&line);
        let mut v = resp
            .answers
            .first()
            .map(|a| decided::answer_json(&a.kind))
            .unwrap_or_else(|| decided::answer_json(&govrun_provider::AnswerKind::Refusal));
        if cut && let Some(o) = v.as_object_mut() {
            o.insert("note".into(), decided::cut_note().into());
        }
        let text = serde_json::to_string(&v).unwrap_or_else(|_| "{}".into());
        let summary = line.strip_prefix("decided: ").unwrap_or(&line).to_string();
        Ok(outcome(text, summary))
    }
}
