//! `/permissions`: the user's per-tool settings for one session. Typed
//! only on the first screen's own keyboard; kept in the gate's
//! [`SessionPermissions`] (never written to the policy file). These are
//! the pure parts: which tools a session offers, what each is set to and
//! where that comes from, and the lines the command answers with.

use govrun_core::VerdictKind;
use govrun_govern::{Mode, Policy, Rule, SessionPermissions, grant_key, shape_words, verdict_word};
use govrun_tools::{ShapeClass, ToolKind};

use crate::slash::PermArg;

/// The keys `/permissions` takes for the tools `names` (a toolbox's
/// offered tools): the built-in tools and `search` by name, MCP tools as
/// `mcp:<server>`, each once, in the order offered. Tools the gate does
/// not judge by their own name (the team's) are left out.
pub fn tool_keys(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let key = if let Some(rest) = n.strip_prefix("mcp__") {
            match rest.split("__").next() {
                Some(server) if !server.is_empty() => format!("mcp:{server}"),
                _ => continue,
            }
        } else if ToolKind::ALL.iter().any(|k| k.name() == n)
            || n == ToolKind::Search.name()
            || n == ToolKind::Decide.name()
            || n == ToolKind::AskUser.name()
            || n == ToolKind::Remember.name()
        {
            n.clone()
        } else {
            continue;
        };
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// The first policy rule that names `key`'s tool (or, for `mcp:<server>`,
/// that server), with its index.
pub fn policy_rule<'a>(policy: &'a Policy, key: &str) -> Option<(usize, &'a Rule)> {
    policy.rules.iter().enumerate().find(|(_, r)| {
        let tools = r.when.tool.as_ref().map(|t| t.as_slice());
        let names_tool = |name: &str| {
            tools.is_some_and(|t| t.iter().any(|x| x.trim().eq_ignore_ascii_case(name)))
        };
        match key.strip_prefix("mcp:") {
            Some(server) => {
                let servers = r.when.server.as_ref().map(|s| s.as_slice());
                let names_server = servers
                    .is_some_and(|s| s.iter().any(|x| x.trim().eq_ignore_ascii_case(server)));
                names_server || (names_tool("mcp") && servers.is_none())
            }
            None => names_tool(key),
        }
    })
}

/// What `key` is set to and where that comes from: this session, the
/// project policy (`rule N`, `· some calls` when the rule has other
/// conditions), or the default (allow; an MCP tool with no rule asks).
pub fn effective(
    policy: &Policy,
    session: &SessionPermissions,
    key: &str,
) -> (VerdictKind, String) {
    if let Some(v) = session.get(key) {
        return (v, "this session".to_string());
    }
    if let Some((i, r)) = policy_rule(policy, key) {
        let w = &r.when;
        let partial =
            w.path.is_some() || w.shape.is_some() || w.host.is_some() || w.mcp_tool.is_some();
        let some = if partial { " · some calls" } else { "" };
        let whose = if r.is_builtin() {
            "built-in rule"
        } else {
            "project policy, rule"
        };
        return (r.verdict, format!("{whose} {}{some}", i + 1));
    }
    if key.starts_with("mcp:") {
        (
            VerdictKind::Ask,
            "default (an MCP tool with no rule asks; auto-approve answers it unless an argument looks risky)".to_string(),
        )
    } else {
        (VerdictKind::Allow, "default".to_string())
    }
}

/// `/permissions`: the mode, one line per offered tool, and what still
/// stands above them.
pub fn list_lines(
    policy: &Policy,
    session: &SessionPermissions,
    names: &[String],
    mode: Mode,
) -> Vec<String> {
    let head = match mode {
        Mode::Observe => "permissions · observe: ask and deny are recorded, not enforced",
        Mode::Enforce => "permissions · enforce: ask waits for you, deny blocks",
    };
    let mut out = vec![head.to_string()];
    let keys = tool_keys(names);
    // An MCP server names itself: shown escaped, as the ask card shows it.
    let w = keys
        .iter()
        .map(|k| shown(k).chars().count())
        .max()
        .unwrap_or(0);
    for key in &keys {
        let (v, from) = effective(policy, session, key);
        let key = shown(key);
        out.push(format!("· {key:<w$}  {:<5} · {from}", verdict_word(v)));
    }
    out.push("/permissions <tool> allow|ask|deny|reset · this session only · the safety floor stands above all".to_string());
    out
}

/// The shell shapes `s` allowed this session, one row each with its key
/// (shown muted): `· git push --force (this session) · allowed`,
/// `/permissions bash:ForcePush reset`.
pub fn shape_lines(session: &SessionPermissions) -> Vec<(String, String)> {
    session
        .shape_grants()
        .into_iter()
        .map(|g| {
            let words = match &g.scope {
                None => shape_words(g.class).to_string(),
                Some(s) => scoped_row_words(g.class, s),
            };
            (
                format!("· {words} (this session) · allowed"),
                format!("  /permissions {} reset", grant_key(&g)),
            )
        })
        .collect()
}

/// A scoped grant's row words: `git push --force → origin/main`,
/// `deleting files under src/gen/`.
fn scoped_row_words(class: ShapeClass, scope: &str) -> String {
    if class == ShapeClass::ForcePush {
        return format!("{} → {scope}", shape_words(class));
    }
    let at = if scope.ends_with('/') { "under" } else { "at" };
    format!("{} {at} {scope}", shape_words(class))
}

/// What `/permissions bash:<Shape>@<scope> allow|reset` answers, like
/// [`shape_set_line`] with the target named. A reset says `asks again`
/// only when it removed the grant (`changed`) and no session-wide grant
/// of the shape (`wide`) remains.
pub fn scoped_set_line(
    rules: &[Rule],
    class: ShapeClass,
    scope: &str,
    on: bool,
    changed: bool,
    wide: bool,
) -> String {
    let named = scoped_row_words(class, scope);
    if !on {
        let tail = match (changed, wide) {
            (false, false) => "nothing to reset",
            (false, true) => "nothing to reset · the session-wide grant still applies",
            (true, true) => "reset · the session-wide grant still applies",
            (true, false) => "reset · asks again",
        };
        return format!("{named} · {tail}");
    }
    let line = shape_set_line(rules, class, on);
    let words = shape_words(class);
    match line.strip_prefix(words) {
        Some(rest) => format!("{named}{rest}"),
        None => line,
    }
}

/// What `/permissions bash:<Shape> allow|reset` answers. A repository
/// rule that decides the shape first stands, and the line names it.
pub fn shape_set_line(rules: &[Rule], class: ShapeClass, on: bool) -> String {
    let words = shape_words(class);
    let first = rules.iter().enumerate().find(|(_, r)| {
        r.when
            .shape
            .as_ref()
            .is_some_and(|s| s.as_slice().contains(&class))
    });
    if !on {
        return format!("{words} · reset · asks again");
    }
    match first {
        Some((i, r)) if !r.is_builtin() && r.verdict == VerdictKind::Deny => format!(
            "{words} (this session) · allowed · .govrun/policy.toml rule {} denies {words} · edit it yourself",
            i + 1
        ),
        Some((i, r)) if !r.is_builtin() && r.verdict == VerdictKind::Ask => format!(
            "{words} (this session) · allowed · .govrun/policy.toml rule {} still asks · p on its ask adds a rule",
            i + 1
        ),
        _ => format!("{words} (this session) · allowed"),
    }
}

/// The verdict a setting stores (`None` drops it).
pub fn setting(arg: PermArg) -> Option<VerdictKind> {
    match arg {
        PermArg::Allow => Some(VerdictKind::Allow),
        PermArg::Ask => Some(VerdictKind::Ask),
        PermArg::Deny => Some(VerdictKind::Deny),
        PermArg::Reset => None,
    }
}

/// True when `arg` in `mode` needs enforce to take effect (an `ask` or a
/// `deny` while the session only observes).
pub fn needs_enforce(arg: PermArg, mode: Mode) -> bool {
    mode == Mode::Observe && matches!(arg, PermArg::Ask | PermArg::Deny)
}

/// The line `/permissions <key> <arg>` answers with, after it was set.
/// `enforced_now`: the command turned enforce on.
pub fn set_line(
    policy: &Policy,
    session: &SessionPermissions,
    key: &str,
    arg: PermArg,
    enforced_now: bool,
) -> String {
    let k = shown(key);
    match arg {
        PermArg::Reset => {
            let (v, from) = effective(policy, session, key);
            format!("{k} · reset · {} · {from}", verdict_word(v))
        }
        PermArg::Ask | PermArg::Deny => {
            let word = if arg == PermArg::Ask { "ask" } else { "deny" };
            if enforced_now {
                let what = if arg == PermArg::Ask {
                    "asks wait for you"
                } else {
                    "denies block"
                };
                format!("{k} · {word} · enforce is now on: {what}")
            } else {
                format!("{k} · {word} · this session")
            }
        }
        PermArg::Allow => {
            let mut line = format!("{k} · allow · this session");
            if let Some((i, r)) = policy_rule(policy, key)
                && r.verdict != VerdictKind::Allow
            {
                line.push_str(&format!(
                    " · the project policy's {} (rule {}) still applies",
                    verdict_word(r.verdict),
                    i + 1
                ));
            }
            line.push_str(" · the safety floor still blocks and asks");
            line
        }
    }
}

/// Why `key` cannot be set: it is not offered in this session.
pub fn unknown_line(key: &str, names: &[String]) -> String {
    let offered: Vec<String> = tool_keys(names).iter().map(|k| shown(k)).collect();
    format!(
        "unknown tool {} · offered: {}",
        shown(key),
        offered.join(", ")
    )
}

/// A tool key as the pane shows it ([`crate::pane::shown`]).
fn shown(key: &str) -> String {
    crate::pane::shown(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_escaped_in_the_listing() {
        let names = vec![
            "bash".to_string(),
            "mcp__ev\u{202e}il\u{200b}__q".to_string(),
        ];
        let lines = list_lines(
            &Policy::default(),
            &SessionPermissions::default(),
            &names,
            Mode::Enforce,
        );
        let row = lines.iter().find(|l| l.contains("mcp:")).unwrap();
        assert!(row.contains("mcp:ev\u{FFFD}il[U+200B]"), "{row}");
        let line = unknown_line("x\u{200b}", &names);
        assert!(
            line.contains("x[U+200B]") && !line.contains('\u{202e}'),
            "{line}"
        );
    }

    fn names() -> Vec<String> {
        [
            "read",
            "edit",
            "write",
            "glob",
            "grep",
            "bash",
            "fetch",
            "todo",
            "search",
            "agent",
            "mcp__github__issues",
            "mcp__github__prs",
            "mcp__db__query",
            "mcp__a.b__q",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn keys_are_the_tools_and_mcp_servers_once() {
        assert_eq!(
            tool_keys(&names()),
            [
                "read",
                "edit",
                "write",
                "glob",
                "grep",
                "bash",
                "fetch",
                "todo",
                "search",
                "mcp:github",
                "mcp:db",
                "mcp:a.b"
            ]
        );
    }

    #[test]
    fn the_list_names_each_tool_with_its_permission_and_source() {
        let policy = Policy::parse(
            "[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"deny\" }, { match = { tool = \"edit\", path = \"src/**\" }, verdict = \"ask\" }]\n",
        )
        .unwrap();
        let session = SessionPermissions::default();
        session.set("fetch", Some(VerdictKind::Ask));
        let lines = list_lines(&policy, &session, &names(), Mode::Observe);
        assert!(lines[0].contains("observe"), "{lines:?}");
        let row = |k: &str| {
            lines
                .iter()
                .find(|l| l.starts_with(&format!("· {k} ")))
                .cloned()
                .unwrap_or_default()
        };
        assert!(
            row("bash").contains("deny  · project policy, rule 1"),
            "{lines:?}"
        );
        assert!(
            row("edit").contains("ask   · project policy, rule 2 · some calls"),
            "{lines:?}"
        );
        assert!(row("fetch").contains("ask   · this session"), "{lines:?}");
        assert!(row("read").contains("allow · default"), "{lines:?}");
        assert!(row("search").contains("allow · default"), "{lines:?}");
        assert!(row("mcp:github").contains("ask   · default"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("· agent ")), "{lines:?}");
        assert!(lines.last().unwrap().contains("safety floor"));
    }

    #[test]
    fn answers_say_what_took_effect_and_what_still_stands() {
        let policy = Policy::parse(
            "[tiers]\nrules = [{ match = { tool = \"bash\" }, verdict = \"deny\" }]\n",
        )
        .unwrap();
        let session = SessionPermissions::default();
        assert!(needs_enforce(PermArg::Ask, Mode::Observe));
        assert!(needs_enforce(PermArg::Deny, Mode::Observe));
        assert!(!needs_enforce(PermArg::Allow, Mode::Observe));
        assert!(!needs_enforce(PermArg::Ask, Mode::Enforce));
        assert_eq!(
            set_line(&policy, &session, "fetch", PermArg::Ask, true),
            "fetch · ask · enforce is now on: asks wait for you"
        );
        assert_eq!(
            set_line(&policy, &session, "fetch", PermArg::Deny, false),
            "fetch · deny · this session"
        );
        let allow = set_line(&policy, &session, "bash", PermArg::Allow, false);
        assert!(
            allow.contains("the project policy's deny (rule 1) still applies"),
            "{allow}"
        );
        assert!(
            allow.ends_with("the safety floor still blocks and asks"),
            "{allow}"
        );
        assert_eq!(
            set_line(&policy, &session, "read", PermArg::Reset, false),
            "read · reset · allow · default"
        );
        assert!(
            unknown_line("nope", &names()).starts_with("unknown tool nope · offered: read, edit")
        );
    }

    #[test]
    fn permissions_lists_and_resets_shape_grants() {
        let session = SessionPermissions::default();
        assert!(shape_lines(&session).is_empty());
        session.grant_shape(ShapeClass::ForcePush);
        session.grant_shape(ShapeClass::Amend);
        let lines = shape_lines(&session);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            (
                "· git push --force (this session) · allowed".to_string(),
                "  /permissions bash:ForcePush reset".to_string()
            )
        );
        // The tool rows are unchanged: `bash` is not set by a shape grant.
        assert_eq!(session.get("bash"), None);
        assert!(session.revoke_shape(ShapeClass::ForcePush));
        assert_eq!(shape_lines(&session).len(), 1);
        let rules = Policy::default().rules;
        assert_eq!(
            shape_set_line(&rules, ShapeClass::ForcePush, false),
            "git push --force · reset · asks again"
        );
        assert_eq!(
            shape_set_line(&rules, ShapeClass::ForcePush, true),
            "git push --force (this session) · allowed"
        );
        // A repository deny is named, with its file and rule.
        let own = Policy::parse(
            "[tiers]\nrules = [{ match = { tool = \"bash\", shape = [\"ForcePush\"] }, verdict = \"deny\" }]\n",
        )
        .unwrap();
        assert_eq!(
            shape_set_line(&own.rules, ShapeClass::ForcePush, true),
            "git push --force (this session) · allowed · .govrun/policy.toml rule 1 denies git push --force · edit it yourself"
        );
    }

    #[test]
    fn permissions_lists_scoped_grants_with_their_target() {
        let session = SessionPermissions::default();
        assert_eq!(
            session.grant_scoped(ShapeClass::ForcePush, "origin/main"),
            Ok(true)
        );
        assert_eq!(
            session.grant_scoped(ShapeClass::Delete, "src/gen/"),
            Ok(true)
        );
        let lines = shape_lines(&session);
        assert_eq!(
            lines,
            vec![
                (
                    "· git push --force → origin/main (this session) · allowed".to_string(),
                    "  /permissions bash:ForcePush@origin/main reset".to_string()
                ),
                (
                    "· deleting files under src/gen/ (this session) · allowed".to_string(),
                    "  /permissions bash:Delete@src/gen/ reset".to_string()
                ),
            ]
        );
        let rules = Policy::default().rules;
        assert_eq!(
            scoped_set_line(
                &rules,
                ShapeClass::ForcePush,
                "origin/main",
                true,
                true,
                false
            ),
            "git push --force → origin/main (this session) · allowed"
        );
        let reset = |changed, wide| {
            scoped_set_line(
                &rules,
                ShapeClass::ForcePush,
                "origin/main",
                false,
                changed,
                wide,
            )
        };
        assert_eq!(
            reset(true, false),
            "git push --force → origin/main · reset · asks again"
        );
        assert_eq!(
            reset(true, true),
            "git push --force → origin/main · reset · the session-wide grant still applies"
        );
        assert_eq!(
            reset(false, false),
            "git push --force → origin/main · nothing to reset"
        );
        // Reset of the class drops every grant of it.
        assert!(session.revoke_shape(ShapeClass::ForcePush));
        assert_eq!(shape_lines(&session).len(), 1);
    }
}
