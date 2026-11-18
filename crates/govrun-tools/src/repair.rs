//! One strict repair for a tool call that did not parse: small local
//! models often send arguments as broken JSON text, write the call as text
//! (bare, in a fenced block, or in a `<tool_call>` tag), or send a number
//! as a string. The repair extracts the JSON object, converts only a type
//! with one obvious reading, and keeps the result only when it validates
//! against the tool's schema. It never adds an argument the model did not
//! give: a missing required argument fails the repair.

use serde_json::{Map, Value};

/// Longest call text the repair looks at, in bytes; longer text gets the
/// corrective result.
pub const MAX_REPAIR_BYTES: usize = 64 * 1024;
/// Most `{` positions tried as the start of the object.
pub const MAX_REPAIR_STARTS: usize = 8;

/// What the repair made of one call's input.
#[derive(Debug, Clone, PartialEq)]
pub enum Repair {
    /// The input was already an object; it runs unchanged (the tool's own
    /// parsing judges it, as before).
    Clean,
    /// The input was repaired into this object, which validates against
    /// the schema.
    Repaired(Value),
    /// No strict repair exists: the short schema error for the model. It
    /// never quotes the rejected input.
    Failed(String),
}

/// Checks `input` against `schema` and repairs it when it is text or has
/// a type with one obvious fix.
pub fn repair_input(schema: &Value, input: &Value) -> Repair {
    match input {
        Value::Object(_) => match validate(schema, input) {
            Ok(()) => Repair::Clean,
            Err(_) => match coerce(schema, input) {
                Some(fixed) if validate(schema, &fixed).is_ok() => Repair::Repaired(fixed),
                // Not a type slip: the tool answers it as it always has.
                _ => Repair::Clean,
            },
        },
        Value::String(text) if text.len() > MAX_REPAIR_BYTES => {
            Repair::Failed("the arguments are too long to repair".to_string())
        }
        Value::String(text) => {
            let Some(obj) = extract_object(text) else {
                return Repair::Failed("the arguments are not a JSON object".to_string());
            };
            let fixed = coerce(schema, &obj).unwrap_or(obj);
            match validate(schema, &fixed) {
                Ok(()) => Repair::Repaired(fixed),
                Err(e) => Repair::Failed(e),
            }
        }
        Value::Null => Repair::Clean,
        _ => Repair::Failed("the arguments are not a JSON object".to_string()),
    }
}

/// A call written as text: the whole reply (trimmed, at most one fenced
/// block or `<tool_call>` tag around it) is one JSON object naming a tool
/// in `tools` with its arguments under `arguments`, `parameters` or
/// `input`. Returns the tool name and the arguments.
pub fn text_call(text: &str, tools: &[&str]) -> Option<(String, Value)> {
    if text.len() > MAX_REPAIR_BYTES {
        return None;
    }
    let inner = unwrap_text(text.trim())?;
    let v: Value = serde_json::from_str(inner).ok()?;
    let obj = v.as_object()?;
    let name = obj.get("name").and_then(Value::as_str)?;
    if !tools.contains(&name) {
        return None;
    }
    let args = ["arguments", "parameters", "input"]
        .iter()
        .find_map(|k| obj.get(*k))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    // Arguments sent as a JSON string inside the object.
    let args = match args {
        Value::String(s) => serde_json::from_str::<Value>(&s).ok()?,
        a => a,
    };
    args.is_object().then(|| (name.to_string(), args))
}

/// The text inside one fenced block or `<tool_call>` tag, or the text
/// itself when it is a bare object.
fn unwrap_text(t: &str) -> Option<&str> {
    if let Some(rest) = t.strip_prefix("<tool_call>") {
        return Some(rest.strip_suffix("</tool_call>")?.trim());
    }
    if let Some(rest) = t.strip_prefix("```") {
        let body = rest.strip_suffix("```")?;
        // The info string (`json`) runs to the first newline.
        let (_, body) = body.split_once('\n')?;
        if body.contains("```") {
            return None;
        }
        return Some(body.trim());
    }
    (t.starts_with('{') && t.ends_with('}')).then_some(t)
}

/// The first balanced JSON object in `text` that parses: a fenced block,
/// a tag or prose around it is dropped; a trailing comma before a closing
/// brace or bracket is the only syntax fix tried. Bounded: text over
/// [`MAX_REPAIR_BYTES`] is refused and at most [`MAX_REPAIR_STARTS`]
/// opening braces are tried, each in one linear scan.
pub fn extract_object(text: &str) -> Option<Value> {
    if text.len() > MAX_REPAIR_BYTES {
        return None;
    }
    let bytes = text.as_bytes();
    let mut start = 0;
    for _ in 0..MAX_REPAIR_STARTS {
        let open = start + bytes[start..].iter().position(|&b| b == b'{')?;
        if let Some(close) = balanced_end(bytes, open) {
            // `{` and `}` are ASCII, so both ends are char boundaries.
            let slice = &text[open..=close];
            if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(slice) {
                return Some(v);
            }
            if let Ok(v @ Value::Object(_)) =
                serde_json::from_str::<Value>(&drop_trailing_commas(slice))
            {
                return Some(v);
            }
        }
        start = open + 1;
    }
    None
}

/// The index of the brace that closes the one at `open`, honouring
/// strings and escapes.
fn balanced_end(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (i, &c) in b.iter().enumerate().skip(open) {
        if in_str {
            match c {
                _ if esc => esc = false,
                b'\\' => esc = true,
                b'"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `{"a": 1,}` to `{"a": 1}`: commas directly before `}` or `]`, outside
/// strings. Works on bytes: only ASCII commas are removed, so the result
/// stays valid UTF-8.
fn drop_trailing_commas(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut in_str = false;
    let mut esc = false;
    for (i, &c) in b.iter().enumerate() {
        if in_str {
            match c {
                _ if esc => esc = false,
                b'\\' => esc = true,
                b'"' => in_str = false,
                _ => {}
            }
            out.push(c);
            continue;
        }
        if c == b'"' {
            in_str = true;
        }
        if c == b','
            && b[i + 1..]
                .iter()
                .find(|x| !x.is_ascii_whitespace())
                .is_some_and(|x| *x == b'}' || *x == b']')
        {
            continue;
        }
        out.push(c);
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn type_of(schema: &Value) -> Option<&str> {
    schema.get("type").and_then(Value::as_str)
}

/// `input` with each top-level argument whose type has one obvious fix
/// converted: `"42"` for an integer, `"1.5"` for a number, `"true"` or
/// `"false"` for a boolean, a number for a string. `None` when nothing
/// changed. Never adds or removes a key.
fn coerce(schema: &Value, input: &Value) -> Option<Value> {
    let props = schema.get("properties")?.as_object()?;
    let mut obj = input.as_object()?.clone();
    let mut changed = false;
    for (k, v) in obj.iter_mut() {
        let Some(want) = props.get(k).and_then(type_of) else {
            continue;
        };
        let fixed = match (want, &*v) {
            ("integer", Value::String(s)) => s.trim().parse::<i64>().ok().map(Value::from),
            ("number", Value::String(s)) => s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .and_then(|f| serde_json::Number::from_f64(f).map(Value::Number)),
            ("boolean", Value::String(s)) => match s.trim() {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                _ => None,
            },
            ("string", Value::Number(n)) => Some(Value::String(n.to_string())),
            _ => None,
        };
        if let Some(f) = fixed {
            *v = f;
            changed = true;
        }
    }
    changed.then_some(Value::Object(obj))
}

fn matches_type(want: &str, v: &Value) -> bool {
    match want {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        _ => true,
    }
}

/// The object's top level against the schema: required arguments, known
/// arguments when `additionalProperties` is false, each argument's type
/// and `enum`. The error names the argument and the schema, never the
/// value.
pub fn validate(schema: &Value, input: &Value) -> Result<(), String> {
    let Some(obj) = input.as_object() else {
        return Err("the arguments are not a JSON object".to_string());
    };
    let props = schema.get("properties").and_then(Value::as_object);
    if let Some(req) = schema.get("required").and_then(Value::as_array) {
        for r in req.iter().filter_map(Value::as_str) {
            if !obj.contains_key(r) {
                let ty = props
                    .and_then(|p| p.get(r))
                    .and_then(type_of)
                    .unwrap_or("value");
                return Err(format!("missing required argument `{r}` ({ty})"));
            }
        }
    }
    let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (k, v) in obj {
        match props.and_then(|p| p.get(k)) {
            Some(p) => {
                if let Some(want) = type_of(p)
                    && !matches_type(want, v)
                {
                    return Err(format!("argument `{k}` must be {want}"));
                }
                if let Some(allowed) = p.get("enum").and_then(Value::as_array)
                    && !allowed.contains(v)
                {
                    return Err(format!("argument `{k}` is not one of the allowed values"));
                }
            }
            None if closed => {
                let names: Vec<&str> = props
                    .map(|p| p.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                return Err(format!("unknown argument (allowed: {})", names.join(", ")));
            }
            None => {}
        }
    }
    Ok(())
}

/// The short corrective tool result for a call no strict repair could
/// save: the schema error and the arguments the tool takes. It never
/// quotes the rejected input.
pub fn corrective(tool: &str, schema: &Value, error: &str) -> String {
    let props = schema.get("properties").and_then(Value::as_object);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let args: Vec<String> = props
        .map(|p| {
            p.iter()
                .map(|(k, v)| {
                    let ty = type_of(v).unwrap_or("value");
                    let opt = if required.contains(&k.as_str()) {
                        ""
                    } else {
                        ", optional"
                    };
                    format!("{k} ({ty}{opt})")
                })
                .collect()
        })
        .unwrap_or_default();
    format!(
        "error: the {tool} call was not run: {error}. Call {tool} again with a JSON object of arguments: {}.",
        if args.is_empty() {
            "none".to_string()
        } else {
            args.join(", ")
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "start": {"type": "integer"},
                "end": {"type": "integer"},
            },
            "required": ["path"],
            "additionalProperties": false,
        })
    }

    #[test]
    fn a_clean_object_is_left_alone() {
        assert_eq!(
            repair_input(&schema(), &json!({"path": "a"})),
            Repair::Clean
        );
    }

    #[test]
    fn bad_json_text_is_repaired() {
        let r = repair_input(
            &schema(),
            &json!("```json\n{\"path\": \"src/a.rs\", \"start\": \"3\",}\n```"),
        );
        assert_eq!(r, Repair::Repaired(json!({"path": "src/a.rs", "start": 3})));
    }

    #[test]
    fn a_number_as_a_string_is_converted() {
        let r = repair_input(&schema(), &json!({"path": "a", "end": "12"}));
        assert_eq!(r, Repair::Repaired(json!({"path": "a", "end": 12})));
    }

    #[test]
    fn a_missing_required_argument_is_never_invented() {
        let r = repair_input(&schema(), &json!("{\"start\": 1}"));
        assert_eq!(
            r,
            Repair::Failed("missing required argument `path` (string)".to_string())
        );
    }

    #[test]
    fn text_that_is_not_an_object_fails() {
        let r = repair_input(&schema(), &json!("read the file please"));
        assert!(matches!(r, Repair::Failed(_)));
    }

    #[test]
    fn a_text_form_call_is_found() {
        let tools = ["read", "bash"];
        let t = "<tool_call>\n{\"name\": \"read\", \"arguments\": {\"path\": \"x\"}}\n</tool_call>";
        assert_eq!(
            text_call(t, &tools),
            Some(("read".to_string(), json!({"path": "x"})))
        );
        let t = "```json\n{\"name\": \"bash\", \"parameters\": {\"command\": \"ls\"}}\n```";
        assert_eq!(
            text_call(t, &tools),
            Some(("bash".to_string(), json!({"command": "ls"})))
        );
        // Prose around it, or an unknown tool, is not a call.
        assert_eq!(
            text_call("Try {\"name\": \"read\", \"arguments\": {}}", &tools),
            None
        );
        assert_eq!(
            text_call("{\"name\": \"rm\", \"arguments\": {}}", &tools),
            None
        );
    }

    #[test]
    fn the_corrective_text_names_the_schema_not_the_input() {
        let t = corrective("read", &schema(), "the arguments are not a JSON object");
        assert!(t.contains("path (string)"), "{t}");
        assert!(t.contains("start (integer, optional)"), "{t}");
    }

    #[test]
    fn hostile_braces_are_bounded() {
        let text = format!("{}{}", "{".repeat(100_000), "}".repeat(100_000));
        let t = std::time::Instant::now();
        assert_eq!(extract_object(&text), None);
        assert!(matches!(
            repair_input(&schema(), &Value::String(text.clone())),
            Repair::Failed(_)
        ));
        assert_eq!(text_call(&text, &["read"]), None);
        // A hang guard (debug build, loaded host): the work is bounded.
        assert!(
            t.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            t.elapsed()
        );
        // Under the size limit, many opening braces still stop quickly.
        let small = format!("{}{}", "{".repeat(30_000), "}".repeat(30_000));
        let t = std::time::Instant::now();
        assert_eq!(extract_object(&small), None);
        assert!(t.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn unicode_never_panics_or_mis_slices() {
        let text = "日本語 ✓ {\"path\": \"ü/ñ/日本.rs\", \"start\": \"2\",} 終わり 🎉";
        assert_eq!(
            repair_input(&schema(), &json!(text)),
            Repair::Repaired(json!({"path": "ü/ñ/日本.rs", "start": 2}))
        );
        let odd = "é{\"a\": \"}{ ✓ ,\"}, ü } ,] 🎉";
        let _ = extract_object(odd);
        let _ = drop_trailing_commas("{\"x\": \"日本,\",}");
        assert_eq!(
            drop_trailing_commas("{\"x\": \"日本,\" ,}"),
            "{\"x\": \"日本,\" }"
        );
    }
}
