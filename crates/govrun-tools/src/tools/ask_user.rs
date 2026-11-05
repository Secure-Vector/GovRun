//! The `ask_user` tool: the model asks the user one question, with options
//! when it has them, and waits for the answer. It writes nothing and runs
//! nothing; what shows the question and takes the answer is an [`Asker`]
//! the harness supplies. Where no one can answer (a headless run, a queue,
//! `--auto`, a child, an attached screen) the asker says so and the tool
//! returns that at once.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;
use serde_json::json;

use crate::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, ToolSource};

/// The tool's name.
pub const ASK_USER: &str = "ask_user";

/// The longest question, in characters.
pub const QUESTION_MAX: usize = 300;
/// The fewest and the most options a question may carry.
pub const OPTIONS_MIN: usize = 2;
pub const OPTIONS_MAX: usize = 5;
/// The longest option and default, in characters.
pub const OPTION_MAX: usize = 60;
/// The longest free-text answer handed to the model, in characters.
pub const ANSWER_MAX: usize = 2000;

/// Why a question was not shown where no one can answer it.
pub const NO_ONE: &str = "no one to ask";
/// Why an attached screen cannot answer.
pub const FIRST_SCREEN: &str = "picks are made on the first screen";
/// Why a second question was not shown.
pub const BUSY: &str = "busy";

/// The word the audit row and the transcript give a skipped question.
pub const SKIPPED_WORD: &str = "(skipped)";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    question: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    default: Option<String>,
}

/// One question as the model asked it, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub question: String,
    pub options: Vec<String>,
    pub default: Option<String>,
}

/// What came back for a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The user picked option `n` (0-based).
    Pick(usize),
    /// The user typed an answer.
    Text(String),
    /// The user skipped it (Esc, or Enter on an empty input).
    Skipped,
    /// A question is already open.
    Busy,
    /// No one can answer here; the reason.
    NoOne(String),
}

/// Shows a question to the user and waits for the reply.
#[async_trait]
pub trait Asker: Send + Sync {
    /// `call_id` names the question; the same id is on the transcript row.
    async fn ask(&self, call_id: &str, q: &Question) -> Reply;
}

fn parse_input(call: &ToolCall) -> Result<Question, ToolError> {
    let input: Input = serde_json::from_value(call.input.clone())
        .map_err(|e| ToolError::BadInput(e.to_string()))?;
    let question = input.question.trim().to_string();
    if question.is_empty() {
        return Err(ToolError::BadInput("question is empty".into()));
    }
    if question.chars().count() > QUESTION_MAX {
        return Err(ToolError::BadInput(format!(
            "question is over {QUESTION_MAX} characters"
        )));
    }
    let options: Vec<String> = input.options.iter().map(|o| o.trim().to_string()).collect();
    if !options.is_empty() {
        if options.len() < OPTIONS_MIN || options.len() > OPTIONS_MAX {
            return Err(ToolError::BadInput(format!(
                "give {OPTIONS_MIN} to {OPTIONS_MAX} options, or none"
            )));
        }
        if options
            .iter()
            .any(|o| o.is_empty() || o.chars().count() > OPTION_MAX)
        {
            return Err(ToolError::BadInput(format!(
                "each option is 1 to {OPTION_MAX} characters"
            )));
        }
    }
    let default = input
        .default
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());
    if default
        .as_ref()
        .is_some_and(|d| d.chars().count() > OPTION_MAX)
    {
        return Err(ToolError::BadInput(format!(
            "default is over {OPTION_MAX} characters"
        )));
    }
    Ok(Question {
        question,
        options,
        default,
    })
}

fn clip(s: &str, n: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        let mut t: String = one.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn shown_question(q: &str) -> String {
    clip(&govrun_core::secrets::redact(q.trim()).0, 80)
}

/// `asked you · "<question>"`, the question redacted.
pub fn asked_line(question: &str) -> String {
    format!("asked you · \"{}\"", shown_question(question))
}

/// The summary of a finished question: `asked you · "<question>" →
/// <answer>`, or `→ (skipped)` / `→ (<reason>)`. The answer is redacted.
pub fn summary_line(question: &str, reply: &Reply, q: &Question) -> String {
    let tail = match reply {
        Reply::Pick(i) => clip(
            &govrun_core::secrets::redact(q.options.get(*i).map_or("", String::as_str)).0,
            60,
        ),
        Reply::Text(t) => clip(&govrun_core::secrets::redact(t).0, 60),
        Reply::Skipped => SKIPPED_WORD.to_string(),
        Reply::Busy => format!("({BUSY})"),
        Reply::NoOne(why) => format!("({why})"),
    };
    format!("{} → {tail}", asked_line(question))
}

/// The result the model reads.
pub fn result_json(q: &Question, reply: &Reply) -> serde_json::Value {
    let cut = |t: &str| -> String { t.chars().take(ANSWER_MAX).collect() };
    match reply {
        Reply::Pick(i) => match q.options.get(*i) {
            Some(o) => json!({"answer": o, "chosen": i, "skipped": false}),
            None => json!({"answer": null, "chosen": null, "skipped": true}),
        },
        Reply::Text(t) => json!({"answer": cut(t), "chosen": null, "skipped": false}),
        Reply::Skipped => match &q.default {
            Some(d) => {
                let chosen = q.options.iter().position(|o| o == d);
                json!({"answer": d, "chosen": chosen, "skipped": true})
            }
            None => json!({"answer": null, "chosen": null, "skipped": true}),
        },
        Reply::Busy => json!({"answer": null, "skipped": true, "reason": BUSY}),
        Reply::NoOne(why) => json!({"answer": null, "skipped": true, "reason": why}),
    }
}

/// The tool.
pub struct AskUserTool {
    asker: Arc<dyn Asker>,
}

impl AskUserTool {
    pub fn new(asker: Arc<dyn Asker>) -> AskUserTool {
        AskUserTool { asker }
    }
}

#[async_trait]
impl Tool for AskUserTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::ask_user()
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let q = parse_input(call)?;
        Ok(Intent {
            kind: ToolKind::AskUser,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary: asked_line(&q.question),
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let q = parse_input(call)?;
        let reply = self.asker.ask(&call.id, &q).await;
        let text = result_json(&q, &reply).to_string();
        Ok(ToolOutcome {
            summary: summary_line(&q.question, &reply, &q),
            bytes: text.len(),
            text,
            files_touched: Vec::new(),
            duration: Duration::ZERO,
            redactions: 0,
            shape: None,
            redirects: Vec::new(),
            change: None,
            image: None,
        })
    }
}

/// Offers `ask_user` with `asker` behind it.
pub struct AskUserSource(pub Arc<dyn Asker>);

impl ToolSource for AskUserSource {
    fn specs(&self) -> Vec<ToolSpec> {
        vec![crate::spec::ask_user()]
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == ASK_USER).then(|| Arc::new(AskUserTool::new(self.0.clone())) as Arc<dyn Tool>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(opts: &[&str], default: Option<&str>) -> Question {
        Question {
            question: "which module?".into(),
            options: opts.iter().map(|s| s.to_string()).collect(),
            default: default.map(str::to_string),
        }
    }

    #[test]
    fn the_result_shapes() {
        let two = q(&["auth", "billing"], Some("auth"));
        assert_eq!(
            result_json(&two, &Reply::Pick(1)),
            json!({"answer": "billing", "chosen": 1, "skipped": false})
        );
        assert_eq!(
            result_json(&two, &Reply::Text("the cli".into())),
            json!({"answer": "the cli", "chosen": null, "skipped": false})
        );
        assert_eq!(
            result_json(&two, &Reply::Skipped),
            json!({"answer": "auth", "chosen": 0, "skipped": true})
        );
        assert_eq!(
            result_json(&q(&[], None), &Reply::Skipped),
            json!({"answer": null, "chosen": null, "skipped": true})
        );
        assert_eq!(
            result_json(&two, &Reply::NoOne(NO_ONE.into()))["reason"],
            NO_ONE
        );
    }

    #[test]
    fn the_input_is_checked() {
        let call = |v: serde_json::Value| ToolCall {
            id: "c".into(),
            name: ASK_USER.into(),
            input: v,
        };
        assert!(parse_input(&call(json!({"question": "x?"}))).is_ok());
        assert!(parse_input(&call(json!({"question": ""}))).is_err());
        assert!(parse_input(&call(json!({"question": "x", "options": ["a"]}))).is_err());
        assert!(
            parse_input(&call(
                json!({"question": "x", "options": ["a","b","c","d","e","f"]})
            ))
            .is_err()
        );
        assert!(parse_input(&call(json!({"question": "x", "options": ["a","b"]}))).is_ok());
        assert!(parse_input(&call(json!({"question": "x".repeat(301)}))).is_err());
    }

    #[test]
    fn the_summary_redacts_and_marks_a_skip() {
        let two = q(&["auth", "billing"], None);
        assert_eq!(
            summary_line("which module?", &Reply::Pick(0), &two),
            "asked you · \"which module?\" → auth"
        );
        assert!(summary_line("which module?", &Reply::Skipped, &two).ends_with("→ (skipped)"));
    }
}
