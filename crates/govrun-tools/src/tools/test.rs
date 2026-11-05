//! `test`: the project's test command, judged and run exactly like the
//! bash command it is, returning the counts and only the failures.

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::bash::{self, BashTool};
use super::test_parse::{self, Parsed};
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

/// What the tool says when no command is named or known.
pub const UNKNOWN: &str = "no test command known · name one";
/// Failures listed at most.
pub const FAILURES_MAX: usize = 25;
/// Lines of an unparsed run's tail.
const TAIL_LINES: usize = 40;

/// The command the brief names for a whole test run, shared with the
/// session (the agent sets it when the brief loads).
pub type Configured = Arc<Mutex<Option<String>>>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    command: Option<String>,
    filter: Option<String>,
    timeout_s: Option<u64>,
}

pub struct TestTool {
    limits: Arc<Limits>,
    bash: BashTool,
    configured: Configured,
}

impl TestTool {
    pub fn new(limits: Arc<Limits>, configured: Configured) -> Self {
        Self {
            bash: BashTool::new(limits.clone()),
            limits,
            configured,
        }
    }
}

/// The usual whole-run command for the project files at `ws`.
pub fn detect(ws: &Path) -> Option<&'static str> {
    let has = |f: &str| ws.join(f).is_file();
    if has("Cargo.toml") {
        Some("cargo test")
    } else if has("package.json") {
        Some("npm test")
    } else if has("pyproject.toml")
        || has("pytest.ini")
        || has("setup.cfg")
        || has("tox.ini")
        || has("conftest.py")
    {
        Some("pytest -q")
    } else if has("go.mod") {
        Some("go test ./...")
    } else {
        None
    }
}

/// `s` as one shell word.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `command` with `filter` added the way its runner takes one, or `None`
/// when the runner is not one the tool knows.
fn with_filter(command: &str, filter: &str) -> Option<String> {
    let c = command.trim();
    let q = quoted(filter);
    let words: Vec<&str> = c.split_whitespace().collect();
    let at = |i: usize| words.get(i).copied().unwrap_or("");
    if at(0) == "cargo" && at(1) == "test" {
        // Before any `--`: the name filter is cargo's own argument.
        return Some(match c.split_once(" -- ") {
            Some((a, b)) => format!("{a} {q} -- {b}"),
            None => format!("{c} {q}"),
        });
    }
    if at(0) == "pytest" || (at(0).starts_with("python") && at(1) == "-m" && at(2) == "pytest") {
        return Some(format!("{c} -k {q}"));
    }
    if at(0) == "npm" && at(1) == "test" {
        return Some(if c.contains(" -- ") {
            format!("{c} -t {q}")
        } else {
            format!("{c} -- -t {q}")
        });
    }
    if at(0) == "npx" && matches!(at(1), "jest" | "vitest") {
        return Some(format!("{c} -t {q}"));
    }
    if at(0) == "go" && at(1) == "test" {
        return Some(format!("{c} -run {q}"));
    }
    None
}

/// The command to run: the named one or the session's, else the detected
/// one, with the filter added. `Err` is the model-facing reason.
fn resolve(input: &Input, configured: &Configured, ws: &Path) -> Result<String, String> {
    let named = input
        .command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let base = match named {
        Some(c) => c.to_string(),
        None => configured
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .filter(|c| !c.trim().is_empty())
            .or_else(|| detect(ws).map(str::to_string))
            .ok_or_else(|| UNKNOWN.to_string())?,
    };
    match input
        .filter
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        None => Ok(base),
        Some(f) => with_filter(&base, f).ok_or_else(|| {
            "filter needs cargo test, pytest, npm test, jest, vitest or go test · put it in command"
                .to_string()
        }),
    }
}

/// The call the agent hands the gate: a `test` call without a command
/// gets the one it would run, and the filter is folded into it, so the
/// floor, the policy and the audit judge the very command that runs.
pub fn prepared(input: &Value, configured: &Configured, ws: &Path) -> Value {
    let Ok(i) = serde_json::from_value::<Input>(input.clone()) else {
        return input.clone();
    };
    let Ok(command) = resolve(&i, configured, ws) else {
        return input.clone();
    };
    let mut out = Map::new();
    out.insert("command".into(), Value::String(command));
    if let Some(t) = i.timeout_s {
        out.insert("timeout_s".into(), json!(t));
    }
    Value::Object(out)
}

fn doc_text(doc: Map<String, Value>) -> String {
    let mut text = govrun_toon::to_toon(&Value::Object(doc));
    text.push('\n');
    text
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
}

/// The outcome summary, `test · 212 passed · 1 failed → exit 1` (or
/// `test · not parsed → exit 2`): the figure the receipt and the
/// learning record read back, and the exit the gate records.
pub fn summary(parsed: Option<&Parsed>, code: &str) -> String {
    let counts = match parsed {
        Some(p) => format!("{} passed · {} failed", p.passed, p.failed),
        None => "not parsed".to_string(),
    };
    format!("test · {counts} → exit {code}")
}

#[async_trait]
impl Tool for TestTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::test(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let cwd = fence.shell_cwd();
        // No command known: the intent is an empty one; the run says so.
        let command = resolve(&input, &self.configured, fence.workspace()).unwrap_or_default();
        Ok(bash::shell_intent(
            &command,
            fence,
            cwd,
            None,
            ToolKind::Test,
            "test",
        ))
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let command = match resolve(&input, &self.configured, cx.fence.workspace()) {
            Ok(c) => c,
            Err(why) => {
                let mut m = Map::new();
                m.insert("unavailable".into(), json!(why));
                return Ok(ToolOutcome::new(doc_text(m), "test · no command".into()));
            }
        };
        let mut bash_input = Map::new();
        bash_input.insert("command".into(), Value::String(command));
        if let Some(t) = input.timeout_s {
            bash_input.insert("timeout_s".into(), json!(t));
        }
        let bash_call = ToolCall {
            id: call.id.clone(),
            name: "bash".into(),
            input: Value::Object(bash_input),
        };
        let (ran, ex) = self.bash.execute(&bash_call, cx).await?;
        let key = match &ex.spilled {
            Some(k) => k.clone(),
            None => cx.spill.put(&call.id, &ex.full).key,
        };
        let parsed = test_parse::parse(&ex.full);
        let mut doc = Map::new();
        if let Some(p) = &parsed {
            doc.insert("passed".into(), json!(p.passed));
            doc.insert("failed".into(), json!(p.failed));
            doc.insert("skipped".into(), json!(p.skipped));
            let shown: Vec<Value> = p
                .failures
                .iter()
                .take(FAILURES_MAX)
                .map(|f| {
                    let mut m = Map::new();
                    m.insert("name".into(), json!(f.name));
                    if let Some(file) = &f.file {
                        m.insert("file".into(), json!(file));
                    }
                    if let Some(line) = f.line {
                        m.insert("line".into(), json!(line));
                    }
                    m.insert("message".into(), json!(f.message));
                    Value::Object(m)
                })
                .collect();
            doc.insert("failures".into(), Value::Array(shown));
            if p.failures.len() > FAILURES_MAX {
                doc.insert("capped".into(), json!(true));
            }
        }
        let exit: Value = ex
            .code
            .parse::<i64>()
            .map_or_else(|_| ex.code.clone().into(), Into::into);
        doc.insert("exit_code".into(), exit);
        if ex.timed_out {
            doc.insert("timed_out".into(), json!(true));
        }
        if parsed.is_none() {
            doc.insert("parsed".into(), json!(false));
            doc.insert("tail".into(), json!(tail(&ex.full)));
        }
        let log = govrun_context::spill::spill_path(cx.spill.folder().as_deref(), &key);
        doc.insert("log".into(), json!(log));
        let mut out = ToolOutcome::new(doc_text(doc), summary(parsed.as_ref(), &ex.code));
        out.shape = ran.shape;
        out.redactions = ran.redactions;
        Ok(out)
    }
}
