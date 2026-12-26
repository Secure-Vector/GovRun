//! `/decide review on`, held by the harness: a step that acts on the
//! outside world waits until the agent has asked the decision model about
//! it with the `decide` tool. The hold never replaces a gate verdict: it
//! applies only to a call the gate let through without asking a person,
//! after the gate decided, and a call that asks still asks the user first.
//! The answer the agent gets is advice; nothing here turns it into an
//! allow or a deny.
//!
//! Which calls act is decided here, by the harness, conservatively: an
//! MCP tool whose own name leads with an acting verb, and a built-in call
//! whose shape auto-approve never answers (a recursive delete, a force
//! push, a publish, a discard). Ordinary reads, edits and shell commands
//! are never held, so a coding session is not slowed down.

use govrun_tools::ShapeClass;

/// The words of an MCP tool name that act on the outside world.
pub const ACTING_WORDS: &[&str] = &[
    "click", "type", "fill", "press", "submit", "send", "post", "drag", "drop", "select", "upload",
    "write", "create", "update", "delete", "remove", "run", "execute", "navigate", "merge", "push",
    "publish", "deploy", "move", "set", "apply", "commit", "checkout", "call", "invoke", "exec",
    "kill", "restart", "start", "stop", "grant", "revoke", "pay", "transfer", "buy", "book",
    "sign", "trash", "forward", "reply", "share", "invite", "approve", "cancel", "install",
    "insert", "patch", "put", "add", "archive", "label", "mark", "query",
    // Runs page script: acting (no tool annotation is read, so it is
    // never taken as read-only).
    "evaluate",
];

/// The words of an MCP tool name that only look.
pub const OBSERVING_WORDS: &[&str] = &[
    "snapshot",
    "screenshot",
    "get",
    "list",
    "read",
    "find",
    "search",
    "wait",
    "console",
    "network",
    "tabs",
    "hover",
    "close",
    "resize",
    "describe",
    "show",
    "status",
    "check",
    "fetch",
];

/// What a held call returns to the agent (a tool result, not an error).
pub const HELD: &str = "review is on · ask the decision model about this step with the decide tool (say what you are about to do and the state it should judge), then make the call again";

/// What a `decide` call with no real state gets while review is on.
pub const NO_STATE: &str = "state too short: give the decision model what you are about to do and the state it needs to judge it";

/// The shortest state (characters, trimmed) a review consultation takes.
pub const STATE_MIN: usize = 20;

/// The tool row's words for a held call.
pub const HELD_ROW: &str = "held · review: ask the decision model first";

/// The verdict word on a held call's row.
pub const HELD_VERDICT: &str = "held";

/// The transcript's line when a consultation failed and the step goes on.
pub const NOT_CONSULTED: &str =
    "review · the decision model could not be consulted · the next steps go ahead";

/// The words of a tool name: split on `_`, `-` and camelCase, lowercase.
pub fn name_words(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        word.extend(c.to_lowercase());
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// Whether a call acts on the outside world, for review's hold. `name` is
/// the call's tool name (`mcp__<server>__<tool>` for an MCP tool);
/// `shapes` are the call's destructive shell shapes
/// ([`govrun_govern::call_shapes`]).
///
/// An MCP tool acts when its own name's first verb (a word in
/// [`ACTING_WORDS`] or [`OBSERVING_WORDS`]) is an acting word, or when
/// its name has no known verb at all (fails closed):
/// `browser_click` acts, `browser_take_screenshot` and `get_run` only
/// look, and a name made only of observing words never acts. A built-in
/// call acts only with a shape auto-approve never answers
/// ([`govrun_govern::NEVER_AUTO_SHAPES`]).
pub fn acting(name: &str, shapes: &[ShapeClass]) -> bool {
    if let Some((_, tool)) = govrun_core::ext::mcp_tool_parts(name) {
        let first_verb = name_words(tool)
            .into_iter()
            .find(|w| ACTING_WORDS.contains(&w.as_str()) || OBSERVING_WORDS.contains(&w.as_str()));
        // Fails closed: a name with no known verb acts.
        return first_verb.is_none_or(|w| ACTING_WORDS.contains(&w.as_str()));
    }
    shapes
        .iter()
        .any(|s| govrun_govern::NEVER_AUTO_SHAPES.contains(s))
}

/// The line in the transcript and the audit's words for a held call:
/// `held browser_click until the decision model was asked`.
pub fn held_what(name: &str) -> String {
    let tool = govrun_core::ext::mcp_tool_parts(name).map_or(name, |(_, t)| t);
    let tool: String = tool.chars().filter(|c| !c.is_control()).take(80).collect();
    format!("held {tool} until the decision model was asked")
}

/// The transcript's line when the turn's consultations ran out.
pub fn cap_line() -> String {
    format!(
        "review · {} consultations this turn · steps go ahead unchecked until the next turn",
        govrun_govern::decide::REVIEW_CALLS_MAX
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_calls_act_is_one_table() {
        let mcp = |t: &str| format!("mcp__playwright__{t}");
        let acting_mcp = [
            "browser_click",
            "browser_type",
            "browser_fill_form",
            "browser_press_key",
            "browser_navigate",
            "browser_navigate_back",
            "browser_select_option",
            "browser_drag",
            "browser_file_upload",
            "browser_evaluate",
            "browser_run_code_unsafe",
            "createIssue",
            "send-message",
            "deploy_service",
            "set_viewport",
        ];
        for t in acting_mcp {
            assert!(acting(&mcp(t), &[]), "{t} acts");
        }
        let looking_mcp = [
            "browser_snapshot",
            "browser_take_screenshot",
            "browser_wait_for",
            "browser_console_messages",
            "browser_network_requests",
            "browser_tabs",
            "browser_hover",
            "browser_close",
            "get_run",
            "listDeployments",
            "search_issues",
            "read_file",
            "get_type",
        ];
        for t in looking_mcp {
            assert!(!acting(&mcp(t), &[]), "{t} only looks");
        }
        // Built-in calls: never held for ordinary work.
        for t in [
            "read",
            "edit",
            "write",
            "bash",
            "glob",
            "grep",
            "decide",
            "goal_done",
        ] {
            assert!(!acting(t, &[]), "{t}");
        }
        assert!(!acting("bash", &[ShapeClass::Read]));
        assert!(!acting("bash", &[ShapeClass::Delete, ShapeClass::Test]));
        // A shape auto-approve never answers.
        for s in [
            ShapeClass::ForceDelete,
            ShapeClass::ForcePush,
            ShapeClass::Publish,
            ShapeClass::Discard,
        ] {
            assert!(acting("bash", &[s]), "{s:?}");
        }
        // A name that is not an MCP name is never read for words.
        assert!(!acting("browser_click", &[]));
        assert_eq!(
            name_words("clickElement_now-ok"),
            ["click", "element", "now", "ok"]
        );
        assert_eq!(
            held_what("mcp__playwright__browser_click"),
            "held browser_click until the decision model was asked"
        );
        assert!(cap_line().contains("40"), "{}", cap_line());
    }

    #[test]
    fn an_mcp_name_with_no_known_verb_acts() {
        let mcp = |t: &str| format!("mcp__srv__{t}");
        for t in [
            "do_x",
            "call",
            "invoke_function",
            "trash_message",
            "forward",
            "reply",
            "share_file",
            "respond_to_event",
            "apply_patch",
            "kill_pod",
            "pay_invoice",
            "foo",
            "select_rows",
            "run_query",
        ] {
            assert!(acting(&mcp(t), &[]), "{t} acts");
        }
        for t in [
            "search_and_select",
            "list_types",
            "get_run",
            "browser_snapshot",
            "browser_hover",
            "describe_table",
            "fetch_page",
        ] {
            assert!(!acting(&mcp(t), &[]), "{t} only looks");
        }
    }
}
