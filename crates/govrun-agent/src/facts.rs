//! Fact extraction at the end of a turn. Deterministic: plain text rules
//! over what the turn did, no model call.

use std::path::{Path, PathBuf};

use govrun_tools::ShapeClass;
use serde_json::Value;

use crate::memory::{Fact, FactKind};

/// What one call of the turn did, as fact extraction needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct CallRecord {
    pub tool: String,
    pub input: Value,
    /// Ran and returned a result (not refused, not a tool error).
    pub ok: bool,
    /// The ToolError variant name when the tool failed (never its text,
    /// which can quote file content).
    pub error: Option<String>,
    /// Resolved targets (from the intent).
    pub paths: Vec<PathBuf>,
    pub files_touched: Vec<PathBuf>,
    /// Bash exit code.
    pub exit: Option<i32>,
    pub shape: Vec<ShapeClass>,
}

const DECISION_PREFIXES: [&str; 2] = ["Decision:", "Decided:"];

fn rel(workspace: &Path, p: &Path) -> String {
    let canon = workspace.canonicalize().ok();
    p.strip_prefix(workspace)
        .ok()
        .or_else(|| canon.as_ref().and_then(|c| p.strip_prefix(c).ok()))
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Longest fact text kept, in characters (plus the ellipsis).
pub const FACT_MAX_CHARS: usize = 200;

/// Cuts `text` to `max` characters at a word boundary, marking the cut.
pub fn cap(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    let cut = head
        .rfind(char::is_whitespace)
        .filter(|&i| i > 0)
        .unwrap_or(head.len());
    format!("{}…", head[..cut].trim_end())
}

/// Adds a fact after redaction and capping. A fact in which a secret was
/// found is dropped: memory never keeps even a redacted secret.
fn push_unique(out: &mut Vec<Fact>, mut f: Fact) {
    let (text, found) = govrun_tools::secrets::redact(&f.text);
    if found > 0 {
        return;
    }
    f.text = cap(&text, FACT_MAX_CHARS);
    if !out.iter().any(|x| x.kind == f.kind && x.text == f.text) {
        out.push(f);
    }
}

/// Facts from one turn: decisions, locations, verified commands, gotchas.
pub fn extract(
    turn: u32,
    workspace: &Path,
    assistant_text: &[String],
    calls: &[CallRecord],
) -> Vec<Fact> {
    let source = format!("turn {turn}");
    let fact = |kind, text: String, files: Vec<String>, confidence| Fact {
        kind,
        text,
        files,
        confidence,
        source: source.clone(),
    };
    let lines: Vec<&str> = assistant_text
        .iter()
        .flat_map(|t| t.lines())
        .map(str::trim)
        .collect();
    let mut out = Vec::new();

    // Decisions: assistant lines that say so.
    for l in &lines {
        for p in DECISION_PREFIXES {
            if let Some(rest) = l.strip_prefix(p) {
                let rest = rest.trim();
                if !rest.is_empty() {
                    push_unique(
                        &mut out,
                        fact(FactKind::Decision, rest.to_string(), vec![], 0.9),
                    );
                }
            }
        }
    }

    // Locations: files changed by edit and write, with a purpose line when
    // the assistant text names the file.
    for c in calls
        .iter()
        .filter(|c| c.ok && matches!(c.tool.as_str(), "edit" | "write" | "patch"))
    {
        let files = if c.files_touched.is_empty() {
            &c.paths
        } else {
            &c.files_touched
        };
        for f in files {
            let path = rel(workspace, f);
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone());
            let purpose = lines
                .iter()
                .find(|l| !l.is_empty() && l.contains(name.as_str()))
                .map(|l| l.chars().take(120).collect::<String>())
                .unwrap_or_else(|| format!("changed in {source}"));
            push_unique(
                &mut out,
                fact(
                    FactKind::Location,
                    format!("{path}: {purpose}"),
                    vec![path],
                    0.8,
                ),
            );
        }
    }

    // Commands: build, test and format commands that exited 0.
    for c in calls
        .iter()
        .filter(|c| c.ok && matches!(c.tool.as_str(), "bash" | "test") && c.exit == Some(0))
    {
        let verified = c.shape.iter().any(|s| {
            matches!(
                s,
                ShapeClass::Build | ShapeClass::Test | ShapeClass::Formatter
            )
        });
        let command = c.input.get("command").and_then(Value::as_str).unwrap_or("");
        if verified && !command.is_empty() {
            push_unique(
                &mut out,
                fact(
                    FactKind::Command,
                    format!("{command} (verified)"),
                    vec![],
                    1.0,
                ),
            );
        }
    }

    // Gotchas: an error the model then worked around (a later successful
    // call of the same tool on the same path).
    for (i, c) in calls.iter().enumerate() {
        let Some(err) = &c.error else { continue };
        // A refused `remember` is about the fact, not the journal's path.
        if c.tool == crate::remember_tool::REMEMBER_TOOL {
            continue;
        }
        for p in &c.paths {
            let fixed = calls[i + 1..]
                .iter()
                .any(|later| later.ok && later.tool == c.tool && later.paths.contains(p));
            if fixed {
                let path = rel(workspace, p);
                push_unique(
                    &mut out,
                    fact(
                        FactKind::Gotcha,
                        format!(
                            "{} on {path} failed first ({err}); a later {} succeeded",
                            c.tool, c.tool
                        ),
                        vec![path],
                        0.6,
                    ),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(tool: &str, ok: bool, path: &str) -> CallRecord {
        CallRecord {
            tool: tool.to_string(),
            input: json!({}),
            ok,
            error: (!ok).then(|| "NoMatch".to_string()),
            paths: vec![PathBuf::from("/ws").join(path)],
            files_touched: Vec::new(),
            exit: None,
            shape: Vec::new(),
        }
    }

    #[test]
    fn verified_commands_and_gotchas() {
        let mut test_run = call("bash", true, ".");
        test_run.input = json!({"command": "cargo test"});
        test_run.exit = Some(0);
        test_run.shape = vec![ShapeClass::Test];
        let mut failed_run = test_run.clone();
        failed_run.input = json!({"command": "cargo build"});
        failed_run.exit = Some(101);
        let calls = vec![
            call("edit", false, "src/a.rs"),
            call("edit", true, "src/a.rs"),
            test_run,
            failed_run,
        ];
        let facts = extract(2, Path::new("/ws"), &["Decided: use a map".into()], &calls);
        let kinds: Vec<FactKind> = facts.iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            [
                FactKind::Decision,
                FactKind::Location,
                FactKind::Command,
                FactKind::Gotcha
            ]
        );
        assert_eq!(facts[2].text, "cargo test (verified)");
        assert_eq!(facts[3].files, ["src/a.rs"]);
        assert!(facts.iter().all(|f| f.source == "turn 2"));
    }

    #[test]
    fn nothing_to_learn_is_no_facts() {
        let facts = extract(
            1,
            Path::new("/ws"),
            &["Just looking.".into()],
            &[call("read", true, "a")],
        );
        assert!(facts.is_empty());
    }

    #[test]
    fn secrets_drop_the_fact_and_long_text_is_capped() {
        let mut leaky = call("bash", true, ".");
        leaky.input = json!({"command": "API=ghp_FAKEfakeFAKEfakeFAKEfake1234 cargo test"});
        leaky.exit = Some(0);
        leaky.shape = vec![ShapeClass::Test];
        let long = format!("Decision: {}", "word ".repeat(80));
        let facts = extract(
            1,
            Path::new("/ws"),
            &[
                "Decision: store the token sk-ant-api03-FAKEfakeFAKEfake123 in env".into(),
                long,
            ],
            &[leaky],
        );
        assert_eq!(facts.len(), 1, "{facts:?}");
        assert!(facts[0].text.ends_with('…'));
        assert!(facts[0].text.chars().count() <= FACT_MAX_CHARS + 1);
        assert!(!facts[0].text.contains("wor…"));
    }

    #[test]
    fn a_gotcha_names_the_error_kind_and_path_only() {
        let facts = extract(
            1,
            Path::new("/ws"),
            &[],
            &[call("edit", false, "a.rs"), call("edit", true, "a.rs")],
        );
        let g = facts.iter().find(|f| f.kind == FactKind::Gotcha).unwrap();
        assert_eq!(
            g.text,
            "edit on a.rs failed first (NoMatch); a later edit succeeded"
        );
    }
}
