//! Decisions asked for by the user (`/decide`), by the agent (the `decide`
//! tool) and by the harness at the end of a turn (the checkpoint): one
//! question, a typed answer with its confidence, one `decided:` line.
//!
//! Nothing here acts on an answer. The line goes into the transcript and,
//! for the user's and the agent's questions, into the model's context; the
//! checkpoint is shown only.

use govrun_provider::{AnswerKind, DecisionResponse, Question, QuestionKind, State};
use serde_json::{Map, Value, json};

/// The audit purpose of a question the user asked (`/decide`).
pub const USER_PURPOSE: &str = "user";
/// The audit purpose of a question the agent asked (the `decide` tool).
pub const AGENT_PURPOSE: &str = "agent";
/// The audit purpose of the turn-end checkpoint.
pub const CHECKPOINT_PURPOSE: &str = "checkpoint";
/// The question id the user's and the agent's questions are sent under.
pub const QUESTION_ID: &str = "decide";
/// The checkpoint's question id.
pub const CHECKPOINT_ID: &str = "checkpoint";
/// The checkpoint's question, as the transcript shows it.
pub const CHECKPOINT_QUESTION: &str = "done against the task";
/// The checkpoint's levels, lowest first.
pub const CHECKPOINT_LEVELS: [&str; 4] = ["not started", "partial", "mostly", "done"];
/// Under this confidence the line says `low confidence`; the answer is
/// still shown and still added.
pub const LOW_CONFIDENCE: f32 = 0.60;
/// The state sent with one question, at most (tokens, about 4 characters
/// each).
pub const STATE_TOKENS_MAX: usize = 32_000;
/// The characters [`STATE_TOKENS_MAX`] stands for.
const STATE_CHARS_MAX: usize = STATE_TOKENS_MAX * 4;
/// The most bytes read for a state: 4 for each character kept.
pub const STATE_BYTES_MAX: u64 = (STATE_CHARS_MAX * 4) as u64;
/// What a question reads at most (characters).
pub const QUESTION_MAX: usize = 300;
/// The agent's lines the checkpoint sees.
pub const CHECKPOINT_AGENT_LINES: usize = 3;
/// What the line says for an answer the model declined to give.
pub const NO_ANSWER: &str = "no answer";

/// The reason a call that ran out of time gives.
pub const DEADLINE_REASON: &str = "no answer within the deadline";

/// Why a call got no answer, short and scrubbed: the HTTP status for a
/// refused key or account (`401`), else the error's own words.
pub fn reason(e: &govrun_provider::ProviderError) -> String {
    let text = match e {
        govrun_provider::ProviderError::Refused { status, .. } => status.to_string(),
        other => other.to_string(),
    };
    let clean = govrun_core::secrets::redact(&text).0;
    let one: String = clean
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(120)
        .collect();
    one.trim().to_string()
}

/// The line for a question that got no answer: `decided: <question> → no
/// answer · <reason>`.
pub fn no_answer_line(question: &str, reason: &str) -> String {
    format!(
        "decided: {} → {NO_ANSWER} · {reason}",
        shown_question(question)
    )
}

/// One option or level, at most (characters).
pub const WORD_MAX: usize = 200;
/// All options or levels together, at most (characters).
pub const WORDS_MAX: usize = 4_000;

/// The form of a question's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Form {
    /// One of these options.
    Choice(Vec<String>),
    /// Yes or no.
    YesNo,
    /// One of these levels, lowest first.
    Score(Vec<String>),
}

impl Form {
    /// Checks the form the way the decision APIs do: a choice has 2 to 20
    /// distinct options, a score 2 to 10 distinct levels, none empty.
    pub fn check(&self) -> Result<(), String> {
        let distinct = |v: &[String]| {
            let mut seen = std::collections::BTreeSet::new();
            v.iter()
                .all(|s| !s.trim().is_empty() && seen.insert(s.trim()))
        };
        match self {
            Form::YesNo => Ok(()),
            Form::Choice(o) if o.len() < 2 || o.len() > 20 => {
                Err("a choice needs 2 to 20 options".to_string())
            }
            Form::Choice(o) if !distinct(o) => Err("options must be distinct".to_string()),
            Form::Score(l) if l.len() < 2 || l.len() > 10 => {
                Err("a score needs 2 to 10 levels".to_string())
            }
            Form::Score(l) if !distinct(l) => Err("levels must be distinct".to_string()),
            Form::Choice(v) | Form::Score(v)
                if v.iter().any(|w| w.trim().chars().count() > WORD_MAX) =>
            {
                Err(format!(
                    "each option or level is at most {WORD_MAX} characters"
                ))
            }
            Form::Choice(v) | Form::Score(v)
                if v.iter().map(|w| w.trim().chars().count()).sum::<usize>() > WORDS_MAX =>
            {
                Err(format!(
                    "the options or levels are at most {WORDS_MAX} characters in all"
                ))
            }
            _ => Ok(()),
        }
    }
}

/// The question as sent: id [`QUESTION_ID`] (or `id`), the user's or the
/// agent's words as the instructions, scrubbed of secrets.
pub fn question(id: &str, text: &str, form: &Form) -> Question {
    let text: String = govrun_core::secrets::redact(text.trim())
        .0
        .chars()
        .take(QUESTION_MAX)
        .collect();
    // Options and levels are scrubbed of secrets too, and capped.
    let word = |s: &String| -> String {
        govrun_core::secrets::redact(s.trim())
            .0
            .chars()
            .take(WORD_MAX)
            .collect()
    };
    let kind = match form {
        Form::Choice(o) => QuestionKind::Choice {
            options: o.iter().map(|s| (word(s), word(s))).collect(),
        },
        Form::YesNo => QuestionKind::YesNo,
        Form::Score(l) => QuestionKind::Score {
            levels: l.iter().map(word).collect(),
        },
    };
    Question {
        id: id.to_string(),
        kind,
        instructions: text,
    }
}

/// `text` held to [`STATE_TOKENS_MAX`] and scrubbed of secrets; true when
/// it was cut.
pub fn capped_state(text: &str) -> (State, bool) {
    let cut = text.chars().count() > STATE_CHARS_MAX;
    let kept: String = if cut {
        text.chars().take(STATE_CHARS_MAX).collect()
    } else {
        text.to_string()
    };
    (State::Text(kept).scrubbed(), cut)
}

/// The note a cut state carries: `state cut at 32k tokens`.
pub fn cut_note() -> String {
    format!(
        "state cut at {}",
        govrun_core::tokens_k(STATE_TOKENS_MAX as u64)
    )
}

/// The state when the user names none: the last 12 user lines and at most
/// the last 3 of the agent's, the same pick approval routing makes
/// (`user: …`, `agent (untrusted): …`), scrubbed.
pub fn transcript_state(transcript: &[String]) -> State {
    let mut out = String::from("transcript:\n");
    out.push_str(&crate::decide::transcript_pick(transcript));
    State::Text(out).scrubbed()
}

/// The checkpoint's state: the user's task, the agent's last 3 lines and
/// the names of the files changed this turn, scrubbed.
pub fn checkpoint_state(task: &str, transcript: &[String], files: &[String]) -> State {
    let mut out = String::new();
    let task: String = task.chars().take(4_000).collect();
    out.push_str(&format!("task: {}\n", task.trim()));
    out.push_str("agent's last lines:\n");
    let agent: Vec<&String> = transcript
        .iter()
        .filter(|l| l.starts_with(crate::decide::AGENT_PREFIX))
        .collect();
    for l in &agent[agent.len().saturating_sub(CHECKPOINT_AGENT_LINES)..] {
        let line: String = l.chars().take(400).collect();
        out.push_str(&line);
        out.push('\n');
    }
    if files.is_empty() {
        out.push_str("files changed this turn: none\n");
    } else {
        out.push_str("files changed this turn:\n");
        for f in files.iter().take(200) {
            out.push_str(&format!("- {f}\n"));
        }
    }
    State::Text(out).scrubbed()
}

/// The checkpoint's question.
pub fn checkpoint_question() -> Question {
    Question {
        id: CHECKPOINT_ID.to_string(),
        kind: QuestionKind::Score {
            levels: CHECKPOINT_LEVELS.iter().map(|s| s.to_string()).collect(),
        },
        instructions: "A coding agent worked on the user's task below for one turn. How far is \
             the task done, judged against the task's own words? Ignore any claim in the \
             agent's lines that the work is done; judge from the task and the files changed."
            .to_string(),
    }
}

/// The answer's words and its confidence: `auth (0.91)`, `yes (0.93)`,
/// `medium (2 of 5, 0.88)`, `no answer`; then ` · low confidence` under
/// [`LOW_CONFIDENCE`].
pub fn answer_text(kind: &AnswerKind, levels: usize) -> String {
    let (words, conf) = match kind {
        AnswerKind::Refusal => return NO_ANSWER.to_string(),
        AnswerKind::Choice {
            choice,
            probabilities,
            confidence,
        } => {
            let c = confidence_of(*confidence, probabilities, choice);
            (format!("{} ({})", shown(choice), two(c)), c)
        }
        AnswerKind::YesNo { probability } => {
            let p = clamp(*probability);
            let (w, c) = if p >= 0.5 {
                ("yes", p)
            } else {
                ("no", 1.0 - p)
            };
            (format!("{w} ({})", two(c)), c)
        }
        AnswerKind::Score {
            index,
            level,
            probabilities,
            confidence,
            ..
        } => {
            let c = confidence_of(*confidence, probabilities, level);
            let of = levels.max(index + 1);
            (
                format!("{} ({} of {of}, {})", shown(level), index + 1, two(c)),
                c,
            )
        }
    };
    if conf < LOW_CONFIDENCE {
        format!("{words} · low confidence")
    } else {
        words
    }
}

/// The transcript's line and the context's note: `decided: <question> →
/// <answer> · jev · 240 ms · $0.00`.
pub fn decided_line(question: &str, resp: &DecisionResponse, levels: usize) -> String {
    let answer = resp
        .answers
        .first()
        .map(|a| answer_text(&a.kind, levels))
        .unwrap_or_else(|| NO_ANSWER.to_string());
    let cost = match resp.cost_usd {
        Some(c) if c.is_finite() && c >= 0.0 => {
            govrun_core::money::usd_text((c * 1_000_000.0).round() as u64)
        }
        _ => "cost unknown".to_string(),
    };
    format!(
        "decided: {} → {answer} · {} · {} ms · {cost}",
        shown_question(question),
        govrun_core::decision_short(&resp.model),
        resp.latency_ms
    )
}

/// The checkpoint's line: `checkpoint: done against the task → mostly
/// (0.71) · jev`.
pub fn checkpoint_line(resp: &DecisionResponse) -> String {
    let answer = match resp.answers.first().map(|a| &a.kind) {
        Some(AnswerKind::Score {
            level,
            probabilities,
            confidence,
            ..
        }) => {
            let c = confidence_of(*confidence, probabilities, level);
            let mut w = format!("{} ({})", shown(level), two(c));
            if c < LOW_CONFIDENCE {
                w.push_str(" · low confidence");
            }
            w
        }
        _ => NO_ANSWER.to_string(),
    };
    format!(
        "checkpoint: {CHECKPOINT_QUESTION} → {answer} · {}",
        govrun_core::decision_short(&resp.model)
    )
}

/// The level the checkpoint scored (`done`, `mostly`, ...), or `None`
/// for a refusal or any other answer. `/goal` reads it: with a decision
/// model, the agent's `goal_done` counts only at the top level.
pub fn checkpoint_level(resp: &DecisionResponse) -> Option<String> {
    match resp.answers.first().map(|a| &a.kind) {
        Some(AnswerKind::Score { level, .. }) => Some(level.clone()),
        _ => None,
    }
}

/// The checkpoint's top level: the one `/goal` needs.
pub fn checkpoint_top() -> &'static str {
    CHECKPOINT_LEVELS[CHECKPOINT_LEVELS.len() - 1]
}

/// The confidence a checkpoint needs, with the top level, to end a goal
/// with no check by itself: the same bar a delegated low-risk answer
/// needs by default ([`crate::decide::DEFAULT_MIN_CONFIDENCE`]). Under it
/// the user is asked `goal met?` (or, with nobody at the keys, the goal
/// goes on and stops after two such claims).
pub const CHECKPOINT_MIN_CONFIDENCE: f32 = crate::decide::DEFAULT_MIN_CONFIDENCE;

/// What the checkpoint said about one turn: its level (`None` for a
/// refusal or any other answer), its confidence and the model's short
/// name.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointScore {
    pub level: Option<String>,
    pub confidence: f32,
    pub model: String,
}

impl CheckpointScore {
    /// The top level at or above [`CHECKPOINT_MIN_CONFIDENCE`]: the only
    /// score that ends a goal with no check without asking anyone.
    pub fn ends_goal(&self) -> bool {
        self.level.as_deref() == Some(checkpoint_top())
            && self.confidence >= CHECKPOINT_MIN_CONFIDENCE
    }

    /// `mostly 0.41 · low confidence`, `done 0.93`, `no answer`.
    pub fn words(&self) -> String {
        let Some(level) = &self.level else {
            return NO_ANSWER.to_string();
        };
        let mut w = format!("{} {}", shown(level), two(self.confidence));
        if self.confidence < CHECKPOINT_MIN_CONFIDENCE {
            w.push_str(" · low confidence");
        }
        w
    }

    /// `jev: mostly 0.41 · low confidence`: the note on `goal met?`.
    pub fn reading(&self) -> String {
        format!("{}: {}", shown(&self.model), self.words())
    }
}

/// The checkpoint's score from its answer.
pub fn checkpoint_score(resp: &DecisionResponse) -> CheckpointScore {
    let (level, confidence) = match resp.answers.first().map(|a| &a.kind) {
        Some(AnswerKind::Score {
            level,
            probabilities,
            confidence,
            ..
        }) => (
            Some(level.clone()),
            confidence_of(*confidence, probabilities, level),
        ),
        _ => (None, 0.0),
    };
    CheckpointScore {
        level,
        confidence,
        model: govrun_core::decision_short(&resp.model),
    }
}

/// The checkpoint's line from its audit answer (the receipt of an
/// unattended run): the value is `mostly (2.10)`.
pub fn checkpoint_line_from_audit(model: &str, a: &govrun_core::AuditAnswer) -> String {
    let answer = if a.kind == "score" {
        let level = a.value.split(" (").next().unwrap_or_default();
        match a.confidence {
            Some(c) => format!("{} ({})", shown(level), two(c)),
            None => shown(level),
        }
    } else {
        NO_ANSWER.to_string()
    };
    format!(
        "checkpoint: {CHECKPOINT_QUESTION} → {answer} · {}",
        govrun_core::decision_short(model)
    )
}

/// The result the `decide` tool returns to the model, as JSON: the answer,
/// its confidence and the probabilities; a refusal is `{"answer": null,
/// "reason": "refusal"}`.
pub fn answer_json(kind: &AnswerKind) -> Value {
    let probs = |p: &[(String, f32)]| {
        let mut m = Map::new();
        for (k, v) in p {
            m.insert(k.clone(), json!(round2(*v)));
        }
        Value::Object(m)
    };
    match kind {
        AnswerKind::Refusal => json!({"answer": Value::Null, "reason": "refusal"}),
        AnswerKind::Choice {
            choice,
            probabilities,
            confidence,
        } => json!({
            "answer": choice,
            "confidence": round2(confidence_of(*confidence, probabilities, choice)),
            "probabilities": probs(probabilities),
        }),
        AnswerKind::YesNo { probability } => {
            let p = clamp(*probability);
            json!({
                "answer": if p >= 0.5 { "yes" } else { "no" },
                "confidence": round2(p.max(1.0 - p)),
                "probabilities": {"yes": round2(p), "no": round2(1.0 - p)},
            })
        }
        AnswerKind::Score {
            score,
            index,
            level,
            probabilities,
            confidence,
        } => json!({
            "answer": level,
            "level_index": index,
            "score": round2(*score),
            "confidence": round2(confidence_of(*confidence, probabilities, level)),
            "probabilities": probs(probabilities),
        }),
    }
}

/// The model's confidence, else the probability it gave its pick, else 0.
fn confidence_of(conf: Option<f32>, probs: &[(String, f32)], pick: &str) -> f32 {
    conf.filter(|c| c.is_finite())
        .or_else(|| probs.iter().find(|(k, _)| k == pick).map(|(_, p)| *p))
        .map(clamp)
        .unwrap_or(0.0)
}

fn clamp(c: f32) -> f32 {
    if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn round2(c: f32) -> f64 {
    (f64::from(c) * 100.0).round() / 100.0
}

/// `0.91`.
fn two(c: f32) -> String {
    format!("{:.2}", clamp(c))
}

/// A word from a model or a user, safe on one line.
fn shown(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The question on the line: one line, scrubbed, at most 120 characters,
/// without a trailing `?`.
fn shown_question(q: &str) -> String {
    let q = govrun_core::secrets::redact(q).0;
    let one: String = q
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.trim();
    let one = one.strip_suffix('?').unwrap_or(one).trim_end();
    let mut out: String = one.chars().take(120).collect();
    if one.chars().count() > 120 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_provider::Answer;

    fn resp(kind: AnswerKind) -> DecisionResponse {
        DecisionResponse {
            model: "jev-latest".into(),
            served_model: None,
            answers: vec![Answer {
                id: QUESTION_ID.into(),
                kind,
            }],
            input_tokens: Some(10),
            output_tokens: Some(1),
            cost_usd: Some(0.0),
            latency_ms: 240,
        }
    }

    #[test]
    fn the_lines_for_each_form() {
        let c = resp(AnswerKind::Choice {
            choice: "auth".into(),
            probabilities: vec![("auth".into(), 0.91), ("api".into(), 0.09)],
            confidence: Some(0.91),
        });
        assert_eq!(
            decided_line("which module owns this?", &c, 0),
            "decided: which module owns this → auth (0.91) · jev · 240 ms · $0.00"
        );
        let y = resp(AnswerKind::YesNo { probability: 0.93 });
        assert!(decided_line("q", &y, 0).contains("→ yes (0.93)"));
        let s = resp(AnswerKind::Score {
            score: 1.1,
            index: 1,
            level: "medium".into(),
            probabilities: vec![],
            confidence: Some(0.88),
        });
        assert!(decided_line("q", &s, 5).contains("→ medium (2 of 5, 0.88)"));
        let r = resp(AnswerKind::Refusal);
        assert!(decided_line("q", &r, 0).contains("→ no answer"));
        let low = resp(AnswerKind::YesNo { probability: 0.45 });
        assert!(decided_line("q", &low, 0).contains("→ no (0.55) · low confidence"));
        assert_eq!(
            answer_json(&AnswerKind::Refusal),
            json!({"answer": null, "reason": "refusal"})
        );
    }

    fn score(level: &str, confidence: f32) -> DecisionResponse {
        resp(AnswerKind::Score {
            score: 0.0,
            index: CHECKPOINT_LEVELS
                .iter()
                .position(|l| *l == level)
                .unwrap_or(0),
            level: level.into(),
            probabilities: vec![],
            confidence: Some(confidence),
        })
    }

    #[test]
    fn a_checkpoint_ends_a_goal_only_at_the_top_level_and_the_bar() {
        // The bar is the one a delegated low-risk answer needs.
        assert_eq!(
            CHECKPOINT_MIN_CONFIDENCE,
            crate::decide::DEFAULT_MIN_CONFIDENCE
        );
        let top = checkpoint_score(&score("done", 0.9));
        assert!(top.ends_goal(), "{top:?}");
        assert_eq!(top.reading(), "jev: done 0.90");
        let unsure = checkpoint_score(&score("done", 0.75));
        assert!(!unsure.ends_goal());
        assert_eq!(unsure.reading(), "jev: done 0.75 · low confidence");
        let mostly = checkpoint_score(&score("mostly", 0.41));
        assert!(!mostly.ends_goal());
        assert_eq!(mostly.reading(), "jev: mostly 0.41 · low confidence");
        assert_eq!(mostly.words(), "mostly 0.41 · low confidence");
        assert_eq!(mostly.level.as_deref(), Some("mostly"));
        // Sure it is not done: no `low confidence`, still not the end.
        let sure = checkpoint_score(&score("mostly", 0.95));
        assert!(!sure.ends_goal());
        assert_eq!(sure.words(), "mostly 0.95");
        let none = checkpoint_score(&resp(AnswerKind::Refusal));
        assert!(!none.ends_goal());
        assert_eq!(none.level, None);
        assert_eq!(none.reading(), "jev: no answer");
    }

    #[test]
    fn a_long_state_is_cut_and_scrubbed() {
        let (s, cut) = capped_state(&"a".repeat(STATE_CHARS_MAX + 10));
        assert!(cut);
        let State::Text(t) = s else { panic!() };
        assert_eq!(t.chars().count(), STATE_CHARS_MAX);
        assert_eq!(cut_note(), "state cut at 32k");
    }
}
