//! A tool call whose arguments do not fit the tool: what was wrong, in
//! plain words, for the model and the transcript. Derived from the
//! tool's schema and the argument NAMES only; a value is never quoted
//! (it may hold a secret).

use govrun_provider::ToolSpec;
use serde_json::Value;

/// What every such message starts with.
pub const NOT_ACCEPTED: &str = "arguments not accepted";
/// The most characters of the message.
pub const MAX: usize = 300;

/// The schema's word for a property's type.
fn kind_words(prop: &Value) -> &'static str {
    match prop.get("type").and_then(Value::as_str) {
        Some("string") => "text",
        Some("integer") => "whole number",
        Some("number") => "number",
        Some("boolean") => "true or false",
        Some("object") => "object",
        Some("array") => {
            match prop
                .get("items")
                .and_then(|i| i.get("type"))
                .and_then(Value::as_str)
            {
                Some("string") => "list of text",
                Some("integer") => "list of whole numbers",
                Some("object") => "list of objects",
                _ => "list",
            }
        }
        _ => "value",
    }
}

fn fits(kind: Option<&str>, v: &Value, prop: &Value) -> bool {
    match kind {
        Some("string") => v.is_string(),
        Some("integer") => v.is_i64() || v.is_u64(),
        Some("number") => v.is_number(),
        Some("boolean") => v.is_boolean(),
        Some("object") => v.is_object(),
        Some("array") => v.as_array().is_some_and(|a| {
            let item = prop.get("items");
            let ik = item.and_then(|i| i.get("type")).and_then(Value::as_str);
            a.iter()
                .all(|x| ik.is_none() || fits(ik, x, item.unwrap_or(&Value::Null)))
        }),
        _ => true,
    }
}

fn props(spec: &ToolSpec) -> Vec<(&String, &Value)> {
    spec.input_schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|m| m.iter().collect())
        .unwrap_or_default()
}

fn required(spec: &ToolSpec) -> Vec<&str> {
    spec.input_schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The first problem the arguments have against the schema, or `None`
/// when the schema finds none (the tool's own check refused them).
pub fn problem(spec: &ToolSpec, input: &Value) -> Option<String> {
    let Some(obj) = input.as_object() else {
        return Some("the arguments must be an object".to_string());
    };
    for r in required(spec) {
        if !obj.contains_key(r) {
            return Some(format!("missing field \"{}\"", clip_name(r)));
        }
    }
    let props = props(spec);
    let closed = spec.input_schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (k, v) in obj {
        match props.iter().find(|(n, _)| *n == k) {
            None if closed => return Some(format!("unknown field \"{}\"", clip_name(k))),
            None => {}
            Some((_, p)) => {
                let kind = p.get("type").and_then(Value::as_str);
                if !fits(kind, v, p) {
                    return Some(format!(
                        "\"{}\" must be {}",
                        clip_name(k),
                        with_article(kind_words(p))
                    ));
                }
            }
        }
    }
    None
}

/// A name as the model sent it, cut (a name is no value, but may be long).
fn clip_name(n: &str) -> String {
    n.chars().filter(|c| !c.is_control()).take(40).collect()
}

fn with_article(w: &str) -> String {
    match w {
        "list of text"
        | "list of whole numbers"
        | "list of objects"
        | "list"
        | "whole number"
        | "number"
        | "object"
        | "value" => format!("a {w}"),
        _ => w.to_string(),
    }
}

/// The expected shape in one line: `{"evidence": text, "files"?: list of text}`.
pub fn shape(spec: &ToolSpec) -> String {
    let req = required(spec);
    let mut all = props(spec);
    // The required fields first.
    all.sort_by_key(|(n, _)| !req.contains(&n.as_str()));
    let parts: Vec<String> = all
        .into_iter()
        .map(|(n, p)| {
            let opt = if req.contains(&n.as_str()) { "" } else { "?" };
            format!("\"{n}\"{opt}: {}", kind_words(p))
        })
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// Tool messages known to hold no value (compile-time constants the
/// tools refuse with): only these reach the row and the audit as said.
pub const VALUE_FREE: &[&str] = &[
    crate::goal_tool::EMPTY_EVIDENCE,
    crate::wait_tool::TOO_MANY,
    crate::wait_tool::GOAL_WAITS_SPENT,
    crate::wait_tool::MCP_WAITS_SPENT,
    crate::wait_tool::SECONDS_RANGE,
    crate::wait_tool::REASON_EMPTY,
    "question is empty",
    "text is empty",
];

fn cap(s: &str) -> String {
    if s.chars().count() <= MAX {
        return s.to_string();
    }
    let mut out: String = s.chars().take(MAX - 1).collect();
    out.push('…');
    out
}

/// The row's and the audit's words: built from field NAMES and the
/// schema, or a message the tool marked value-free ([`VALUE_FREE`]),
/// else the bare phrase. Never a value.
pub fn row(spec: Option<&ToolSpec>, input: &Value, tool_said: &str) -> String {
    if let Some(p) = spec.and_then(|s| problem(s, input)) {
        return format!("{NOT_ACCEPTED}: {p}");
    }
    let said = tool_said.trim();
    let said = said.strip_prefix("bad input: ").unwrap_or(said);
    match VALUE_FREE.iter().find(|c| **c == said) {
        Some(c) => format!("{NOT_ACCEPTED}: {c}"),
        None => NOT_ACCEPTED.to_string(),
    }
}

/// What the model reads: the tool's own message, redacted, then the
/// shape the tool takes.
pub fn model_text(spec: Option<&ToolSpec>, tool_said: &str) -> String {
    let said = govrun_core::secrets::redact(tool_said.trim()).0;
    let mut m = format!("bad input: {said}");
    if let Some(s) = spec {
        m.push_str(&format!(" · expected {}", shape(s)));
    }
    cap(&m)
}

/// The tool's message inside [`model_text`]'s text (`error: bad input:
/// <said> · expected …`), redacted as sent.
pub fn said_in(text: &str) -> Option<&str> {
    let t = text.strip_prefix("error: ")?.strip_prefix("bad input: ")?;
    Some(t.split(" · expected ").next().unwrap_or(t))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> ToolSpec {
        ToolSpec {
            name: "goal_done".into(),
            description: String::new(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "evidence": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "seconds": { "type": "integer" },
                    "deep": { "type": "boolean" }
                },
                "required": ["evidence"],
                "additionalProperties": false
            }),
            cache: true,
        }
    }

    #[test]
    fn the_problem_names_the_field_never_the_value() {
        let s = spec();
        assert_eq!(
            problem(&s, &json!({})).as_deref(),
            Some("missing field \"evidence\"")
        );
        assert_eq!(
            problem(&s, &json!({"evidence": "x", "reason": "sk-live-SECRET"})).as_deref(),
            Some("unknown field \"reason\"")
        );
        assert_eq!(
            problem(&s, &json!({"evidence": "x", "files": "sk-live-SECRET"})).as_deref(),
            Some("\"files\" must be a list of text")
        );
        assert_eq!(
            problem(&s, &json!({"evidence": 7})).as_deref(),
            Some("\"evidence\" must be text")
        );
        assert_eq!(
            problem(&s, &json!({"evidence": "x", "seconds": 1.5})).as_deref(),
            Some("\"seconds\" must be a whole number")
        );
        assert_eq!(
            problem(&s, &json!({"evidence": "x", "deep": "yes"})).as_deref(),
            Some("\"deep\" must be true or false")
        );
        assert_eq!(
            problem(&s, &json!("sk")).as_deref(),
            Some("the arguments must be an object")
        );
        assert_eq!(problem(&s, &json!({"evidence": "x"})), None);
        assert_eq!(
            shape(&s),
            "{\"evidence\": text, \"deep\"?: true or false, \"files\"?: list of text, \"seconds\"?: whole number}"
        );
    }

    #[test]
    fn the_row_is_value_free_and_the_model_gets_the_tools_own_words() {
        let s = spec();
        let ok = json!({"evidence": "x"});
        // A tool message that quotes the value: the bare phrase on the row.
        for said in [
            "bad glob: error parsing glob 'sk-live-X[': unclosed character class",
            "unknown action sk-live-Y · start, read, stop or list",
            "not found: /srv/sk-live-Z/a.rs",
        ] {
            assert_eq!(row(Some(&s), &ok, said), NOT_ACCEPTED, "{said}");
        }
        // A value-free constant: said on the row.
        assert_eq!(
            row(Some(&s), &ok, crate::goal_tool::EMPTY_EVIDENCE),
            format!("{NOT_ACCEPTED}: {}", crate::goal_tool::EMPTY_EVIDENCE)
        );
        assert_eq!(
            row(
                Some(&s),
                &json!({"evidence": "x", "files": "sk-live-Q"}),
                "anything"
            ),
            "arguments not accepted: \"files\" must be a list of text"
        );
        // The model: the tool's guidance, then the shape.
        let m = model_text(Some(&s), "kind \"bogus\": use choice, yes_no or score");
        assert!(m.contains("use choice, yes_no or score"), "{m}");
        assert!(m.contains(" · expected {\"evidence\": text"), "{m}");
        assert_eq!(
            said_in(&format!("error: {m}")),
            Some("kind \"bogus\": use choice, yes_no or score")
        );
        assert!(model_text(None, &"word ".repeat(200)).chars().count() <= MAX);
    }
}
