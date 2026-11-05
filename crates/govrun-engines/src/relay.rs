//! The hook relay: turns a launched harness's hook calls into govrun events,
//! and, when the SecureVector app is connected, answers tool-permission
//! checks with its verdict. Standalone, it only records.

use std::path::Path;

use chrono::Utc;
use govrun_audit::LocalAudit;
use govrun_core::{EngineId, Event, EventKind, VerdictKind};
use serde::Deserialize;
use uuid::Uuid;

/// The fields govrun reads from a hook call's stdin JSON, in Claude Code's
/// shape. Codex's camelCase spellings are accepted too, and other engines'
/// event names are normalized by [`HookInput::parse_for`]. Everything else
/// is ignored.
#[derive(Debug, Clone)]
pub struct HookInput {
    pub hook_event_name: String,
    pub session_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    /// Kept unparsed: only its serialized length is used.
    pub tool_response: Option<Box<serde_json::value::RawValue>>,
    pub cwd: Option<String>,
}

/// Both spellings as separate fields, so a payload carrying both parses
/// (a serde alias would reject it as a duplicate field). The snake_case
/// value wins when both are present.
#[derive(Deserialize)]
struct RawHookInput {
    #[serde(default)]
    hook_event_name: Option<String>,
    #[serde(default, rename = "hookEventName")]
    hook_event_name_camel: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default, rename = "sessionId")]
    session_id_camel: Option<String>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default, rename = "toolName")]
    tool_name_camel: Option<String>,
    #[serde(default)]
    tool_input: Option<serde_json::Value>,
    #[serde(default, rename = "toolInput")]
    tool_input_camel: Option<serde_json::Value>,
    #[serde(default)]
    tool_response: Option<Box<serde_json::value::RawValue>>,
    #[serde(default, rename = "toolResponse")]
    tool_response_camel: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    cwd: Option<String>,
}

impl HookInput {
    /// Parses Claude Code hook stdin leniently; unknown fields are ignored.
    pub fn parse(raw: &str) -> Option<HookInput> {
        let r: RawHookInput = serde_json::from_str(raw).ok()?;
        Some(HookInput {
            hook_event_name: r.hook_event_name.or(r.hook_event_name_camel)?,
            session_id: r.session_id.or(r.session_id_camel),
            tool_name: r.tool_name.or(r.tool_name_camel),
            tool_input: r.tool_input.or(r.tool_input_camel),
            tool_response: r.tool_response.or(r.tool_response_camel),
            cwd: r.cwd,
        })
    }

    /// Parses one hook call from `engine` and normalizes its event name to
    /// the Claude Code vocabulary govrun works in. Gemini CLI's `BeforeTool`,
    /// `AfterTool` and `SessionEnd` become `PreToolUse`, `PostToolUse` and
    /// `Stop` (Gemini mapping follows its documentation; not yet exercised
    /// live).
    pub fn parse_for(engine: EngineId, raw: &str) -> Option<HookInput> {
        let mut input = HookInput::parse(raw)?;
        if engine == EngineId::Gemini {
            let mapped = match input.hook_event_name.as_str() {
                "BeforeTool" => Some("PreToolUse"),
                "AfterTool" => Some("PostToolUse"),
                "SessionEnd" => Some("Stop"),
                _ => None,
            };
            if let Some(m) = mapped {
                input.hook_event_name = m.to_string();
            }
        }
        Some(input)
    }
}

/// The reason given when an `ask` verdict meets an engine whose hooks
/// cannot ask the user; the call is refused instead.
pub const ASK_UNSUPPORTED_REASON: &str =
    "govrun: approval required (ask is not supported by this engine)";

/// The text to print back to `engine` for a tool-permission verdict, or
/// `None` to print nothing.
///
/// - claude-code and opencode (govrun's own module parses it): the
///   `hookSpecificOutput` permission decision, for every verdict.
/// - codex: an allow is implicit (nothing printed, since Codex rejects a
///   literal allow); an ask becomes a deny with [`ASK_UNSUPPORTED_REASON`].
/// - gemini: a flat `{"decision": "deny", "reason": ...}` for deny and for
///   ask (with [`ASK_UNSUPPORTED_REASON`]); nothing for allow.
pub fn decision_output(engine: EngineId, verdict: VerdictKind, reason: &str) -> Option<String> {
    let reason = format!("govrun: {reason}");
    let claude_shape = |decision: &str, reason: &str| {
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": decision,
                "permissionDecisionReason": reason,
            }
        })
        .to_string()
    };
    match (engine, verdict) {
        (EngineId::ClaudeCode | EngineId::OpenCode | EngineId::Native, v) => {
            Some(claude_shape(v.as_str(), &reason))
        }
        (EngineId::Codex, VerdictKind::Allow) | (EngineId::Gemini, VerdictKind::Allow) => None,
        (EngineId::Codex, VerdictKind::Deny) => Some(claude_shape("deny", &reason)),
        (EngineId::Codex, VerdictKind::Ask) => Some(claude_shape("deny", ASK_UNSUPPORTED_REASON)),
        (EngineId::Gemini, VerdictKind::Deny) => {
            Some(serde_json::json!({ "decision": "deny", "reason": reason }).to_string())
        }
        (EngineId::Gemini, VerdictKind::Ask) => Some(
            serde_json::json!({ "decision": "deny", "reason": ASK_UNSUPPORTED_REASON }).to_string(),
        ),
    }
}

/// A source of tool-permission verdicts, such as the SecureVector app.
pub trait VerdictSource {
    fn verdict(
        &self,
        tool: &str,
        tool_input: &serde_json::Value,
        session_id: &str,
    ) -> Option<(VerdictKind, Option<String>)>;

    /// The verdict, telling "no rule" apart from "could not ask" (the
    /// app's rules did not load). The default knows only the first two.
    fn verdict_outcome(
        &self,
        tool: &str,
        tool_input: &serde_json::Value,
        session_id: &str,
    ) -> govrun_core::VerdictOutcome {
        match self.verdict(tool, tool_input, session_id) {
            Some((v, r)) => govrun_core::VerdictOutcome::Decided(v, r),
            None => govrun_core::VerdictOutcome::NoRule,
        }
    }
}

/// The standalone verdict source: never has an opinion, so the harness's
/// own permission prompts apply.
pub struct NoVerdicts;

impl VerdictSource for NoVerdicts {
    fn verdict(
        &self,
        _tool: &str,
        _tool_input: &serde_json::Value,
        _session_id: &str,
    ) -> Option<(VerdictKind, Option<String>)> {
        None
    }
}

fn paths_from(input: &serde_json::Value) -> Vec<String> {
    let mut paths = Vec::new();
    for key in ["file_path", "path", "notebook_path"] {
        if let Some(p) = input.get(key).and_then(|v| v.as_str()) {
            paths.push(p.to_string());
        }
    }
    if let Some(list) = input.get("file_paths").and_then(|v| v.as_array()) {
        paths.extend(list.iter().filter_map(|v| v.as_str()).map(str::to_string));
    }
    paths
}

/// Maps one hook call to the govrun event it represents, if any.
///
/// A tool call is recorded twice: `PreToolUse` records `ToolCallStarted`
/// before the engine runs the tool (so a call cut off mid-run is still on
/// disk), and `PostToolUse` records the finished `ToolCall` with the size
/// of its response. A `PreToolUse` also produces a `Verdict` event when the
/// app returns a decision (see [`relay`]).
///
/// `Stop` maps to `None` for now: it fires at the end of every turn, and the
/// launcher records the single `TaskFinished` when the harness exits. A
/// turn-level event kind comes later.
pub fn to_event(_task_id: Uuid, input: &HookInput) -> Option<EventKind> {
    match input.hook_event_name.as_str() {
        "PreToolUse" => {
            let null = serde_json::Value::Null;
            let tool_input = input.tool_input.as_ref().unwrap_or(&null);
            let summary = tool_input
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| paths_from(tool_input).into_iter().next())
                .unwrap_or_default();
            Some(EventKind::ToolCallStarted {
                tool: input.tool_name.clone().unwrap_or_default(),
                summary,
                subject: String::new(),
            })
        }
        "PostToolUse" => {
            let null = serde_json::Value::Null;
            let tool_input = input.tool_input.as_ref().unwrap_or(&null);
            let bytes_returned = input
                .tool_response
                .as_ref()
                .map_or(0, |r| r.get().len() as u64);
            Some(EventKind::ToolCall {
                tool: input.tool_name.clone().unwrap_or_default(),
                command: tool_input
                    .get("command")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                paths: paths_from(tool_input),
                exit_code: None,
                bytes_returned,
                error: None,
            })
        }
        _ => None,
    }
}

fn record(audit: &LocalAudit, task_id: Uuid, kind: EventKind) {
    let _ = audit.append(&Event {
        prev: None,
        id: Uuid::new_v4(),
        task_id,
        at: Utc::now(),
        kind,
    });
}

/// Records the hook call into the local audit only and returns the JSON to
/// print back to the harness. Equivalent to [`relay`] with a sink that
/// appends each event to `audit`.
pub fn relay_to_audit(
    engine: EngineId,
    task_id: Uuid,
    input: &HookInput,
    audit: &LocalAudit,
    verdicts: &dyn VerdictSource,
    guard_present: bool,
) -> Option<String> {
    let mut sink = |kind: EventKind| record(audit, task_id, kind);
    relay(engine, task_id, input, &mut sink, verdicts, guard_present)
}

/// Passes the hook call's events to `sink` and returns the JSON to print
/// back to the harness, or `None` to let the harness apply its own defaults.
/// `input` must already be normalized (see [`HookInput::parse_for`]); the
/// printed form follows `engine` (see [`decision_output`]).
/// The sink stamps and stores the events: the launcher's observer when the
/// app is connected, or the local audit (see [`relay_to_audit`]).
///
/// When `guard_present` is true the user's own SecureVector Guard plugin is
/// already governing the session, so govrun observes only.
///
/// Every verdict, including `allow`, is passed through to the harness as a
/// permission decision. Verdicts only come from the tool permissions the
/// user configured in the SecureVector app, which is the user's explicit
/// opt-in, and this matches how the Guard plugin behaves. The verdict source
/// is asked with the govrun task id as the session id, because that is the
/// id the session is registered under with the app; the harness's own
/// session id is not used for verdicts.
pub fn relay(
    engine: EngineId,
    task_id: Uuid,
    input: &HookInput,
    sink: &mut dyn FnMut(EventKind),
    verdicts: &dyn VerdictSource,
    guard_present: bool,
) -> Option<String> {
    if let Some(kind) = to_event(task_id, input) {
        sink(kind);
    }

    if input.hook_event_name != "PreToolUse" || guard_present {
        return None;
    }

    let tool = input.tool_name.clone().unwrap_or_default();
    let null = serde_json::Value::Null;
    let tool_input = input.tool_input.as_ref().unwrap_or(&null);
    let (verdict, rule) = match verdicts.verdict_outcome(&tool, tool_input, &task_id.to_string()) {
        govrun_core::VerdictOutcome::Decided(v, r) => (v, r),
        govrun_core::VerdictOutcome::NoRule => return None,
        // The app's rules did not load: record that the call ran
        // unchecked, and let the harness apply its own defaults.
        govrun_core::VerdictOutcome::Unavailable(reason) => {
            sink(EventKind::VerdictUnavailable { tool, reason });
            return None;
        }
    };

    sink(EventKind::Verdict {
        tool: tool.clone(),
        verdict,
        rule: rule.clone(),
        reason: None,
    });

    let reason = rule.unwrap_or_else(|| format!("tool permission {}", verdict.as_str()));
    decision_output(engine, verdict, &reason)
}

/// True if the user's own Claude Code settings enable the SecureVector
/// Guard plugin. Only user-level files are read: `$CLAUDE_CONFIG_DIR/
/// settings.json`, then `~/.claude/settings.json`. Project settings are
/// never consulted, so a cloned repository cannot switch govrun to
/// observe-only.
pub fn guard_plugin_present() -> bool {
    let mut files = Vec::new();
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        files.push(Path::new(&d).join("settings.json"));
    }
    if let Some(h) = dirs::home_dir() {
        files.push(h.join(".claude").join("settings.json"));
    }
    guard_plugin_decision(&files)
}

/// Walks `files` in precedence order; the first that mentions a
/// SecureVector plugin decides. None mentioning one means absent.
pub fn guard_plugin_decision(files: &[std::path::PathBuf]) -> bool {
    files
        .iter()
        .find_map(|f| guard_plugin_setting(f))
        .unwrap_or(false)
}

/// What the settings file at `path` says about SecureVector plugins:
/// `Some(true)` if any is enabled, `Some(false)` if one is listed but none
/// enabled, `None` if the file is missing, unparsable, or silent.
fn guard_plugin_setting(path: &Path) -> Option<bool> {
    let raw = std::fs::read_to_string(path).ok()?;
    let doc = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    let plugins = doc.get("enabledPlugins")?.as_object()?;
    let mut listed = false;
    for (k, v) in plugins {
        if is_claude_guard_key(k) {
            listed = true;
            if v.as_bool() == Some(true) {
                return Some(true);
            }
        }
    }
    listed.then_some(false)
}

/// The SecureVector Guard plugin's name in Claude Code's `enabledPlugins`
/// (keys are `<plugin>@<marketplace>`).
const CLAUDE_GUARD_PLUGIN: &str = "securevector-guard";

fn is_claude_guard_key(key: &str) -> bool {
    key.split('@').next() == Some(CLAUDE_GUARD_PLUGIN)
}

/// True if the Claude Code settings file at `path` parses and its
/// `enabledPlugins` maps the SecureVector Guard plugin to `true`.
pub fn guard_plugin_present_in(path: &Path) -> bool {
    guard_plugin_setting(path) == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRE_BASH: &str = r#"{"session_id":"s1","transcript_path":"/x","cwd":"/w","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls -la","description":"list"}}"#;
    const POST_EDIT: &str = r#"{"session_id":"s1","hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":"/w/src/main.rs","old_string":"a","new_string":"b"}}"#;
    const POST_BASH: &str = r#"{"session_id":"s1","hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"ls"},"tool_response":{"stdout":"a b","stderr":""}}"#;
    const STOP: &str = r#"{"session_id":"s1","hook_event_name":"Stop","stop_hook_active":false}"#;

    #[test]
    fn pre_tool_use_records_the_start() {
        let input = HookInput::parse(PRE_BASH).unwrap();
        match to_event(Uuid::nil(), &input) {
            Some(EventKind::ToolCallStarted { tool, summary, .. }) => {
                assert_eq!(tool, "Bash");
                assert_eq!(summary, "ls -la");
            }
            other => panic!("expected ToolCallStarted, got {other:?}"),
        }
    }

    #[test]
    fn post_tool_use_bash() {
        let input = HookInput::parse(POST_BASH).unwrap();
        match to_event(Uuid::nil(), &input) {
            Some(EventKind::ToolCall {
                tool,
                command,
                paths,
                exit_code,
                ..
            }) => {
                assert_eq!(tool, "Bash");
                assert_eq!(command.as_deref(), Some("ls"));
                assert!(paths.is_empty());
                assert_eq!(exit_code, None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn post_tool_use_edit_paths() {
        let input = HookInput::parse(POST_EDIT).unwrap();
        match to_event(Uuid::nil(), &input) {
            Some(EventKind::ToolCall {
                tool,
                command,
                paths,
                ..
            }) => {
                assert_eq!(tool, "Edit");
                assert!(command.is_none());
                assert_eq!(paths, vec!["/w/src/main.rs".to_string()]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn post_tool_use_counts_response_bytes() {
        let input = HookInput::parse(POST_BASH).unwrap();
        let expected = r#"{"stdout":"a b","stderr":""}"#.len() as u64;
        match to_event(Uuid::nil(), &input) {
            Some(EventKind::ToolCall { bytes_returned, .. }) => {
                assert!(bytes_returned > 0);
                assert_eq!(bytes_returned, expected);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn stop_and_session_start_produce_no_event() {
        let input = HookInput::parse(STOP).unwrap();
        assert!(to_event(Uuid::nil(), &input).is_none());
        let other = HookInput::parse(r#"{"hook_event_name":"SessionStart"}"#).unwrap();
        assert!(to_event(Uuid::nil(), &other).is_none());
    }

    #[test]
    fn garbage_input_does_not_parse() {
        assert!(HookInput::parse("not json").is_none());
        assert!(HookInput::parse(r#"{"no_event":1}"#).is_none());
        assert!(HookInput::parse("").is_none());
    }

    struct Fixed(VerdictKind, std::cell::RefCell<Option<String>>);
    impl Fixed {
        fn new(v: VerdictKind) -> Fixed {
            Fixed(v, std::cell::RefCell::new(None))
        }
    }
    impl VerdictSource for Fixed {
        fn verdict(
            &self,
            _: &str,
            _: &serde_json::Value,
            session_id: &str,
        ) -> Option<(VerdictKind, Option<String>)> {
            *self.1.borrow_mut() = Some(session_id.to_string());
            Some((self.0, Some("rule-x".to_string())))
        }
    }

    #[test]
    fn relay_standalone_records_and_prints_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let task = Uuid::new_v4();
        let input = HookInput::parse(PRE_BASH).unwrap();
        assert!(
            relay_to_audit(
                EngineId::ClaudeCode,
                task,
                &input,
                &audit,
                &NoVerdicts,
                false
            )
            .is_none()
        );
        let started = audit.read_task(task).unwrap();
        assert_eq!(
            started.len(),
            1,
            "the start is on disk before the tool runs"
        );
        assert!(matches!(started[0].kind, EventKind::ToolCallStarted { .. }));
        let input = HookInput::parse(POST_BASH).unwrap();
        assert!(
            relay_to_audit(
                EngineId::ClaudeCode,
                task,
                &input,
                &audit,
                &NoVerdicts,
                false
            )
            .is_none()
        );
        let events = audit.read_task(task).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[1].kind, EventKind::ToolCall { .. }));
    }

    #[test]
    fn relay_with_verdict_prints_decision_and_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let task = Uuid::new_v4();
        let input = HookInput::parse(PRE_BASH).unwrap();
        let source = Fixed::new(VerdictKind::Deny);
        let out =
            relay_to_audit(EngineId::ClaudeCode, task, &input, &audit, &source, false).unwrap();
        assert_eq!(
            source.1.borrow().as_deref(),
            Some(task.to_string().as_str())
        );
        let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
        let h = &doc["hookSpecificOutput"];
        assert_eq!(h["hookEventName"], "PreToolUse");
        assert_eq!(h["permissionDecision"], "deny");
        assert_eq!(h["permissionDecisionReason"], "govrun: rule-x");
        let events = audit.read_task(task).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0].kind, EventKind::ToolCallStarted { .. }));
        assert!(matches!(
            events[1].kind,
            EventKind::Verdict {
                verdict: VerdictKind::Deny,
                ..
            }
        ));
    }

    #[test]
    fn relay_with_guard_present_observes_only() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let task = Uuid::new_v4();
        let input = HookInput::parse(PRE_BASH).unwrap();
        assert!(
            relay_to_audit(
                EngineId::ClaudeCode,
                task,
                &input,
                &audit,
                &Fixed::new(VerdictKind::Deny),
                true
            )
            .is_none()
        );
        // Observed: the start is recorded, no verdict is asked for.
        let events = audit.read_task(task).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0].kind, EventKind::ToolCallStarted { .. }));
    }

    #[test]
    fn relay_sends_events_to_the_sink() {
        let task = Uuid::new_v4();
        let input = HookInput::parse(PRE_BASH).unwrap();
        let mut seen = Vec::new();
        let mut sink = |k: EventKind| seen.push(k);
        let out = relay(
            EngineId::ClaudeCode,
            task,
            &input,
            &mut sink,
            &Fixed::new(VerdictKind::Allow),
            false,
        );
        assert!(out.is_some());
        assert_eq!(seen.len(), 2);
        assert!(matches!(seen[0], EventKind::ToolCallStarted { .. }));
        assert!(matches!(seen[1], EventKind::Verdict { .. }));
    }

    fn run(engine: EngineId, raw: &str, v: VerdictKind) -> (Option<String>, Vec<EventKind>) {
        let input = HookInput::parse_for(engine, raw).unwrap();
        let mut seen = Vec::new();
        let mut sink = |k: EventKind| seen.push(k);
        let out = relay(
            engine,
            Uuid::new_v4(),
            &input,
            &mut sink,
            &Fixed::new(v),
            false,
        );
        (out, seen)
    }

    const CODEX_PRE_CAMEL: &str = r#"{"hookEventName":"PreToolUse","sessionId":"c1","toolName":"Bash","toolInput":{"command":"ls -a"}}"#;
    const GEMINI_BEFORE: &str = r#"{"session_id":"g1","cwd":"/w","hook_event_name":"BeforeTool","tool_name":"run_shell_command","tool_input":{"command":"ls -a"}}"#;

    #[test]
    fn deny_output_per_engine() {
        let (out, _) = run(EngineId::ClaudeCode, PRE_BASH, VerdictKind::Deny);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
        let (out, _) = run(EngineId::OpenCode, PRE_BASH, VerdictKind::Deny);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            doc["hookSpecificOutput"]["permissionDecisionReason"],
            "govrun: rule-x"
        );
        let (out, seen) = run(EngineId::Codex, CODEX_PRE_CAMEL, VerdictKind::Deny);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        let h = &doc["hookSpecificOutput"];
        assert_eq!(h["hookEventName"], "PreToolUse");
        assert_eq!(h["permissionDecision"], "deny");
        assert_eq!(h["permissionDecisionReason"], "govrun: rule-x");
        assert!(matches!(
            seen[1],
            EventKind::Verdict {
                verdict: VerdictKind::Deny,
                ..
            }
        ));
        let (out, _) = run(EngineId::Gemini, GEMINI_BEFORE, VerdictKind::Deny);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(
            doc,
            serde_json::json!({"decision": "deny", "reason": "govrun: rule-x"})
        );
    }

    #[test]
    fn allow_output_per_engine() {
        let (out, seen) = run(EngineId::ClaudeCode, PRE_BASH, VerdictKind::Allow);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(seen.len(), 2);
        let (out, seen) = run(EngineId::Codex, CODEX_PRE_CAMEL, VerdictKind::Allow);
        assert!(out.is_none(), "codex allow is implicit");
        assert_eq!(seen.len(), 2, "the start and the verdict are recorded");
        let (out, seen) = run(EngineId::Gemini, GEMINI_BEFORE, VerdictKind::Allow);
        assert!(out.is_none());
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn ask_output_per_engine() {
        let (out, _) = run(EngineId::ClaudeCode, PRE_BASH, VerdictKind::Ask);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "ask");
        let (out, _) = run(EngineId::Codex, CODEX_PRE_CAMEL, VerdictKind::Ask);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            doc["hookSpecificOutput"]["permissionDecisionReason"],
            ASK_UNSUPPORTED_REASON
        );
        let (out, _) = run(EngineId::Gemini, GEMINI_BEFORE, VerdictKind::Ask);
        let doc: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(doc["decision"], "deny");
        assert_eq!(doc["reason"], ASK_UNSUPPORTED_REASON);
    }

    #[test]
    fn gemini_events_are_normalized() {
        let input = HookInput::parse_for(EngineId::Gemini, GEMINI_BEFORE).unwrap();
        assert_eq!(input.hook_event_name, "PreToolUse");
        assert_eq!(input.tool_name.as_deref(), Some("run_shell_command"));
        let after = r#"{"session_id":"g1","hook_event_name":"AfterTool","tool_name":"run_shell_command","tool_input":{"command":"ls -a"},"tool_response":{"llmContent":"a b"}}"#;
        let input = HookInput::parse_for(EngineId::Gemini, after).unwrap();
        assert_eq!(input.hook_event_name, "PostToolUse");
        match to_event(Uuid::nil(), &input) {
            Some(EventKind::ToolCall {
                tool,
                command,
                bytes_returned,
                ..
            }) => {
                assert_eq!(tool, "run_shell_command");
                assert_eq!(command.as_deref(), Some("ls -a"));
                assert!(bytes_returned > 0);
            }
            other => panic!("unexpected {other:?}"),
        }
        let end =
            HookInput::parse_for(EngineId::Gemini, r#"{"hook_event_name":"SessionEnd"}"#).unwrap();
        assert_eq!(end.hook_event_name, "Stop");
        let claude =
            HookInput::parse_for(EngineId::ClaudeCode, r#"{"hook_event_name":"BeforeTool"}"#)
                .unwrap();
        assert_eq!(
            claude.hook_event_name, "BeforeTool",
            "only gemini is remapped"
        );
    }

    #[test]
    fn codex_camel_case_input_parses() {
        let input = HookInput::parse_for(EngineId::Codex, CODEX_PRE_CAMEL).unwrap();
        assert_eq!(input.hook_event_name, "PreToolUse");
        assert_eq!(input.session_id.as_deref(), Some("c1"));
        assert_eq!(input.tool_name.as_deref(), Some("Bash"));
        assert_eq!(input.tool_input.as_ref().unwrap()["command"], "ls -a");
        let post = r#"{"hookEventName":"PostToolUse","toolName":"Bash","toolInput":{"command":"ls"},"toolResponse":"x"}"#;
        let input = HookInput::parse_for(EngineId::Codex, post).unwrap();
        assert!(matches!(
            to_event(Uuid::nil(), &input),
            Some(EventKind::ToolCall { .. })
        ));
    }

    #[test]
    fn guard_plugin_detection() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        assert!(!guard_plugin_present_in(&p));
        std::fs::write(&p, r#"{"enabledPlugins":{"other@x":true}}"#).unwrap();
        assert!(!guard_plugin_present_in(&p));
        std::fs::write(&p, r#"{"enabledPlugins":{"securevector-guard@sv":true}}"#).unwrap();
        assert!(guard_plugin_present_in(&p));
        std::fs::write(&p, r#"{"enabledPlugins":{"securevector-guard@sv":false}}"#).unwrap();
        assert!(!guard_plugin_present_in(&p));
        std::fs::write(&p, "{broken").unwrap();
        assert!(!guard_plugin_present_in(&p));
    }

    #[test]
    fn guard_detection_ignores_project_settings_and_lookalike_ids() {
        // The public entry point takes no project directory at all; this
        // pins the id matching it relies on.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, r#"{"enabledPlugins":{"securevector-evil@x":true}}"#).unwrap();
        assert!(!guard_plugin_present_in(&p));
        std::fs::write(&p, r#"{"enabledPlugins":{"securevector-guard-x@x":true}}"#).unwrap();
        assert!(!guard_plugin_present_in(&p));
        std::fs::write(
            &p,
            r#"{"enabledPlugins":{"securevector-guard@anything":true}}"#,
        )
        .unwrap();
        assert!(guard_plugin_present_in(&p));
        let f: fn() -> bool = guard_plugin_present;
        let _ = f;
    }

    #[test]
    fn both_spellings_in_one_payload_parse_snake_case_first() {
        let raw = r#"{"hook_event_name":"PreToolUse","hookEventName":"PostToolUse","tool_name":"Bash","toolName":"Other","toolInput":{"command":"ls"}}"#;
        let input = HookInput::parse_for(EngineId::Codex, raw).unwrap();
        assert_eq!(input.hook_event_name, "PreToolUse");
        assert_eq!(input.tool_name.as_deref(), Some("Bash"));
        assert_eq!(input.tool_input.unwrap()["command"], "ls");
    }

    #[test]
    fn project_false_beats_user_true() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project.json");
        let user = dir.path().join("user.json");
        let silent = dir.path().join("silent.json");
        std::fs::write(
            &project,
            r#"{"enabledPlugins":{"securevector-guard@sv":false}}"#,
        )
        .unwrap();
        std::fs::write(
            &user,
            r#"{"enabledPlugins":{"securevector-guard@sv":true}}"#,
        )
        .unwrap();
        std::fs::write(&silent, r#"{"enabledPlugins":{"other@x":true}}"#).unwrap();
        assert!(!guard_plugin_decision(&[project.clone(), user.clone()]));
        assert!(guard_plugin_decision(&[silent.clone(), user.clone()]));
        assert!(!guard_plugin_decision(&[silent]));
    }

    #[test]
    fn an_app_error_is_recorded_as_unchecked_not_no_rule() {
        struct Broken;
        impl VerdictSource for Broken {
            fn verdict(
                &self,
                _: &str,
                _: &serde_json::Value,
                _: &str,
            ) -> Option<(VerdictKind, Option<String>)> {
                None
            }
            fn verdict_outcome(
                &self,
                _: &str,
                _: &serde_json::Value,
                _: &str,
            ) -> govrun_core::VerdictOutcome {
                govrun_core::VerdictOutcome::Unavailable("connection refused".into())
            }
        }
        let input = HookInput::parse(PRE_BASH).unwrap();
        let mut seen = Vec::new();
        let mut sink = |k: EventKind| seen.push(k);
        let out = relay(
            EngineId::ClaudeCode,
            Uuid::new_v4(),
            &input,
            &mut sink,
            &Broken,
            false,
        );
        assert!(out.is_none(), "fail open: the harness decides");
        assert!(matches!(
            &seen[1],
            EventKind::VerdictUnavailable { tool, reason } if tool == "Bash" && reason == "connection refused"
        ));
        // No rule is still just no event.
        let mut seen = Vec::new();
        let mut sink = |k: EventKind| seen.push(k);
        relay(
            EngineId::ClaudeCode,
            Uuid::new_v4(),
            &input,
            &mut sink,
            &NoVerdicts,
            false,
        );
        assert_eq!(seen.len(), 1);
    }
}
