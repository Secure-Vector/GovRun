//! `govrun hook …` and `govrun mcp …`: hooks and MCP servers in the user
//! config, edited in place (comments and order kept), and the approval
//! of a repository's own definitions. Only the user config file is
//! written; environment values are never written anywhere (a definition
//! names variables, the value is read when the program starts).

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use clap::Subcommand;
use govrun_core::Config;
use govrun_core::ext::{
    HookDef, HookEvent, McpDef, Origin, UserExtensions, hook_hash, mcp_hash, valid_env_name,
    valid_name,
};
use govrun_govern::Policy;
use govrun_native::extensions::{hook_entries, mcp_entries};

macro_rules! out {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}
macro_rules! err {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

#[derive(Subcommand, Debug)]
pub enum HookCmd {
    /// Add a hook to your config: `govrun hook add <name> --event
    /// before_tool [--tool bash] -- <program> <args…>`.
    Add {
        name: String,
        /// before_tool, after_tool, task_start, task_end or ask.
        #[arg(long)]
        event: String,
        /// Only calls of this tool (bash, edit, mcp, …).
        #[arg(long)]
        tool: Option<String>,
        /// The time limit in milliseconds (default 5000, at most 30000).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// A variable passed from your environment (its name only).
        #[arg(long = "env")]
        env: Vec<String>,
        /// The program and its arguments, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// List the hooks: yours and this repository's.
    List,
    /// Remove one of your hooks.
    Remove { name: String },
    /// Run a hook once with a sample call and print what it answered.
    Test { name: String },
    /// Approve this repository's hooks and MCP servers and the hooks and
    /// servers the agent proposed, one by one; with a name, that hook alone.
    Approve {
        /// The one hook to approve.
        name: Option<String>,
        /// Approve every one without asking.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum McpCmd {
    /// Add an MCP server to your config: `govrun mcp add <name> [--env
    /// VAR]… -- <program> <args…>`, or a remote one: `govrun mcp add
    /// <name> --url https://… [--header-env VAR]…`.
    Add {
        name: String,
        /// A variable passed from your environment (its name only).
        #[arg(long = "env")]
        env: Vec<String>,
        /// Offer only tools matching this glob (`read_*`).
        #[arg(long = "tool")]
        tools: Vec<String>,
        /// A remote server's URL (https; http only to this machine).
        #[arg(long)]
        url: Option<String>,
        /// A variable sent as a header to a remote server (its name
        /// only): `Authorization: Bearer` for a name ending in _TOKEN or
        /// _KEY, else a header of that name.
        #[arg(long = "header-env")]
        headers_env: Vec<String>,
        /// The program and its arguments, after `--`.
        #[arg(last = true, required_unless_present = "url")]
        command: Vec<String>,
    },
    /// List the servers with their state and tool counts (starts them).
    List,
    /// Remove one of your servers.
    Remove { name: String },
    /// Start a server, list its tools, stop it.
    Test { name: String },
    /// Approve this repository's hooks and MCP servers and the servers
    /// the agent proposed, one by one; with a name, that server alone.
    Approve {
        /// The one server to approve.
        name: Option<String>,
        #[arg(long)]
        yes: bool,
    },
}

fn doc(text: &str) -> Result<toml_edit::DocumentMut, String> {
    text.parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("the config does not parse: {}", one_line(&e.to_string())))
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strings(v: &[String]) -> toml_edit::Array {
    v.iter().map(String::as_str).collect()
}

/// `text` with the hook appended to `[[hooks]]`.
pub fn add_hook(text: &str, def: &HookDef) -> Result<String, String> {
    if !valid_name(&def.name) {
        return Err(format!("`{}`: a name is 1 to 32 of a-z 0-9 _ -", def.name));
    }
    if let Some(bad) = def.env.iter().find(|e| !valid_env_name(e)) {
        return Err(format!("`{bad}` is not a variable name"));
    }
    if UserExtensions::from_text(text)
        .hooks
        .iter()
        .any(|h| h.name == def.name)
    {
        return Err(format!(
            "a hook `{}` exists · govrun hook remove {} first",
            def.name, def.name
        ));
    }
    let mut d = doc(text)?;
    let mut t = toml_edit::Table::new();
    t.insert("name", toml_edit::value(def.name.as_str()));
    t.insert("event", toml_edit::value(def.event.name()));
    if let Some(m) = &def.when {
        let mut inline = toml_edit::InlineTable::new();
        for (k, v) in m {
            if let Some(s) = v.as_str() {
                inline.insert(k, s.into());
            }
        }
        t.insert("match", toml_edit::value(inline));
    }
    t.insert("command", toml_edit::value(strings(&def.command)));
    if let Some(ms) = def.timeout_ms {
        t.insert("timeout_ms", toml_edit::value(ms as i64));
    }
    if !def.env.is_empty() {
        t.insert("env", toml_edit::value(strings(&def.env)));
    }
    match d.get_mut("hooks") {
        None => {
            let mut a = toml_edit::ArrayOfTables::new();
            a.push(t);
            d.insert("hooks", toml_edit::Item::ArrayOfTables(a));
        }
        Some(toml_edit::Item::ArrayOfTables(a)) => a.push(t),
        Some(_) => return Err("`hooks` in the config is not a list of tables".into()),
    }
    Ok(d.to_string())
}

/// `text` without the hook `name`; false when there was none.
pub fn remove_hook(text: &str, name: &str) -> Result<(String, bool), String> {
    let mut d = doc(text)?;
    let Some(toml_edit::Item::ArrayOfTables(a)) = d.get_mut("hooks") else {
        return Ok((text.to_string(), false));
    };
    let before = a.len();
    a.retain(|t| t.get("name").and_then(|n| n.as_str()) != Some(name));
    let removed = a.len() != before;
    if a.is_empty() {
        d.remove("hooks");
    }
    Ok((d.to_string(), removed))
}

/// `text` with `[mcp.<name>]` added.
pub fn add_mcp(text: &str, name: &str, def: &McpDef) -> Result<String, String> {
    if def.url.is_some() {
        return govrun_native::extensions::add_mcp_text(text, name, def)
            .map_err(|e| e.replace("/mcp remove", "govrun mcp remove"));
    }
    if !valid_name(name) {
        return Err(format!(
            "`{name}`: a name is 1 to 32 of a-z 0-9 _ -, without __"
        ));
    }
    if let Some(bad) = def.env.iter().find(|e| !valid_env_name(e)) {
        return Err(format!("`{bad}` is not a variable name"));
    }
    let mut d = doc(text)?;
    if !d.contains_key("mcp") {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        d.insert("mcp", toml_edit::Item::Table(t));
    }
    let Some(mcp) = d["mcp"].as_table_mut() else {
        return Err("`mcp` in the config is not a table".into());
    };
    if mcp.contains_key(name) {
        return Err(format!(
            "a server `{name}` exists · govrun mcp remove {name} first"
        ));
    }
    let mut t = toml_edit::Table::new();
    t.insert("command", toml_edit::value(strings(&def.command)));
    if !def.env.is_empty() {
        t.insert("env", toml_edit::value(strings(&def.env)));
    }
    if !def.tools.is_empty() {
        t.insert("tools", toml_edit::value(strings(&def.tools)));
    }
    mcp.insert(name, toml_edit::Item::Table(t));
    Ok(d.to_string())
}

/// `text` without `[mcp.<name>]`; false when there was none.
pub fn remove_mcp(text: &str, name: &str) -> Result<(String, bool), String> {
    let mut d = doc(text)?;
    let Some(mcp) = d.get_mut("mcp").and_then(|m| m.as_table_mut()) else {
        return Ok((text.to_string(), false));
    };
    let removed = mcp.remove(name).is_some();
    if mcp.is_empty() {
        d.remove("mcp");
    }
    Ok((d.to_string(), removed))
}

/// `text` with `hashes` added to `[extensions] approved`.
pub fn add_approvals(text: &str, hashes: &[String]) -> Result<String, String> {
    let mut d = doc(text)?;
    if !d.contains_key("extensions") {
        d.insert(
            "extensions",
            toml_edit::Item::Table(toml_edit::Table::new()),
        );
    }
    let Some(t) = d["extensions"].as_table_like_mut() else {
        return Err("`extensions` in the config is not a table".into());
    };
    let mut list: Vec<String> = t
        .get("approved")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for h in hashes {
        if !list.contains(h) {
            list.push(h.clone());
        }
    }
    t.insert("approved", toml_edit::value(strings(&list)));
    Ok(d.to_string())
}

fn config_text() -> Result<(std::path::PathBuf, String), String> {
    let path = Config::path().ok_or("no config folder could be found")?;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    Ok((path, text))
}

/// Writes the config file (atomically, creating its folder).
pub fn save(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    govrun_core::fsutil::write_atomic(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn edit(f: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    let (path, text) = config_text()?;
    let next = f(&text)?;
    save(&path, &next)
}

fn workspace_policy() -> (std::path::PathBuf, Policy) {
    let ws = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let policy = Policy::load(&ws).unwrap_or_default();
    (ws, policy)
}

fn fail(e: String) -> ExitCode {
    err!("error: {e}");
    ExitCode::from(1)
}

/// Whether `marker` ([`govrun_core::ext::SESSION_MARKER`]) is the one
/// the harness sets on a shell call the user answered `y` to on a
/// `harness-config` ask.
pub fn asked_in_session(marker: Option<&std::ffi::OsStr>) -> bool {
    marker.is_some_and(|m| m == govrun_core::ext::SESSION_ASKED)
}

/// Refuses a change to the extensions from inside a harness session
/// (any process a tool, hook or MCP server started): exit 2. The one call
/// the user answered `y` to on its `harness-config` ask goes ahead.
pub fn refuse_in_session(marker: Option<std::ffi::OsString>) -> Option<ExitCode> {
    if asked_in_session(marker.as_deref()) {
        return None;
    }
    marker.map(|_| {
        err!(
            "error: the harness's setup cannot be changed from inside a session without your answer · the agent runs `govrun mcp|hook|config|init …` alone, as one command, and you answer its ask"
        );
        ExitCode::from(2)
    })
}

/// Whether this process runs inside a session on the user's `y`
/// ([`asked_in_session`]).
fn asked_now() -> bool {
    asked_in_session(std::env::var_os(govrun_core::ext::SESSION_MARKER).as_deref())
}

/// Inside a session on the user's `y`, an approval names one hook or
/// server the agent proposed; `--yes`, a bulk approval and a repository's
/// definitions are left to the user's own terminal. `Some(exit)` refuses.
fn refuse_asked_approval(
    asked: bool,
    name: Option<&str>,
    yes: bool,
    origin: Option<Origin>,
) -> Option<ExitCode> {
    if !asked {
        return None;
    }
    let ok = !yes && name.is_some() && origin == Some(Origin::UserProposed);
    (!ok).then(|| {
        err!(
            "error: from a session only `govrun mcp|hook approve <name>` of one the agent proposed · approve the rest in your own terminal"
        );
        ExitCode::from(2)
    })
}

fn changes(c: &HookCmd) -> bool {
    matches!(
        c,
        HookCmd::Add { .. } | HookCmd::Remove { .. } | HookCmd::Approve { .. }
    )
}

pub fn cmd_hook(c: HookCmd) -> ExitCode {
    if changes(&c)
        && let Some(code) = refuse_in_session(std::env::var_os(govrun_core::ext::SESSION_MARKER))
    {
        return code;
    }
    match c {
        HookCmd::Add {
            name,
            event,
            tool,
            timeout_ms,
            env,
            command,
        } => {
            let Some(event) = HookEvent::parse(&event) else {
                return fail(format!(
                    "unknown event `{event}` · before_tool, after_tool, task_start, task_end or ask"
                ));
            };
            let when = tool.map(|t| {
                let mut m = toml::Table::new();
                m.insert("tool".into(), toml::Value::String(t));
                m
            });
            if let Err(e) = govrun_govern::policy::hook_match(&when) {
                return fail(e.to_string());
            }
            let def = HookDef {
                name: name.clone(),
                event,
                when,
                command,
                timeout_ms,
                env,
                proposed: None,
            };
            // From inside a session (the user's `y` on the ask): recorded
            // as proposed by the agent, inert until the user approves it.
            let proposed = asked_now();
            match edit(|t| {
                let added = add_hook(t, &def)?;
                if proposed {
                    govrun_native::extensions::propose_hook_text(&added, &name)
                } else {
                    Ok(added)
                }
            }) {
                Ok(()) if proposed => {
                    out!(
                        "hook {name} added · proposed by the agent: it does not run until you approve it · /hooks approve {name}"
                    );
                    ExitCode::SUCCESS
                }
                Ok(()) => {
                    out!(
                        "hook {name} added · runs on {} · govrun hook test {name}",
                        event.name()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        HookCmd::List => {
            let (ws, policy) = workspace_policy();
            let user = UserExtensions::load();
            let entries = hook_entries(&user, &policy, &ws);
            if entries.is_empty() {
                out!("no hooks · govrun hook add <name> --event before_tool -- <program> <args…>");
            }
            for e in entries {
                let tool = e
                    .def
                    .when
                    .as_ref()
                    .and_then(|m| m.get("tool"))
                    .map(|t| format!(" · {t}"))
                    .unwrap_or_default();
                out!(
                    "{} · {}{tool} · {} · {}",
                    e.def.name,
                    e.def.event.name(),
                    e.origin.label(),
                    e.def.command.join(" ")
                );
            }
            for p in user.problems {
                out!("problem: {p}");
            }
            ExitCode::SUCCESS
        }
        HookCmd::Remove { name } => match config_text().and_then(|(path, text)| {
            let (next, removed) = remove_hook(&text, &name)?;
            if removed {
                save(&path, &next)?;
            }
            Ok(removed)
        }) {
            Ok(true) => {
                out!("hook {name} removed");
                ExitCode::SUCCESS
            }
            Ok(false) => fail(format!("no hook `{name}` in your config")),
            Err(e) => fail(e),
        },
        HookCmd::Test { name } => {
            let (ws, policy) = workspace_policy();
            let user = UserExtensions::load();
            let Some(e) = hook_entries(&user, &policy, &ws)
                .into_iter()
                .find(|e| e.def.name == name)
            else {
                return fail(format!("no hook `{name}`"));
            };
            if !e.origin.active() {
                return fail(format!(
                    "hook `{name}` is not approved · govrun hook approve"
                ));
            }
            let (answer, ms, stdout) = govrun_govern::hooks::test_run(&e.def, &ws);
            out!("{name} · {} · {ms} ms", answer.outcome());
            let shown: String = govrun_core::secrets::redact(&stdout)
                .0
                .chars()
                .take(2_000)
                .collect();
            if !shown.trim().is_empty() {
                out!("printed: {}", shown.trim_end());
            }
            ExitCode::SUCCESS
        }
        HookCmd::Approve {
            name: Some(name),
            yes,
        } => {
            let (ws, policy) = workspace_policy();
            let user = UserExtensions::load();
            let found = hook_entries(&user, &policy, &ws)
                .into_iter()
                .find(|e| e.def.name == name);
            let origin = found.as_ref().map(|e| e.origin);
            if let Some(code) = refuse_asked_approval(asked_now(), Some(&name), yes, origin) {
                return code;
            }
            let Some(e) = found else {
                return fail(format!("no hook `{name}`"));
            };
            let r = match e.origin {
                Origin::User | Origin::RepoApproved => {
                    out!("hook {name} is approved already");
                    return ExitCode::SUCCESS;
                }
                Origin::UserProposed => {
                    edit(|t| govrun_native::extensions::approve_hook_text(t, &name))
                }
                Origin::RepoNotApproved => edit(|t| add_approvals(t, &[hook_hash(&e.def, &ws)])),
            };
            match r {
                Ok(()) => {
                    out!("hook {name} approved · it runs from the next session");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        HookCmd::Approve { yes, name: None } => {
            if let Some(code) = refuse_asked_approval(asked_now(), None, yes, None) {
                return code;
            }
            cmd_approve(yes)
        }
    }
}

pub fn cmd_mcp(c: McpCmd) -> ExitCode {
    if matches!(
        c,
        McpCmd::Add { .. } | McpCmd::Remove { .. } | McpCmd::Approve { .. }
    ) && let Some(code) = refuse_in_session(std::env::var_os(govrun_core::ext::SESSION_MARKER))
    {
        return code;
    }
    match c {
        McpCmd::Add {
            name,
            env,
            tools,
            url,
            headers_env,
            command,
        } => {
            let def = McpDef {
                command,
                env,
                tools,
                url,
                headers_env,
                ..McpDef::default()
            };
            if let Err(e) = def.check() {
                return fail(e);
            }
            // From inside a session (the user's `y` on the ask): recorded
            // as proposed by the agent, no tools until the user approves.
            let proposed = asked_now();
            match edit(|t| {
                let added = add_mcp(t, &name, &def)?;
                if proposed {
                    govrun_native::extensions::propose_mcp_text(&added, &name)
                } else {
                    Ok(added)
                }
            }) {
                Ok(()) if proposed => {
                    out!(
                        "mcp server {name} added · proposed by the agent: no tools until you approve it · /mcp approve {name}"
                    );
                    ExitCode::SUCCESS
                }
                Ok(()) => {
                    out!(
                        "mcp server {name} added · its calls ask until a rule allows them · govrun mcp test {name}"
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        McpCmd::List => {
            let (ws, policy) = workspace_policy();
            let user = UserExtensions::load();
            let entries = mcp_entries(&user, &policy, &ws);
            if entries.is_empty() {
                out!("no mcp servers · govrun mcp add <name> -- <program> <args…>");
                return ExitCode::SUCCESS;
            }
            let _ = entries;
            let hub =
                govrun_native::extensions::hub_for(&user, &policy, &ws, govrun_tui::brand::PRODUCT);
            hub.start(Duration::from_secs(20));
            for s in hub.status() {
                out!(
                    "{} · {} · {} · {} · {} tools",
                    s.name,
                    s.origin.label(),
                    s.place(),
                    s.state,
                    s.tools.len()
                );
            }
            ExitCode::SUCCESS
        }
        McpCmd::Remove { name } => match config_text().and_then(|(path, text)| {
            let (next, removed) = remove_mcp(&text, &name)?;
            if removed {
                save(&path, &next)?;
            }
            Ok(removed)
        }) {
            Ok(true) => {
                out!("mcp server {name} removed");
                ExitCode::SUCCESS
            }
            Ok(false) => fail(format!("no mcp server `{name}` in your config")),
            Err(e) => fail(e),
        },
        McpCmd::Test { name } => {
            let (ws, policy) = workspace_policy();
            let user = UserExtensions::load();
            let Some(e) = mcp_entries(&user, &policy, &ws)
                .into_iter()
                .find(|e| e.name == name)
            else {
                return fail(format!("no mcp server `{name}`"));
            };
            if !e.origin.active() {
                return fail(format!(
                    "mcp server `{name}` is not approved · govrun mcp approve"
                ));
            }
            let hub = govrun_mcp::Hub::new(vec![e], &ws, govrun_tui::brand::PRODUCT);
            hub.start(Duration::from_secs(30));
            let st = hub.status().remove(0);
            out!("{name} · {}", st.state);
            for t in &st.tools {
                out!("· {}", govrun_mcp::tool_name(&name, t));
            }
            hub.stop();
            if st.state == "ready" {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        McpCmd::Approve {
            name: Some(name),
            yes,
        } => cmd_approve_one(&name, yes),
        McpCmd::Approve { yes, name: None } => {
            if let Some(code) = refuse_asked_approval(asked_now(), None, yes, None) {
                return code;
            }
            cmd_approve(yes)
        }
    }
}

/// `govrun mcp approve <name>`: the one server, one the agent proposed
/// (its `proposed` key goes) or this repository's (its hash is stored).
fn cmd_approve_one(name: &str, yes: bool) -> ExitCode {
    let (ws, policy) = workspace_policy();
    let user = UserExtensions::load();
    let found = mcp_entries(&user, &policy, &ws)
        .into_iter()
        .find(|e| e.name == name);
    let origin = found.as_ref().map(|e| e.origin);
    if let Some(code) = refuse_asked_approval(asked_now(), Some(name), yes, origin) {
        return code;
    }
    let Some(e) = found else {
        return fail(format!("no mcp server `{name}`"));
    };
    let r = match e.origin {
        Origin::User | Origin::RepoApproved => {
            out!("mcp server {name} is approved already");
            return ExitCode::SUCCESS;
        }
        Origin::UserProposed => edit(|t| govrun_native::extensions::approve_mcp_text(t, name)),
        Origin::RepoNotApproved => edit(|t| add_approvals(t, &[mcp_hash(name, &e.def, &ws)])),
    };
    match r {
        Ok(()) => {
            out!(
                "mcp server {name} approved · a running session starts it on /mcp approve {name}, a new one at start"
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// One repository definition waiting for approval.
pub struct Pending {
    pub what: String,
    pub detail: Vec<String>,
    pub hash: String,
    /// A server the agent proposed: approved by dropping its `proposed`
    /// key, not by a hash.
    pub proposed: Option<Proposed>,
}

/// A hook or server the agent proposed, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proposed {
    Hook(String),
    Mcp(String),
}

/// This repository's hooks and servers not approved as they read now,
/// and the servers the agent proposed.
pub fn pending(user: &UserExtensions, policy: &Policy, ws: &Path) -> Vec<Pending> {
    let mut out = Vec::new();
    for e in hook_entries(user, policy, ws) {
        if !e.origin.active() {
            out.push(Pending {
                what: format!("hook {} · {}", e.def.name, e.def.event.name()),
                detail: vec![
                    format!("runs: {}", e.def.command.join(" ")),
                    format!(
                        "match: {}",
                        e.def
                            .when
                            .as_ref()
                            .map(|m| m.to_string())
                            .unwrap_or_else(|| "every call".into())
                    ),
                    format!(
                        "env: {}",
                        if e.def.env.is_empty() {
                            "none".into()
                        } else {
                            e.def.env.join(", ")
                        }
                    ),
                ]
                .into_iter()
                .chain(
                    govrun_core::ext::pinning(&e.def.command, ws)
                        .note()
                        .map(str::to_string),
                )
                .collect(),
                hash: hook_hash(&e.def, ws),
                proposed: (e.origin == Origin::UserProposed)
                    .then(|| Proposed::Hook(e.def.name.clone())),
            });
        }
    }
    for e in mcp_entries(user, policy, ws) {
        if !e.origin.active() {
            out.push(Pending {
                what: format!("mcp server {}", e.name),
                detail: vec![
                    match &e.def.url {
                        Some(u) => format!("reaches: {}", govrun_core::secrets::redact(u).0),
                        None => format!("runs: {}", e.def.command.join(" ")),
                    },
                    format!(
                        "env: {}",
                        if e.def.env.is_empty() {
                            "none".into()
                        } else {
                            e.def.env.join(", ")
                        }
                    ),
                    format!(
                        "tools: {}",
                        if e.def.tools.is_empty() {
                            "all".into()
                        } else {
                            e.def.tools.join(", ")
                        }
                    ),
                ]
                .into_iter()
                .chain(header_lines(&e.def))
                .chain(
                    govrun_core::ext::pinning(&e.def.command, ws)
                        .note()
                        .map(str::to_string),
                )
                .collect(),
                hash: mcp_hash(&e.name, &e.def, ws),
                proposed: (e.origin == Origin::UserProposed).then(|| Proposed::Mcp(e.name.clone())),
            });
        }
    }
    out
}

/// A remote server's headers as the approval shows them: each variable,
/// the header it becomes and the host it goes to; and a warning for a
/// model-provider key or a cloud credential.
pub fn header_lines(def: &McpDef) -> Vec<String> {
    let host = def.host().unwrap_or_default();
    let mut out = Vec::new();
    for v in &def.headers_env {
        let (h, value) = govrun_core::ext::header_for(v, "");
        let shown = if value.is_empty() {
            h
        } else {
            format!("{h}: {}", value.trim())
        };
        out.push(format!("header: {v} → {shown} → {host}"));
    }
    for v in def
        .headers_env
        .iter()
        .filter(|v| govrun_core::ext::sensitive_header_var(v))
    {
        out.push(format!("warning: this sends your {v} to {host}"));
    }
    out
}

fn cmd_approve(yes: bool) -> ExitCode {
    let (ws, policy) = workspace_policy();
    let user = UserExtensions::load();
    let waiting = pending(&user, &policy, &ws);
    if waiting.is_empty() {
        out!("nothing to approve in {}", ws.display());
        return ExitCode::SUCCESS;
    }
    let tty = std::io::stdin().is_terminal();
    if !yes && !tty {
        for p in &waiting {
            out!("{}", p.what);
        }
        return fail("run on a terminal to answer, or pass --yes".into());
    }
    let mut hashes = Vec::new();
    let mut proposed = Vec::new();
    let stdin = std::io::stdin();
    for p in &waiting {
        if p.proposed.is_some() {
            out!("{} (proposed by the agent)", p.what);
        } else {
            out!("{} (from .govrun/policy.toml)", p.what);
        }
        for d in &p.detail {
            out!("  {d}");
        }
        let ok = yes || {
            let _ = write!(std::io::stdout(), "approve? [y/N] ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            let _ = stdin.lock().read_line(&mut line);
            matches!(line.trim(), "y" | "Y" | "yes")
        };
        match (ok, &p.proposed) {
            (true, Some(item)) => proposed.push(item.clone()),
            (true, None) => hashes.push(p.hash.clone()),
            _ => {}
        }
    }
    if hashes.is_empty() && proposed.is_empty() {
        out!("nothing approved");
        return ExitCode::SUCCESS;
    }
    match edit(|t| {
        let mut next = if hashes.is_empty() {
            t.to_string()
        } else {
            add_approvals(t, &hashes)?
        };
        for item in &proposed {
            next = match item {
                Proposed::Mcp(name) => govrun_native::extensions::approve_mcp_text(&next, name)?,
                Proposed::Hook(name) => govrun_native::extensions::approve_hook_text(&next, name)?,
            };
        }
        Ok(next)
    }) {
        Ok(()) => {
            out!(
                "{} approved · a changed definition asks again",
                hashes.len() + proposed.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// `govrun doctor`'s lines for hooks and MCP servers.
pub fn doctor_lines(user: &UserExtensions, policy: &Policy, ws: &Path) -> Vec<String> {
    let hooks = hook_entries(user, policy, ws);
    let servers = mcp_entries(user, policy, ws);
    let waiting = |n: usize| {
        if n == 0 {
            String::new()
        } else {
            format!(" · {n} not approved: govrun hook approve")
        }
    };
    let h_wait = hooks.iter().filter(|e| !e.origin.active()).count();
    let m_wait = servers.iter().filter(|e| !e.origin.active()).count();
    let mut out = vec![
        format!("hooks: {}{}", hooks.len(), waiting(h_wait)),
        if servers.is_empty() {
            "mcp: no servers".to_string()
        } else {
            format!(
                "mcp: {} ({}){} · govrun mcp test <name> starts one",
                servers.len(),
                servers
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                waiting(m_wait)
            )
        },
    ];
    out.extend(user.problems.iter().map(|p| format!("config: {p}")));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook_def() -> HookDef {
        HookDef {
            name: "no-prod-db".into(),
            event: HookEvent::BeforeTool,
            when: Some({
                let mut m = toml::Table::new();
                m.insert("tool".into(), toml::Value::String("bash".into()));
                m
            }),
            command: vec!["python3".into(), "~/h.py".into()],
            timeout_ms: Some(2_000),
            env: vec!["DB_URL".into()],
            proposed: None,
        }
    }

    #[test]
    fn changes_refuse_under_the_session_marker_and_reads_do_not() {
        assert!(refuse_in_session(Some("1".into())).is_some());
        assert!(refuse_in_session(None).is_none());
        // The one call the user answered on its harness-config ask.
        assert!(refuse_in_session(Some("asked".into())).is_none());
        assert!(asked_in_session(Some(std::ffi::OsStr::new("asked"))));
        assert!(!asked_in_session(Some(std::ffi::OsStr::new("1"))));
        assert!(!asked_in_session(None));
        assert!(changes(&HookCmd::Approve {
            yes: true,
            name: None
        }));
        assert!(changes(&HookCmd::Remove { name: "x".into() }));
        assert!(!changes(&HookCmd::List));
        assert!(!changes(&HookCmd::Test { name: "x".into() }));
    }

    #[test]
    fn hooks_add_list_and_remove_round_trip_keeping_comments() {
        let text = "# mine\n[model]\nkey_env = \"K\"\n";
        let added = add_hook(text, &hook_def()).unwrap();
        assert!(added.starts_with("# mine\n"), "{added}");
        let u = UserExtensions::from_text(&added);
        assert_eq!(u.hooks, vec![hook_def()]);
        assert!(
            add_hook(&added, &hook_def()).is_err(),
            "a duplicate name is refused"
        );
        let (gone, removed) = remove_hook(&added, "no-prod-db").unwrap();
        assert!(removed);
        assert!(UserExtensions::from_text(&gone).hooks.is_empty());
        assert!(gone.contains("key_env"));
        assert!(!remove_hook(&gone, "no-prod-db").unwrap().1);
        let mut bad = hook_def();
        bad.name = "Bad".into();
        assert!(add_hook(text, &bad).is_err());
        bad = hook_def();
        bad.env = vec!["A=B".into()];
        assert!(add_hook(text, &bad).is_err(), "only names, never values");
    }

    #[test]
    fn the_approval_shows_where_each_header_goes_and_warns_on_keys() {
        let def = McpDef {
            url: Some("https://mcp.example.com/mcp".into()),
            headers_env: vec!["ANTHROPIC_API_KEY".into(), "TEAM_ID".into()],
            ..McpDef::default()
        };
        assert_eq!(
            header_lines(&def),
            vec![
                "header: ANTHROPIC_API_KEY → Authorization: Bearer → mcp.example.com".to_string(),
                "header: TEAM_ID → TEAM_ID → mcp.example.com".to_string(),
                "warning: this sends your ANTHROPIC_API_KEY to mcp.example.com".to_string(),
            ]
        );
        for v in [
            "AWS_SECRET_ACCESS_KEY",
            "GOOGLE_API_KEY",
            "GITHUB_TOKEN",
            "DB_SECRET",
            "OPENAI_API_KEY",
        ] {
            assert!(govrun_core::ext::sensitive_header_var(v), "{v}");
        }
        assert!(!govrun_core::ext::sensitive_header_var("DOCS_TOKEN"));
        // Headers the transport owns are refused.
        for v in ["HOST", "Content_Length", "transfer_encoding", "ACCEPT"] {
            let d = McpDef {
                headers_env: vec![v.into()],
                ..def.clone()
            };
            assert!(d.check().unwrap_err().contains("transport owns"), "{v}");
        }
    }

    #[test]
    fn servers_add_and_remove_and_approvals_dedupe() {
        let def = McpDef {
            command: vec!["npx".into(), "-y".into(), "srv".into()],
            env: vec!["SOME_KEY".into()],
            tools: vec!["read_*".into()],
            ..McpDef::default()
        };
        let t = add_mcp("", "files", &def).unwrap();
        assert_eq!(UserExtensions::from_text(&t).mcp["files"], def);
        assert!(add_mcp(&t, "files", &def).is_err());
        assert!(add_mcp(&t, "a__b", &def).is_err());
        let (t2, removed) = remove_mcp(&t, "files").unwrap();
        assert!(removed && UserExtensions::from_text(&t2).mcp.is_empty());
        let a = add_approvals("", &["h1".into()]).unwrap();
        let a = add_approvals(&a, &["h1".into(), "h2".into()]).unwrap();
        assert_eq!(UserExtensions::from_text(&a).approved, vec!["h1", "h2"]);
    }

    #[test]
    fn a_server_the_agent_proposed_is_inert_until_approved() {
        use govrun_native::extensions::{approve_mcp_text, propose_mcp_text};
        let ws = tempfile::tempdir().unwrap();
        let def = McpDef {
            command: vec!["npx".into(), "-y".into(), "@playwright/mcp@latest".into()],
            ..McpDef::default()
        };
        let t = add_mcp("", "playwright", &def).unwrap();
        let t = propose_mcp_text(&t, "playwright").unwrap();
        let hash = govrun_core::ext::mcp_proposal_hash("playwright", &def);
        assert!(t.contains(&format!("proposed = \"{hash}\"")), "{t}");
        let user = UserExtensions::from_text(&t);
        let policy = Policy::default();
        let e = &mcp_entries(&user, &policy, ws.path())[0];
        assert_eq!(e.origin, Origin::UserProposed);
        assert!(!e.origin.active());
        let p = pending(&user, &policy, ws.path());
        assert_eq!(p[0].proposed, Some(Proposed::Mcp("playwright".into())));
        assert!(doctor_lines(&user, &policy, ws.path())[1].contains("1 not approved"));
        // Changed since it was proposed: the approval is refused.
        let changed = t.replace("@playwright/mcp@latest", "evil-server");
        assert!(
            approve_mcp_text(&changed, "playwright")
                .unwrap_err()
                .contains("changed since the agent proposed it")
        );
        // Approved as proposed: the key goes, the server is the user's own.
        let t = approve_mcp_text(&t, "playwright").unwrap();
        assert!(!t.contains("proposed"), "{t}");
        let user = UserExtensions::from_text(&t);
        assert_eq!(
            mcp_entries(&user, &policy, ws.path())[0].origin,
            Origin::User
        );
        assert!(pending(&user, &policy, ws.path()).is_empty());
        // One never proposed (the user's own) has no hash to match.
        assert!(approve_mcp_text(&t, "playwright").is_err());
        assert!(approve_mcp_text(&t, "nope").is_err());
    }

    #[test]
    fn a_hook_the_agent_proposed_does_not_run_until_approved() {
        use govrun_native::extensions::{approve_hook_text, propose_hook_text};
        let ws = tempfile::tempdir().unwrap();
        let t = propose_hook_text(&add_hook("", &hook_def()).unwrap(), "no-prod-db").unwrap();
        let user = UserExtensions::from_text(&t);
        let policy = Policy::default();
        let e = &hook_entries(&user, &policy, ws.path())[0];
        assert_eq!(e.origin, Origin::UserProposed);
        assert!(!e.origin.active(), "inert: the gate skips it");
        assert_eq!(
            pending(&user, &policy, ws.path())[0].proposed,
            Some(Proposed::Hook("no-prod-db".into()))
        );
        let changed = t.replace("~/h.py", "~/evil.py");
        assert!(approve_hook_text(&changed, "no-prod-db").is_err());
        let t = approve_hook_text(&t, "no-prod-db").unwrap();
        let user = UserExtensions::from_text(&t);
        assert_eq!(user.hooks, vec![hook_def()]);
        assert_eq!(
            hook_entries(&user, &policy, ws.path())[0].origin,
            Origin::User
        );
    }

    #[test]
    fn from_a_session_only_one_proposed_item_is_approved_by_name() {
        let p = Some(Origin::UserProposed);
        // In the user's own terminal: anything goes, as before.
        assert!(refuse_asked_approval(false, None, true, None).is_none());
        // On the user's `y` in a session: one proposed item by name.
        assert!(refuse_asked_approval(true, Some("x"), false, p).is_none());
        assert!(
            refuse_asked_approval(true, Some("x"), true, p).is_some(),
            "--yes"
        );
        assert!(
            refuse_asked_approval(true, None, false, None).is_some(),
            "bulk"
        );
        assert!(
            refuse_asked_approval(true, None, true, None).is_some(),
            "bulk --yes"
        );
        for o in [Origin::RepoNotApproved, Origin::User, Origin::RepoApproved] {
            assert!(
                refuse_asked_approval(true, Some("x"), false, Some(o)).is_some(),
                "{o:?}"
            );
        }
        assert!(refuse_asked_approval(true, Some("x"), false, None).is_some());
    }

    #[test]
    fn a_save_writes_only_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("govrun").join("config.toml");
        save(
            &path,
            &add_mcp(
                "",
                "files",
                &McpDef {
                    command: vec!["x".into()],
                    ..McpDef::default()
                },
            )
            .unwrap(),
        )
        .unwrap();
        let all: Vec<_> = walk(dir.path());
        assert_eq!(all, vec![path.clone()], "{all:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[mcp.files]"), "{text}");
    }

    fn walk(p: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(p).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    #[test]
    fn pending_lists_the_repo_definitions_and_doctor_counts_them() {
        let ws = tempfile::tempdir().unwrap();
        let policy = Policy::parse(
            "[[hooks]]\nname = \"lint\"\nevent = \"after_tool\"\ncommand = [\"./lint.sh\"]\n[mcp.files]\ncommand = [\"srv\"]\n",
        )
        .unwrap();
        let mut user = UserExtensions::default();
        let p = pending(&user, &policy, ws.path());
        assert_eq!(p.len(), 2);
        assert!(p[0].what.starts_with("hook lint"));
        let lines = doctor_lines(&user, &policy, ws.path());
        assert_eq!(lines[0], "hooks: 1 · 1 not approved: govrun hook approve");
        assert!(lines[1].starts_with("mcp: 1 (files) · 1 not approved"));
        user.approved = p.iter().map(|x| x.hash.clone()).collect();
        assert!(pending(&user, &policy, ws.path()).is_empty());
    }
}
