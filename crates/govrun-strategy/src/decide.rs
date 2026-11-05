//! `decide`: one tool call in, one decision out. Pure and deterministic.

use std::path::Path;

use govrun_core::tokens_text;
use serde_json::{Value, json};

use crate::paths::{normalise, same_path};

use crate::types::{
    Decision, Encoding, LineRange, Mode, ReadRecord, Reason, Residence, Shape, Situation, Strategy,
    ToolCallView,
};

/// The tools the harness ships; a call to anything else always passes.
pub const KNOWN_TOOLS: [&str; 11] = [
    "read",
    "edit",
    "write",
    "glob",
    "grep",
    "bash",
    "fetch",
    "todo",
    "agent",
    "agent_wait",
    "agent_stop",
];

/// The calls that count toward an exploration burst, and the child's tools.
pub const READ_ONLY_TOOLS: [&str; 3] = ["read", "glob", "grep"];

/// Rewrite target for rule 1. Not a tool the model sees: the agent (Part 2)
/// maps it onto its outline path for the same file.
pub const OUTLINE_TOOL: &str = "outline";
/// Rewrite target for rule 3. Not a tool the model sees: the agent (Part 2)
/// maps it onto the sensor path, running `command` in `cwd` with `timeout_s`.
pub const SENSOR_TOOL: &str = "sense";

/// The keys a model passes to keep a call exactly as asked: `whole` (rules 1
/// and 2), `raw` (rules 3 and 4), `keep` (rule 5). Any of them defeats every
/// rule for that one call.
pub const OVERRIDE_KEYS: [&str; 3] = ["whole", "raw", "keep"];

pub(crate) const READ_HINT: &str = "read again with a range for the part you need";
const ISOLATE_SUMMARY_TOKENS: u64 = 3_000;
const SENSOR_TOKENS: u64 = 500;
const SPILL_PREVIEW_TOKENS: u64 = 1_000;
const TASK_TEXT_MAX: usize = 2_000;
const LINE_SUBJECT_MAX: usize = 48;

/// A rough token count for text: four bytes a token, rounded up.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

/// Detects and strips the override keys from a call's input. True when any
/// of them was `true`. The agent calls this before building the
/// [`Situation`], so no tool (grep rejects unknown fields) ever sees them.
pub fn take_override(input: &mut Value) -> bool {
    let Some(map) = input.as_object_mut() else {
        return false;
    };
    let mut set = false;
    for key in OVERRIDE_KEYS {
        if let Some(v) = map.remove(key) {
            set |= v.as_bool().unwrap_or(false);
        }
    }
    set
}

/// True when the input still carries an override key.
pub fn has_override_keys(input: &Value) -> bool {
    input
        .as_object()
        .is_some_and(|m| OVERRIDE_KEYS.iter().any(|k| m.contains_key(*k)))
}

pub fn is_known_tool(tool: &str) -> bool {
    KNOWN_TOOLS.contains(&tool)
}

pub fn is_read_only(tool: &str) -> bool {
    READ_ONLY_TOOLS.contains(&tool)
}

/// Decide what to do with one tool call. First matching rule wins. The
/// override (flag, or keys the agent forgot to strip) passes the call.
///
/// A grep/glob `RunThenShape` carries a provisional line (`cap → cap rows`):
/// the agent must always call [`finish_search_line`] with the real row count
/// once the search has run, before the line reaches the transcript or log.
pub fn decide(s: &Situation) -> Decision {
    let p = s.policy;
    if p.mode == Mode::Off
        || !is_known_tool(&s.call.tool)
        || s.override_flag
        || has_override_keys(&s.call.input)
    {
        return Decision::Pass;
    }
    let rules: [fn(&Situation) -> Option<Decision>; 5] = [
        outline_first,
        no_reread,
        compress_bash,
        isolate_burst,
        compress_search,
    ];
    for rule in rules {
        if let Some(d) = rule(s) {
            if !p.allows(strategy_of(&d)) {
                continue;
            }
            return if p.mode == Mode::Advise {
                to_advice(d)
            } else {
                d
            };
        }
    }
    Decision::Pass
}

fn strategy_of(d: &Decision) -> Strategy {
    d.reason().map(|r| r.strategy).unwrap_or(Strategy::Select)
}

/// Advise mode: the call runs as asked; the model is told what would help.
fn to_advice(d: Decision) -> Decision {
    match d {
        Decision::Rewrite { why, .. }
        | Decision::ServeStub { why, .. }
        | Decision::Isolate { why, .. } => {
            let note = match &why.hint {
                Some(h) => format!("{} · {h}", why.line),
                None => why.line.clone(),
            };
            Decision::Advise {
                note,
                why: Reason {
                    saved_estimate: 0,
                    ..why
                },
            }
        }
        other => other,
    }
}

fn reason(strategy: Strategy, what: &str, before: &str, after: &str, saved: u64) -> Reason {
    Reason {
        strategy,
        line: format!("{} · {what} ({before} → {after})", strategy.as_str()),
        saved_estimate: saved,
        hint: None,
    }
}

fn str_field<'v>(input: &'v Value, key: &str) -> Option<&'v str> {
    input.get(key).and_then(Value::as_str)
}

fn u32_field(input: &Value, key: &str) -> Option<u32> {
    input
        .get(key)
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// The requested range of a `read`: `Some(None)` for the whole file, `None`
/// for a range that ends before it starts (the tool reports that itself).
fn read_range(input: &Value) -> Option<Option<LineRange>> {
    let start = u32_field(input, "start");
    let end = u32_field(input, "end");
    if start.is_none() && end.is_none() {
        return Some(None);
    }
    LineRange::new(start.unwrap_or(1), end).map(Some)
}

fn range_text(r: Option<LineRange>) -> String {
    match r {
        None => String::new(),
        Some(LineRange { start, end: None }) => format!(" {start}-"),
        Some(LineRange {
            start,
            end: Some(e),
        }) => format!(" {start}-{e}"),
    }
}

/// Shortens a subject for a transcript line, on a character boundary.
fn short(text: &str) -> String {
    let one_line = text.split('\n').next().unwrap_or("");
    if one_line.chars().count() <= LINE_SUBJECT_MAX && one_line.len() == text.len() {
        return one_line.to_string();
    }
    let cut: String = one_line.chars().take(LINE_SUBJECT_MAX - 1).collect();
    format!("{cut}…")
}

fn clip_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// Rule 1, select, outline first. Honours `whole: true`.
fn outline_first(s: &Situation) -> Option<Decision> {
    let call = s.call;
    if call.tool != "read" {
        return None;
    }
    let path = str_field(&call.input, "path")?;
    if read_range(&call.input)?.is_some() {
        return None;
    }
    let size = call.size_tokens?;
    if size <= s.policy.outline_over_tokens {
        return None;
    }
    let pb = Path::new(path);
    let recorded = s.precedent.and_then(|pv| {
        pv.unchanged
            .iter()
            .any(|u| same_path(s.workspace, u, pb))
            .then(|| {
                pv.outlines
                    .iter()
                    .find(|(p, _)| same_path(s.workspace, p, pb))
            })
            .flatten()
    });
    if let Some((_, outline)) = recorded {
        let text = format!("{outline}\n{READ_HINT}");
        let after = estimate_tokens(&text);
        let mut why = reason(
            Strategy::Select,
            &format!("outline from precedent for {}", short(path)),
            &tokens_text(size),
            &tokens_text(after),
            size.saturating_sub(after),
        );
        why.hint = Some(READ_HINT.to_string());
        return Some(Decision::ServeStub { text, why });
    }
    let after = (size / 16).clamp(200, 2_000);
    let mut why = reason(
        Strategy::Select,
        &format!("outline-first for {}", short(path)),
        &tokens_text(size),
        &tokens_text(after),
        size.saturating_sub(after),
    );
    why.hint = Some(READ_HINT.to_string());
    Some(Decision::Rewrite {
        call: ToolCallView {
            id: call.id.clone(),
            tool: OUTLINE_TOOL.to_string(),
            input: json!({ "path": path }),
            size_tokens: Some(size),
            command_match: None,
            stamp: call.stamp,
        },
        why,
    })
}

/// The first and last line a record or request spans, when known.
fn span(range: Option<LineRange>, lines: Option<u32>) -> (u32, Option<u32>) {
    match range {
        None => (1, lines),
        Some(r) => (r.start, r.end.or(lines)),
    }
}

/// Tokens of `want` inside `rec`, pro rata by lines when `rec` is wider.
fn requested_tokens(rec: &ReadRecord, want: Option<LineRange>) -> u64 {
    let (rs, re) = span(rec.range, rec.lines);
    let Some(re) = re else {
        return rec.tokens;
    };
    let (ws, we) = span(want, Some(re));
    let we = we.unwrap_or(re).min(re);
    let have = u64::from(re.saturating_sub(rs)) + 1;
    let got = u64::from(we.saturating_sub(ws.max(rs))) + 1;
    let got = got.min(have);
    (u128::from(rec.tokens) * u128::from(got) / u128::from(have)) as u64
}

/// The most recent read that still reflects the file and covers `want`.
fn covering_read<'r>(
    s: &Situation<'r>,
    path: &Path,
    want: Option<LineRange>,
) -> Option<&'r ReadRecord> {
    let target = normalise(s.workspace, path)?;
    // Stamped then, unstamped now: the file is gone or moved, never fresh.
    // Unstamped then: `edited_since` alone decides.
    let fresh_stamp = |r: &ReadRecord| match (r.stamp, s.call.stamp) {
        (Some(a), Some(b)) => a == b,
        (Some(_), None) => false,
        (None, _) => true,
    };
    s.session
        .reads
        .iter()
        .filter(|r| !r.edited_since && fresh_stamp(r))
        .filter(|r| normalise(s.workspace, &r.path).as_deref() == Some(target.as_path()))
        .filter(|r| match (r.range, want) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(have), Some(w)) => have.covers(&w),
        })
        .max_by_key(|r| r.turn)
}

/// Rule 2, select, no re-read. Honours `whole: true`.
fn no_reread(s: &Situation) -> Option<Decision> {
    let call = s.call;
    if call.tool != "read" || !s.policy.reread_stub {
        return None;
    }
    let path = str_field(&call.input, "path")?;
    let want = read_range(&call.input)?;
    let rec = covering_read(s, Path::new(path), want)?;
    let before = requested_tokens(rec, want);
    let subject = format!("{}{}", short(path), range_text(want));
    match &rec.residence {
        Residence::Live => {
            let text = format!(
                "already in context (turn {}) · pass whole: true to read again",
                rec.turn
            );
            let after = estimate_tokens(&text);
            let why = reason(
                Strategy::Select,
                &format!("no re-read of {subject}"),
                &tokens_text(before),
                &tokens_text(after),
                before.saturating_sub(after),
            );
            Some(Decision::ServeStub { text, why })
        }
        Residence::Spilled {
            path: spill,
            range,
            tokens,
        } => {
            // The agent's fence still checks the spill path when this runs.
            let mut input = json!({ "path": spill.to_string_lossy() });
            if let Some(r) = range {
                input["start"] = json!(r.start);
                if let Some(e) = r.end {
                    input["end"] = json!(e);
                }
            }
            let why = reason(
                Strategy::Select,
                &format!("re-read {subject} from its spill"),
                &tokens_text(before),
                &tokens_text(*tokens),
                before.saturating_sub(*tokens),
            );
            Some(Decision::Rewrite {
                call: ToolCallView {
                    id: call.id.clone(),
                    tool: "read".to_string(),
                    input,
                    size_tokens: Some(*tokens),
                    command_match: None,
                    stamp: None,
                },
                why,
            })
        }
        Residence::Dropped => None,
    }
}

/// A bash `cwd` in comparable form: `None` and the root are the same place.
fn cwd_key(s: &Situation, cwd: Option<&str>) -> Option<std::path::PathBuf> {
    normalise(s.workspace, Path::new(cwd.unwrap_or(".")))
}

/// Rule 3, compress, bash. Honours `raw: true`.
fn compress_bash(s: &Situation) -> Option<Decision> {
    let call = s.call;
    if call.tool != "bash" {
        return None;
    }
    let cmd = str_field(&call.input, "command")?;
    let cwd = str_field(&call.input, "cwd");
    let here = cwd_key(s, cwd);
    let last = s
        .session
        .bash_runs
        .iter()
        .rev()
        .find(|b| b.cmd == cmd && here.is_some() && cwd_key(s, b.cwd.as_deref()) == here);
    if let Some(entry) = &call.command_match {
        let before = last.map_or(s.policy.spill_over_tokens, |b| b.tokens);
        let after = before.min(SENSOR_TOKENS);
        let why = reason(
            Strategy::Compress,
            &format!("parsed output for {} via {}", short(cmd), short(entry)),
            &tokens_text(before),
            &tokens_text(after),
            before - after,
        );
        let mut input = json!({ "command": cmd, "entry": entry });
        for key in ["cwd", "timeout_s"] {
            if let Some(v) = call.input.get(key) {
                input[key] = v.clone();
            }
        }
        return Some(Decision::Rewrite {
            call: ToolCallView {
                id: call.id.clone(),
                tool: SENSOR_TOOL.to_string(),
                input,
                size_tokens: None,
                command_match: Some(entry.clone()),
                stamp: None,
            },
            why,
        });
    }
    let last = last.filter(|b| b.tokens > s.policy.spill_over_tokens)?;
    let after = last.tokens.min(SPILL_PREVIEW_TOKENS);
    let why = reason(
        Strategy::Compress,
        &format!("spill output of {}", short(cmd)),
        &tokens_text(last.tokens),
        &tokens_text(after),
        last.tokens - after,
    );
    Some(Decision::RunThenShape {
        shapes: vec![Shape::Spill],
        why,
    })
}

/// Rule 5, isolate, exploration burst. Honours `keep: true` on the call that
/// would start the child. Checked before rule 4 so a burst of searches can
/// still move to a child; see the crate docs.
fn isolate_burst(s: &Situation) -> Option<Decision> {
    let (ss, p) = (s.session, s.policy);
    if !is_read_only(&s.call.tool) || !ss.agent_tool || !ss.depth_allows || ss.isolated_this_turn {
        return None;
    }
    // `read_only_streak` counts the calls before this one, so with the
    // default 6 the rule fires on the 7th read-only call; tokens must exceed
    // `isolate_after_tokens`.
    let burst = ss.read_only_streak >= p.isolate_after_calls
        || ss.read_only_streak_tokens > p.isolate_after_tokens;
    if !burst {
        return None;
    }
    let mut task = clip_chars(ss.last_model_text.trim(), TASK_TEXT_MAX).to_string();
    if !ss.streak_calls.is_empty() {
        task.push_str("\n\nCalls so far:\n");
        for c in &ss.streak_calls {
            task.push_str("- ");
            task.push_str(c);
            task.push('\n');
        }
    }
    task.push_str(&format!(
        "\nNext: {} {}\nReport what you found, briefly.",
        s.call.tool,
        short(&s.call.input.to_string())
    ));
    let before = ss.read_only_streak_tokens;
    let after = before.min(ISOLATE_SUMMARY_TOKENS);
    let why = reason(
        Strategy::Isolate,
        &format!(
            "{} read-only calls moved to a child agent",
            ss.read_only_streak
        ),
        &tokens_text(before),
        &tokens_text(after),
        before - after,
    );
    Some(Decision::Isolate {
        task: task.trim_start().to_string(),
        tools: READ_ONLY_TOOLS.iter().map(|t| t.to_string()).collect(),
        why,
    })
}

/// The rule 4 line for a result of `rows` rows under `cap`.
pub fn search_line(tool: &str, rows: usize, cap: usize) -> String {
    format!(
        "compress · {tool} results capped and TOON-encoded ({rows} → {} rows)",
        rows.min(cap)
    )
}

/// After the search ran: rewrite a rule 4 reason with the real row count.
pub fn finish_search_line(why: &mut Reason, tool: &str, rows: usize, cap: usize) {
    why.line = search_line(tool, rows, cap);
}

/// Rule 4, compress, grep and glob. Honours `raw: true`. The row count is
/// only known after the run: the line starts at the cap on both sides and
/// the agent calls [`finish_search_line`] once the result is in.
fn compress_search(s: &Situation) -> Option<Decision> {
    let tool = s.call.tool.as_str();
    if tool != "grep" && tool != "glob" {
        return None;
    }
    let cap = s.policy.grep_cap;
    let why = Reason {
        strategy: Strategy::Compress,
        line: search_line(tool, cap, cap),
        saved_estimate: 0,
        hint: None,
    };
    Some(Decision::RunThenShape {
        shapes: vec![Shape::Cap(cap), Shape::Encode(Encoding::Toon)],
        why,
    })
}
