//! The instruction every model request starts with: what it must say,
//! that every command it names exists, and its size. Where it is sent:
//! `agent_prompt_cache.rs`.

use govrun_context::{Heuristic, TokenCounter};
use govrun_native::slash;
use govrun_tui::brand::AGENT_PROMPT;

/// The prompt's hard size cap, by the workspace's heuristic counter
/// (660 since the exact-check and working-state directives).
const TOKEN_CAP: u32 = 660;

/// Every `/command` token in `text`: a `/` at the start or after a space,
/// `(` or a backtick, then lowercase letters and dashes.
fn slash_tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        if c != '/' || !(i == 0 || matches!(chars[i - 1], ' ' | '\n' | '(' | '`')) {
            continue;
        }
        let name: String = chars[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_lowercase() || **c == '-')
            .collect();
        if !name.is_empty() {
            out.push(format!("/{name}"));
        }
    }
    out
}

#[test]
fn every_command_the_prompt_names_is_registered() {
    let tokens = slash_tokens(AGENT_PROMPT);
    assert!(
        tokens.len() >= 10,
        "the crib names the commands: {tokens:?}"
    );
    for t in &tokens {
        assert!(
            slash::COMMANDS.iter().any(|(name, _)| name == t),
            "{t} is not in the command list"
        );
        if let Err(e) = slash::parse(t) {
            assert!(!e.starts_with("unknown command"), "{t}: {e}");
        }
    }
    // Moving the session is never put in the model's words
    // (tests/cd.rs): it ends the session and starts another.
    assert!(!AGENT_PROMPT.contains("/cd"), "the prompt names /cd");
}

#[test]
fn every_invocation_in_the_crib_parses_as_written() {
    // (as written in the prompt, with its placeholders filled in)
    let cases = [
        ("/mcp enable <name>", "/mcp enable notes"),
        ("/add-dir <path>", "/add-dir ../other"),
        ("/permissions <tool> allow", "/permissions bash allow"),
        ("/auto on", "/auto on"),
        ("/manual", "/manual"),
        (
            "/goal <text> --check \"<command>\"",
            "/goal tests pass --check \"cargo test\"",
        ),
        ("/undo", "/undo"),
        ("/cost", "/cost"),
        ("/budget", "/budget"),
        ("/model", "/model"),
        ("/egress", "/egress"),
        ("/mcp", "/mcp"),
    ];
    for (written, filled) in cases {
        assert!(AGENT_PROMPT.contains(written), "the crib lacks `{written}`");
        assert!(
            slash::parse(filled).is_ok(),
            "{filled}: {:?}",
            slash::parse(filled)
        );
    }
}

#[test]
fn the_prompt_carries_a_directive_for_each_requirement() {
    let lower = AGENT_PROMPT.to_lowercase();
    let need = [
        // Persistence.
        "until the request is fully done",
        "partial step",
        "whether to continue",
        "try another approach",
        // Planning and verification.
        "plan the steps first",
        "before you say something works, check it",
        "say what you checked",
        "never claim a check you did not run",
        // When to stop.
        "stop and ask only when",
        "destructive or irreversible",
        "one clear question",
        // Care.
        "read before you change",
        "smallest change that fully solves",
        "leave alone what",
        // Honest reporting.
        "what you did, what you did not, and anything that failed",
        // Governance.
        "policy gate and is recorded",
        "do not reach the same end by another route",
        "say what was refused",
        // Limits and the way out.
        "you cannot run",
        "slash commands",
        "give the exact command",
    ];
    for phrase in need {
        assert!(lower.contains(phrase), "missing: {phrase}");
    }
}

fn has_all(phrases: &[&str]) {
    let lower = AGENT_PROMPT.to_lowercase();
    for phrase in phrases {
        assert!(lower.contains(phrase), "missing: {phrase}");
    }
}

#[test]
fn persistence_stops_at_a_refusal_and_at_a_repeated_failure() {
    has_all(&[
        "is not a failure to work around",
        "repeating an attempt that already failed",
        "report what you tried",
    ]);
    // No fixed number of attempts: real work keeps going.
    let lower = AGENT_PROMPT.to_lowercase();
    for count in [
        "two approaches",
        "three approaches",
        "two attempts",
        "twice",
    ] {
        assert!(!lower.contains(count), "a fixed count: {count}");
    }
}

#[test]
fn a_command_that_loosens_a_rule_is_never_the_reply_to_a_refusal() {
    has_all(&[
        "loosens a rule",
        "only when the user asks how",
        "never as the answer to a refusal",
    ]);
}

#[test]
fn a_server_not_approved_points_at_the_users_own_terminal() {
    // `govrun-native` cannot see the CLI; its parse is checked in the
    // `govrun` crate (`the_agent_prompts_approve_hint_is_a_real_cli_command`).
    has_all(&["not approved", "govrun mcp approve <name>", "own terminal"]);
}

#[test]
fn the_closing_report_is_for_a_finished_task_only() {
    has_all(&["when you finish a task, end with what you did"]);
    assert!(
        !AGENT_PROMPT.contains("\nEnd with"),
        "an unscoped closing line pads every answer"
    );
}

#[test]
fn the_old_nudge_to_stop_early_is_gone() {
    let lower = AGENT_PROMPT.to_lowercase();
    assert!(
        !lower.contains("keep changes small"),
        "the old nudge to hand back early is gone"
    );
}

#[test]
fn the_prompt_fits_its_token_cap() {
    let n = Heuristic.count(AGENT_PROMPT);
    assert!(n <= TOKEN_CAP, "{n} tokens, cap {TOKEN_CAP}");
}

#[test]
fn before_saying_it_cannot_be_done_it_looks_on_this_machine() {
    // "Can you make audio?": the shell runs whatever is installed here.
    has_all(&[
        "before you say something cannot be done",
        "the shell runs any program installed here",
        "say what is missing and how to get it",
    ]);
    // Installing stays the user's call.
    has_all(&["installing is the user's decision"]);
}

#[test]
fn an_exact_check_beats_working_it_out_in_its_head() {
    // A tool, script or checker that answers exactly is used, an action
    // that cannot be undone is checked first, and long work keeps its
    // state on disk instead of rebuilding it every step.
    has_all(&[
        "a few lines to write",
        "use it rather than working it out in your head",
        "before a step that cannot be undone",
        "keep your working state in a note or file",
        "update it instead of rebuilding it",
    ]);
    // General, and never a nudge to fetch anything.
    let lower = AGENT_PROMPT.to_lowercase();
    for word in ["chess", "download", "install it", "pip install", "npm"] {
        assert!(!lower.contains(word), "{word}");
    }
}
