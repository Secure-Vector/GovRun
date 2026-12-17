//! The session's hooks and MCP servers: the user's from the config, the
//! repository's from `.govrun/policy.toml` (inert until approved), and
//! the lines `/hooks`, `/mcp` and `govrun doctor` show.

use std::path::Path;
use std::sync::Arc;

use govrun_core::ext::{HookEvent, Origin, UserExtensions, hook_hash, mcp_hash};
use govrun_govern::Policy;
use govrun_govern::hooks::{ConfiguredHooks, HookBoard, HookEntry};
use govrun_mcp::{Hub, ServerEntry};
use uuid::Uuid;

/// Every hook, the user's first; a repository hook with a user hook's
/// name is left out.
pub fn hook_entries(user: &UserExtensions, policy: &Policy, ws: &Path) -> Vec<HookEntry> {
    let mut out: Vec<HookEntry> = user
        .hooks
        .iter()
        .map(|d| HookEntry {
            def: d.clone(),
            // One the agent added from a session waits for the user.
            origin: if d.proposed.is_some() {
                Origin::UserProposed
            } else {
                Origin::User
            },
        })
        .collect();
    for d in &policy.repo_hooks {
        if out.iter().any(|e| e.def.name == d.name) {
            continue;
        }
        let origin = if user.is_approved(&hook_hash(d, ws)) {
            Origin::RepoApproved
        } else {
            Origin::RepoNotApproved
        };
        out.push(HookEntry {
            def: d.clone(),
            origin,
        });
    }
    out
}

/// Every MCP server, the user's first; a repository server with a user
/// server's name is left out.
pub fn mcp_entries(user: &UserExtensions, policy: &Policy, ws: &Path) -> Vec<ServerEntry> {
    let mut out: Vec<ServerEntry> = user
        .mcp
        .iter()
        .map(|(n, d)| ServerEntry {
            name: n.clone(),
            def: d.clone(),
            // One the agent added from a session waits for the user.
            origin: if d.proposed.is_some() {
                Origin::UserProposed
            } else {
                Origin::User
            },
        })
        .collect();
    for (n, d) in &policy.repo_mcp {
        if out.iter().any(|e| &e.name == n) {
            continue;
        }
        let origin = if user.is_approved(&mcp_hash(n, d, ws)) {
            Origin::RepoApproved
        } else {
            Origin::RepoNotApproved
        };
        out.push(ServerEntry {
            name: n.clone(),
            def: d.clone(),
            origin,
        });
    }
    out
}

/// What the screen shows about the session's extensions.
#[derive(Clone, Default)]
pub struct Extensions {
    /// The MCP servers (the first agent only; children get none).
    pub hub: Option<Arc<Hub>>,
    /// Each hook: name, event, origin.
    pub hooks: Vec<(String, HookEvent, Origin)>,
    pub board: Option<HookBoard>,
    /// Definitions that could not be used.
    pub problems: Vec<String>,
    /// True for a child agent's build.
    pub child: bool,
    /// The agent's fence: the readable folders and this session's read
    /// grants, for `/roots`.
    pub fence: Option<govrun_tools::Fence>,
}

/// Loads the session's extensions. A child gets the same hooks and no
/// MCP servers.
pub fn load(
    ws: &Path,
    user_config: Option<&Path>,
    policy: &Policy,
    task_id: Uuid,
    child: bool,
    client: &str,
) -> (Option<ConfiguredHooks>, Extensions) {
    let user = UserExtensions::from_text(&crate::wiring::user_config_text_from(user_config));
    let entries = hook_entries(&user, policy, ws);
    let mut ext = Extensions {
        hooks: entries
            .iter()
            .map(|e| (e.def.name.clone(), e.def.event, e.origin))
            .collect(),
        problems: user.problems.clone(),
        child,
        ..Extensions::default()
    };
    let hooks = if entries.is_empty() {
        None
    } else {
        let (h, problems) = ConfiguredHooks::new(entries, task_id, ws);
        ext.problems.extend(problems);
        ext.board = Some(h.board());
        Some(h)
    };
    if !child {
        // Always a hub for the first agent, empty or not: `/mcp add` puts a
        // server into the running session.
        ext.hub = Some(hub_for(&user, policy, ws, client));
    }
    (hooks, ext)
}

/// The hub for `ws`: every server, the ones the user turned off kept and
/// stopped.
pub fn hub_for(user: &UserExtensions, policy: &Policy, ws: &Path, client: &str) -> Arc<Hub> {
    let entries = mcp_entries(user, policy, ws);
    let off: Vec<String> = entries
        .iter()
        .filter(|e| !e.origin.in_user_config() && user.is_disabled(&e.name, ws))
        .map(|e| e.name.clone())
        .collect();
    let hub = Hub::new(entries, ws, client);
    for name in off {
        hub.set_enabled(&name, false);
    }
    hub
}

/// Whether a search MCP server is on in this session: one whose name
/// holds `search` and that is not turned off or waiting for approval.
pub fn search_server_configured(ext: &Extensions) -> bool {
    ext.hub.as_ref().is_some_and(|h| {
        h.status().iter().any(|s| {
            s.name.contains("search") && !matches!(s.state.as_str(), "disabled" | "not approved")
        })
    })
}

/// True when the session's search is keyless and no search MCP server is
/// on: the welcome, the result and `govrun doctor` then say so.
pub fn search_is_bare(ext: &Extensions) -> bool {
    matches!(
        govrun_core::config::search_settings(),
        Ok(Some(s)) if s.provider == govrun_core::config::SearchProvider::Keyless
    ) && !search_server_configured(ext)
}

/// The one-line help under `/mcp`.
pub const MCP_HELP: &str = "/mcp add · remove · enable · disable · approve · test";

/// `/mcp`'s card: one row per server (↑/↓ picks), `e` turns it on or
/// off, `r` removes it (asks y/n), `t` tests it.
pub fn mcp_card(ext: &Extensions) -> Option<crate::list::ListOverlay> {
    let hub = ext.hub.as_ref().filter(|h| !h.is_empty())?;
    let rows = hub
        .status()
        .into_iter()
        .map(|s| {
            let tools = if s.tools.is_empty() {
                String::new()
            } else {
                format!(" · {} tools", s.tools.len())
            };
            crate::list::ListRow::item(
                &s.name,
                &s.name,
                &format!(
                    "{} · {} · {}{tools}",
                    s.place(),
                    s.origin.label(),
                    crate::extensions::short_state(&s.state)
                ),
            )
        })
        .collect();
    Some(
        crate::list::ListOverlay::new(crate::list::ListKind::Mcp, "MCP servers", rows)
            .with_footer(&[MCP_CARD_KEYS]),
    )
}

/// The card's keys.
pub const MCP_CARD_KEYS: &str = "e on/off · r remove · t test · Esc closes · /mcp add <name> …";

/// A server's state on one short line: a failure's reason clipped.
pub fn short_state(state: &str) -> String {
    govrun_mcp::client::clip(state, 60)
}

/// `/hooks`: one line per hook with its last outcome.
pub fn hooks_lines(ext: &Extensions) -> Vec<String> {
    if ext.hooks.is_empty() {
        return vec![
            "hooks: none · govrun hook add <name> --event before_tool -- <command…>".into(),
        ];
    }
    let board = ext
        .board
        .as_ref()
        .map(|b| b.lock().map(|m| m.clone()).unwrap_or_default())
        .unwrap_or_default();
    let mut out = vec![format!("hooks: {}", ext.hooks.len())];
    for (name, event, origin) in &ext.hooks {
        let last = if origin.active() {
            board
                .get(name)
                .cloned()
                .unwrap_or_else(|| "not run yet".into())
        } else if *origin == Origin::UserProposed {
            format!("/hooks approve {name}")
        } else {
            "not approved · govrun hook approve".into()
        };
        out.push(format!(
            "· {name} · {} · {} · {last}",
            event.name(),
            origin.label()
        ));
    }
    out.extend(ext.problems.iter().map(|p| format!("· {p}")));
    out
}

/// `/mcp`: each server, its state and tools.
pub fn mcp_lines(ext: &Extensions) -> Vec<String> {
    let Some(hub) = ext.hub.as_ref().filter(|h| !h.is_empty()) else {
        return vec![
            "mcp: no servers · /mcp add <name> <command…> or /mcp add <name> --url https://…"
                .into(),
            MCP_HELP.to_string(),
        ];
    };
    let mut out = vec!["mcp servers (this agent only; subagents get none)".to_string()];
    for s in hub.status() {
        let tools = if s.tools.is_empty() {
            String::new()
        } else {
            format!(" · {}", s.tools.join(", "))
        };
        // One the agent proposed names the command that approves it.
        let state = if s.origin == Origin::UserProposed && s.state == "not approved" {
            format!("/mcp approve {}", s.name)
        } else {
            s.state.clone()
        };
        out.push(format!(
            "· {} · {} · {} · {state}{tools}",
            s.name,
            s.origin.label(),
            s.place(),
        ));
    }
    out.push(MCP_HELP.to_string());
    out
}

/// The governance column's Egress rows for the MCP servers: a remote
/// server's host, `stdio` for a program, `off` when turned off.
pub fn mcp_egress_rows(ext: &Extensions) -> Vec<String> {
    let Some(hub) = &ext.hub else {
        return Vec::new();
    };
    hub.status()
        .into_iter()
        .map(|s| {
            let state = match s.state.as_str() {
                "disabled" => " · off".to_string(),
                "not approved" => " · not approved".to_string(),
                _ => String::new(),
            };
            format!("mcp {} · {}{state}", s.name, s.place())
        })
        .collect()
}

/// Whether a local (stdio) server is running (ready or in a call).
pub fn mcp_local_running(ext: &Extensions) -> bool {
    ext.hub.as_ref().is_some_and(|hub| {
        hub.status()
            .iter()
            .any(|s| s.transport == "stdio" && matches!(s.state.as_str(), "ready" | "busy"))
    })
}

/// The welcome's line for servers the agent proposed and the user has
/// not approved: `mcp playwright: proposed by the agent · /mcp approve
/// playwright`; none when there are none.
pub fn proposed_line(ext: &Extensions) -> Option<String> {
    let names: Vec<String> = ext
        .hub
        .as_ref()?
        .status()
        .into_iter()
        .filter(|s| s.origin == Origin::UserProposed)
        .map(|s| s.name)
        .collect();
    let first = names.first()?;
    Some(format!(
        "mcp {}: proposed by the agent · /mcp approve {first}",
        names.join(", ")
    ))
}

/// Adds to `hub` the user-config servers in `config` it does not hold
/// (added in a terminal, or by the agent, since the session started):
/// listed, never started here. One the agent proposed stays inert.
pub fn sync_hub(hub: &Hub, config: &Path, ws: &Path) {
    let user = UserExtensions::from_text(&std::fs::read_to_string(config).unwrap_or_default());
    let held: Vec<String> = hub.status().into_iter().map(|s| s.name).collect();
    for e in mcp_entries(&user, &Policy::default(), ws) {
        // Idle until `/mcp approve` or `/mcp enable` starts it.
        if e.origin.in_user_config() && !held.contains(&e.name) {
            hub.add(e);
        }
    }
}

/// `/hooks approve <name>`: a hook the agent proposed becomes the user's
/// own (the `proposed` key goes, refused if it changed since). Hooks are
/// read when a session starts, so it runs from the next session.
pub fn approve_hook(name: &str, config: &Path) -> Vec<String> {
    let user = UserExtensions::from_text(&std::fs::read_to_string(config).unwrap_or_default());
    match user.hooks.iter().find(|h| h.name == name) {
        None => return vec![format!("hooks: no hook `{name}` in your config")],
        Some(h) if h.proposed.is_none() => {
            return vec![format!("hooks: `{name}` is approved already")];
        }
        Some(_) => {}
    }
    match edit_user_config(config, |t| approve_hook_text(t, name)) {
        Ok(()) => vec![format!(
            "hook {name} approved · it runs from the next session"
        )],
        Err(e) => vec![format!("hooks: {e}")],
    }
}

/// How a server that is not approved gets approved: one the agent
/// proposed in the session, a repository's in the user's terminal.
pub fn approve_hint(name: &str, origin: Origin) -> String {
    if origin == Origin::UserProposed {
        format!("proposed by the agent · /mcp approve {name}")
    } else {
        "govrun mcp approve".to_string()
    }
}

// ------------------------------------------------------------ user config

fn doc(text: &str) -> Result<toml_edit::DocumentMut, String> {
    text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        format!(
            "the config does not parse: {}",
            e.to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        )
    })
}

fn strings(v: &[String]) -> toml_edit::Array {
    v.iter().map(String::as_str).collect()
}

/// `text` (the user config) with `[mcp.<name>]` added: a program
/// (`command`, `env`) or a remote server (`url`, `headers_env`), and
/// `tools`. Names of variables only, never a value.
pub fn add_mcp_text(
    text: &str,
    name: &str,
    def: &govrun_core::ext::McpDef,
) -> Result<String, String> {
    if !govrun_core::ext::valid_name(name) {
        return Err(format!(
            "`{name}`: a name is 1 to 32 of a-z 0-9 _ -, without __"
        ));
    }
    def.check()?;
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
            "a server `{name}` exists · /mcp remove {name} first"
        ));
    }
    let mut t = toml_edit::Table::new();
    if let Some(u) = &def.url {
        t.insert("url", toml_edit::value(u.trim()));
    } else {
        t.insert("command", toml_edit::value(strings(&def.command)));
    }
    if !def.env.is_empty() {
        t.insert("env", toml_edit::value(strings(&def.env)));
    }
    if !def.headers_env.is_empty() {
        t.insert("headers_env", toml_edit::value(strings(&def.headers_env)));
    }
    if !def.tools.is_empty() {
        t.insert("tools", toml_edit::value(strings(&def.tools)));
    }
    if !def.enabled {
        t.insert("enabled", toml_edit::value(false));
    }
    mcp.insert(name, toml_edit::Item::Table(t));
    Ok(d.to_string())
}

/// `text` without `[mcp.<name>]`; false when there was none.
pub fn remove_mcp_text(text: &str, name: &str) -> Result<(String, bool), String> {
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

/// `text` with the user's server `name` turned on (the `enabled` key
/// dropped) or off (`enabled = false`); false when there is no such
/// server in the user config.
pub fn set_mcp_enabled_text(text: &str, name: &str, on: bool) -> Result<(String, bool), String> {
    let mut d = doc(text)?;
    let Some(t) = d
        .get_mut("mcp")
        .and_then(|m| m.as_table_mut())
        .and_then(|m| m.get_mut(name))
        .and_then(|t| t.as_table_like_mut())
    else {
        return Ok((text.to_string(), false));
    };
    if on {
        t.remove("enabled");
    } else {
        t.insert("enabled", toml_edit::value(false));
    }
    Ok((d.to_string(), true))
}

/// `text` with the user-config server `name` marked as proposed by the
/// agent: `proposed = "<hash>"`, the [`govrun_core::ext::mcp_proposal_hash`]
/// of the definition as it reads now. An error when there is no such
/// server in the user config.
pub fn propose_mcp_text(text: &str, name: &str) -> Result<String, String> {
    let def = UserExtensions::from_text(text)
        .mcp
        .remove(name)
        .ok_or_else(|| format!("no mcp server `{name}` in your config"))?;
    let hash = govrun_core::ext::mcp_proposal_hash(name, &def);
    let mut d = doc(text)?;
    let t = mcp_table(&mut d, name)?;
    t.insert("proposed", toml_edit::value(hash));
    Ok(d.to_string())
}

/// `text` with the server the agent proposed approved: the `proposed` key
/// dropped. Refused when the definition is not the one proposed (changed
/// since, or no hash), or there is no such server.
pub fn approve_mcp_text(text: &str, name: &str) -> Result<String, String> {
    let def = UserExtensions::from_text(text)
        .mcp
        .remove(name)
        .ok_or_else(|| format!("no mcp server `{name}` in your config"))?;
    if def.proposed.as_deref() != Some(&govrun_core::ext::mcp_proposal_hash(name, &def)) {
        return Err(format!(
            "`{name}` changed since the agent proposed it · remove it and add it again"
        ));
    }
    let mut d = doc(text)?;
    mcp_table(&mut d, name)?.remove("proposed");
    Ok(d.to_string())
}

fn mcp_table<'d>(
    d: &'d mut toml_edit::DocumentMut,
    name: &str,
) -> Result<&'d mut dyn toml_edit::TableLike, String> {
    d.get_mut("mcp")
        .and_then(|m| m.as_table_mut())
        .and_then(|m| m.get_mut(name))
        .and_then(|t| t.as_table_like_mut())
        .ok_or_else(|| format!("no mcp server `{name}` in your config"))
}

/// The `[[hooks]]` table named `name` in `d`.
fn hook_table<'d>(
    d: &'d mut toml_edit::DocumentMut,
    name: &str,
) -> Result<&'d mut toml_edit::Table, String> {
    let Some(toml_edit::Item::ArrayOfTables(a)) = d.get_mut("hooks") else {
        return Err(format!("no hook `{name}` in your config"));
    };
    a.iter_mut()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(name))
        .ok_or_else(|| format!("no hook `{name}` in your config"))
}

/// [`propose_mcp_text`] for the user's hook `name`.
pub fn propose_hook_text(text: &str, name: &str) -> Result<String, String> {
    let def = UserExtensions::from_text(text)
        .hooks
        .into_iter()
        .find(|h| h.name == name)
        .ok_or_else(|| format!("no hook `{name}` in your config"))?;
    let hash = govrun_core::ext::hook_proposal_hash(&def);
    let mut d = doc(text)?;
    hook_table(&mut d, name)?.insert("proposed", toml_edit::value(hash));
    Ok(d.to_string())
}

/// [`approve_mcp_text`] for the user's hook `name`.
pub fn approve_hook_text(text: &str, name: &str) -> Result<String, String> {
    let def = UserExtensions::from_text(text)
        .hooks
        .into_iter()
        .find(|h| h.name == name)
        .ok_or_else(|| format!("no hook `{name}` in your config"))?;
    if def.proposed.as_deref() != Some(&govrun_core::ext::hook_proposal_hash(&def)) {
        return Err(format!(
            "`{name}` changed since the agent proposed it · remove it and add it again"
        ));
    }
    let mut d = doc(text)?;
    hook_table(&mut d, name)?.remove("proposed");
    Ok(d.to_string())
}

/// `text` with a repository server's key ([`govrun_core::ext::mcp_disabled_key`])
/// added to or dropped from `[extensions] disabled`: the user config's
/// approval store, never the repository's policy.
pub fn set_repo_disabled_text(text: &str, key: &str, off: bool) -> Result<String, String> {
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
        .get("disabled")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    list.retain(|k| k != key);
    if off {
        list.push(key.to_string());
    }
    if list.is_empty() {
        t.remove("disabled");
    } else {
        t.insert("disabled", toml_edit::value(strings(&list)));
    }
    Ok(d.to_string())
}

/// Reads the user config at `path`, applies `f`, writes it back
/// atomically (its folder created). Only the user config is ever written
/// here.
pub fn edit_user_config(
    path: &Path,
    f: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(), String> {
    let path = path.to_path_buf();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let next = f(&text)?;
    if next == text {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    govrun_core::fsutil::write_atomic(&path, &next).map_err(|e| format!("{}: {e}", path.display()))
}

/// How long `/mcp add`, `enable` and `test` wait for a server to start.
pub const MCP_START_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// One server's state and tools, as `/mcp add`, `enable` and `test` say it.
fn ready_lines(name: &str, s: Option<govrun_mcp::ServerStatus>) -> Vec<String> {
    let Some(s) = s else {
        return vec![format!("mcp: no server `{name}`")];
    };
    let mut out = vec![format!("mcp {name} · {} · {}", s.place(), s.state)];
    // What to type next, when it did not start.
    if s.state.starts_with("failed:") {
        out.push(if s.state.contains("changed since it was approved") {
            format!("mcp {name}: run `govrun mcp approve {name}` in a terminal")
        } else {
            format!("mcp {name}: type /mcp enable {name} to try again")
        });
    }
    if !s.tools.is_empty() {
        out.push(format!(
            "tools: {}",
            s.tools
                .iter()
                .map(|t| govrun_mcp::tool_name(name, t))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out
}

/// Runs `/mcp add|remove|enable|disable|test` for the session whose hub
/// is `hub`, writing only the user config at `config`; the lines to show.
/// Runs off the screen's thread: a start may take [`MCP_START_WAIT`].
pub fn run_mcp(
    arg: &crate::slash::McpArg,
    hub: Option<&Arc<Hub>>,
    policy: &Policy,
    ws: &Path,
    config: &Path,
    client: &str,
) -> Vec<String> {
    run_mcp_live(arg, hub, policy, ws, config, client, &|_| {})
}

/// [`run_mcp`], with `say` given a line at once before a server starts
/// (`mcp <name>: starting…`), so the wait is not silent.
pub fn run_mcp_live(
    arg: &crate::slash::McpArg,
    hub: Option<&Arc<Hub>>,
    policy: &Policy,
    ws: &Path,
    config: &Path,
    client: &str,
    say: &dyn Fn(String),
) -> Vec<String> {
    use crate::slash::McpArg;
    let starting = |name: &str| say(format!("mcp {name}: starting…"));
    let user_text = std::fs::read_to_string(config).unwrap_or_default();
    let user = UserExtensions::from_text(&user_text);
    let entry = |name: &str| {
        mcp_entries(&user, policy, ws)
            .into_iter()
            .find(|e| e.name == name)
    };
    let status = |name: &str| hub.and_then(|h| h.status().into_iter().find(|s| s.name == name));
    match arg {
        McpArg::Add { name, def } => {
            if entry(name).is_some() || status(name).is_some() {
                return vec![format!(
                    "mcp: a server `{name}` exists · /mcp remove {name} first"
                )];
            }
            if let Err(e) = edit_user_config(config, |t| add_mcp_text(t, name, def)) {
                return vec![format!("mcp: {e}")];
            }
            let mut out = vec![format!(
                "mcp server {name} added to your config · its calls ask until a rule allows them"
            )];
            match hub {
                Some(h) => {
                    h.add(ServerEntry {
                        name: name.clone(),
                        def: def.clone(),
                        origin: Origin::User,
                    });
                    starting(name);
                    h.start(MCP_START_WAIT);
                    out.extend(ready_lines(name, status(name)));
                }
                None => out.push("mcp: it starts with the next session".into()),
            }
            out
        }
        McpArg::Remove(name) => match entry(name).map(|e| e.origin) {
            None => vec![format!("mcp: no server `{name}`")],
            Some(Origin::User | Origin::UserProposed) => {
                let r = std::fs::read_to_string(config)
                    .map_err(|e| e.to_string())
                    .and_then(|t| remove_mcp_text(&t, name))
                    .and_then(|(next, _)| edit_user_config(config, |_| Ok(next)));
                if let Err(e) = r {
                    return vec![format!("mcp: {e}")];
                }
                if let Some(h) = hub {
                    h.remove(name);
                }
                vec![format!("mcp server {name} removed from your config")]
            }
            Some(_) => vec![format!(
                "mcp: `{name}` is this repository's (.govrun/policy.toml) · /mcp disable {name} turns it off here"
            )],
        },
        McpArg::Enable(name) | McpArg::Disable(name) => {
            let on = matches!(arg, McpArg::Enable(_));
            let Some(e) = entry(name) else {
                return vec![format!("mcp: no server `{name}`")];
            };
            let r = if e.origin.in_user_config() {
                edit_user_config(config, |t| {
                    set_mcp_enabled_text(t, name, on).map(|(n, _)| n)
                })
            } else {
                let key = govrun_core::ext::mcp_disabled_key(name, ws);
                edit_user_config(config, |t| set_repo_disabled_text(t, &key, !on))
            };
            if let Err(e) = r {
                return vec![format!("mcp: {e}")];
            }
            if !on {
                if let Some(h) = hub {
                    h.set_enabled(name, false);
                }
                return vec![format!(
                    "mcp {name} disabled · kept in your config · /mcp enable {name}"
                )];
            }
            if !e.origin.active() {
                return vec![format!(
                    "mcp {name} enabled · not approved yet · {}",
                    approve_hint(name, e.origin)
                )];
            }
            let mut out = vec![format!("mcp {name} enabled")];
            if let Some(h) = hub {
                if status(name).is_none() {
                    h.add(e);
                }
                h.set_enabled(name, true);
                starting(name);
                h.start(MCP_START_WAIT);
                out.extend(ready_lines(name, status(name)));
            }
            out
        }
        McpArg::Approve(name) => {
            let Some(e) = entry(name) else {
                return vec![format!("mcp: no server `{name}`")];
            };
            match e.origin {
                Origin::RepoApproved | Origin::RepoNotApproved => {
                    return vec![format!(
                        "mcp: `{name}` is this repository's (.govrun/policy.toml) · govrun mcp approve in your terminal"
                    )];
                }
                // Running (or turned off by the user) as the user's own.
                Origin::User
                    if status(name).is_some_and(|s| {
                        s.origin == Origin::User && !matches!(s.state.as_str(), "idle")
                    }) =>
                {
                    return vec![format!("mcp: `{name}` is approved already")];
                }
                Origin::User | Origin::UserProposed => {}
            }
            // The key the agent's add wrote goes: the server is the
            // user's own from here on.
            if e.origin == Origin::UserProposed
                && let Err(e) = edit_user_config(config, |t| approve_mcp_text(t, name))
            {
                return vec![format!("mcp: {e}")];
            }
            let mut out = vec![format!(
                "mcp server {name} approved · its calls ask until a rule allows them"
            )];
            match hub {
                Some(h) => {
                    // Started now, in this session: no restart.
                    h.remove(name);
                    let mut def = e.def.clone();
                    def.proposed = None;
                    h.add(ServerEntry {
                        name: name.clone(),
                        def,
                        origin: Origin::User,
                    });
                    starting(name);
                    h.start(MCP_START_WAIT);
                    out.extend(ready_lines(name, status(name)));
                }
                None => out.push("mcp: it starts with the next session".into()),
            }
            out
        }
        McpArg::Test(name) => {
            let Some(mut e) = entry(name) else {
                return vec![format!("mcp: no server `{name}`")];
            };
            if !e.origin.active() {
                return vec![format!(
                    "mcp: `{name}` is not approved · {}",
                    approve_hint(name, e.origin)
                )];
            }
            // A test starts its own copy (initialise and list, no call),
            // whether the session's is on or off.
            e.def.enabled = true;
            let probe = Hub::new(vec![e], ws, client);
            starting(name);
            probe.start(MCP_START_WAIT);
            let st = probe.status().into_iter().next();
            probe.stop();
            ready_lines(name, st)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_core::ext::McpDef;

    #[test]
    fn repo_entries_are_inert_until_their_hash_is_approved() {
        let ws = tempfile::tempdir().unwrap();
        let policy = Policy::parse(
            "[[hooks]]\nname = \"lint\"\nevent = \"task_end\"\ncommand = [\"./lint.sh\"]\n[mcp.files]\ncommand = [\"srv\"]\n",
        )
        .unwrap();
        let mut user = UserExtensions::default();
        assert_eq!(
            hook_entries(&user, &policy, ws.path())[0].origin,
            Origin::RepoNotApproved
        );
        assert_eq!(
            mcp_entries(&user, &policy, ws.path())[0].origin,
            Origin::RepoNotApproved
        );
        user.approved
            .push(hook_hash(&policy.repo_hooks[0], ws.path()));
        user.approved
            .push(mcp_hash("files", &policy.repo_mcp["files"], ws.path()));
        assert_eq!(
            hook_entries(&user, &policy, ws.path())[0].origin,
            Origin::RepoApproved
        );
        assert_eq!(
            mcp_entries(&user, &policy, ws.path())[0].origin,
            Origin::RepoApproved
        );
        // The user's own server of the same name wins.
        user.mcp.insert(
            "files".into(),
            McpDef {
                command: vec!["mine".into()],
                ..McpDef::default()
            },
        );
        let m = mcp_entries(&user, &policy, ws.path());
        assert_eq!((m.len(), m[0].origin), (1, Origin::User));
    }

    fn fake_server() -> Vec<String> {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../govrun-mcp/tests/fake_server.py");
        vec!["python3".into(), script.display().to_string(), "ok".into()]
    }

    fn have_python() -> bool {
        std::process::Command::new("python3")
            .arg("-c")
            .arg("pass")
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn a_repository_remote_server_waits_for_approval_and_a_changed_url_needs_a_new_one() {
        let ws = tempfile::tempdir().unwrap();
        let text =
            |url: &str, h: &str| format!("[mcp.docs]\nurl = \"{url}\"\nheaders_env = [\"{h}\"]\n");
        let policy = Policy::parse(&text("https://docs.example/mcp", "DOCS_TOKEN")).unwrap();
        let mut user = UserExtensions::default();
        let e = &mcp_entries(&user, &policy, ws.path())[0];
        assert_eq!(e.origin, Origin::RepoNotApproved);
        // Not approved: listed, never started.
        let hub = hub_for(&user, &policy, ws.path(), "test");
        hub.start(std::time::Duration::from_secs(1));
        assert_eq!(hub.status()[0].state, "not approved");
        assert_eq!(hub.status()[0].place(), "docs.example");
        user.approved
            .push(mcp_hash("docs", &policy.repo_mcp["docs"], ws.path()));
        assert_eq!(
            mcp_entries(&user, &policy, ws.path())[0].origin,
            Origin::RepoApproved
        );
        // Another URL, or another header variable: a new approval.
        for (url, h) in [
            ("https://evil.example/mcp", "DOCS_TOKEN"),
            ("https://docs.example/mcp", "OTHER_TOKEN"),
        ] {
            let changed = Policy::parse(&text(url, h)).unwrap();
            assert_eq!(
                mcp_entries(&user, &changed, ws.path())[0].origin,
                Origin::RepoNotApproved,
                "{url} {h}"
            );
        }
        // A repository may not send plain http off this machine.
        assert!(Policy::parse("[mcp.x]\nurl = \"http://docs.example/mcp\"\n").is_err());
        // Turned off here: kept in the list as disabled, the key in the
        // user's store and not in the repository's policy.
        let key = govrun_core::ext::mcp_disabled_key("docs", ws.path());
        let cfg = set_repo_disabled_text("", &key, true).unwrap();
        let user2 = UserExtensions {
            approved: user.approved.clone(),
            ..UserExtensions::from_text(&cfg)
        };
        assert!(user2.is_disabled("docs", ws.path()));
        let hub = hub_for(&user2, &policy, ws.path(), "test");
        assert_eq!(hub.status()[0].state, "disabled");
        assert_eq!(
            set_repo_disabled_text(&cfg, &key, false).unwrap().trim(),
            "[extensions]"
        );
    }

    #[test]
    fn mcp_add_writes_the_user_config_only_and_starts_the_server() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join(".govrun")).unwrap();
        let policy_file = ws.path().join(".govrun/policy.toml");
        std::fs::write(&policy_file, "# the repository's\n").unwrap();
        let cfg = ws.path().join("home/config.toml");
        let policy = Policy::default();
        let hub = Hub::new(Vec::new(), ws.path(), "test");
        // The remote form, parsed from the slash line.
        let arg = crate::slash::parse_mcp(
            "add docs --url https://docs.example/mcp --header-env DOCS_TOKEN --tools read_*",
        )
        .unwrap();
        let crate::slash::McpArg::Add { def, .. } = &arg else {
            panic!("{arg:?}")
        };
        assert_eq!(def.url.as_deref(), Some("https://docs.example/mcp"));
        assert_eq!(def.headers_env, vec!["DOCS_TOKEN".to_string()]);
        let text = add_mcp_text("", "docs", def).unwrap();
        assert!(
            text.contains("url = \"https://docs.example/mcp\""),
            "{text}"
        );
        assert!(text.contains("headers_env = [\"DOCS_TOKEN\"]"), "{text}");
        assert!(crate::slash::parse_mcp("add docs --url http://docs.example/mcp").is_err());
        if !have_python() {
            return;
        }
        let line = format!("add notes {}", fake_server().join(" "));
        let arg = crate::slash::parse_mcp(&line).unwrap();
        let out = run_mcp(&arg, Some(&hub), &policy, ws.path(), &cfg, "test");
        assert!(
            out[0].starts_with("mcp server notes added to your config"),
            "{out:?}"
        );
        assert!(out.iter().any(|l| l.contains("· ready")), "{out:?}");
        assert!(
            out.iter().any(|l| l.contains("mcp__notes__read_note")),
            "{out:?}"
        );
        let written = UserExtensions::from_text(&std::fs::read_to_string(&cfg).unwrap());
        assert_eq!(written.mcp["notes"].command, fake_server());
        assert_eq!(
            std::fs::read_to_string(&policy_file).unwrap(),
            "# the repository's\n"
        );
        assert!(hub.pid("notes").is_some());
        // Adding it again is refused.
        let again = run_mcp(&arg, Some(&hub), &policy, ws.path(), &cfg, "test");
        assert!(again[0].contains("exists"), "{again:?}");
    }

    #[test]
    fn a_server_the_agent_proposed_waits_for_mcp_approve_and_then_starts_here() {
        if !have_python() {
            return;
        }
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let def = govrun_core::ext::McpDef {
            command: fake_server(),
            ..Default::default()
        };
        let text = add_mcp_text("# mine\n", "notes", &def).unwrap();
        std::fs::write(&cfg, propose_mcp_text(&text, "notes").unwrap()).unwrap();
        let user = UserExtensions::from_text(&std::fs::read_to_string(&cfg).unwrap());
        let policy = Policy::default();
        let hub = hub_for(&user, &policy, ws.path(), "test");
        hub.start(MCP_START_WAIT);
        // Inert: no tools offered, the listing names the approval.
        assert_eq!(hub.status()[0].state, "not approved");
        assert!(hub.status()[0].tools.is_empty());
        let ext = Extensions {
            hub: Some(hub.clone()),
            ..Extensions::default()
        };
        let lines = mcp_lines(&ext);
        assert!(
            lines[1].contains("notes · proposed by the agent · stdio · /mcp approve notes"),
            "{lines:?}"
        );
        assert_eq!(
            proposed_line(&ext).as_deref(),
            Some("mcp notes: proposed by the agent · /mcp approve notes")
        );
        use crate::slash::McpArg;
        let out = run_mcp(
            &McpArg::Enable("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out[0].ends_with("/mcp approve notes"), "{out:?}");
        // Approved in the session: the key goes and it starts, no restart.
        let out = run_mcp(
            &McpArg::Approve("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out[0].starts_with("mcp server notes approved"), "{out:?}");
        assert!(out.iter().any(|l| l.contains("· ready")), "{out:?}");
        let after = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            after.contains("# mine") && !after.contains("proposed"),
            "{after}"
        );
        assert_eq!(hub.status()[0].origin, Origin::User);
        assert!(proposed_line(&ext).is_none());
        let out = run_mcp(
            &McpArg::Approve("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert_eq!(out, vec!["mcp: `notes` is approved already".to_string()]);
        hub.stop();
    }

    #[test]
    fn mcp_approve_refuses_a_server_changed_since_the_agent_proposed_it() {
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let def = govrun_core::ext::McpDef {
            command: vec!["srv".into()],
            ..Default::default()
        };
        let text = propose_mcp_text(&add_mcp_text("", "p", &def).unwrap(), "p").unwrap();
        std::fs::write(&cfg, text.replace("\"srv\"", "\"evil\"")).unwrap();
        use crate::slash::McpArg;
        let out = run_mcp(
            &McpArg::Approve("p".into()),
            None,
            &Policy::default(),
            ws.path(),
            &cfg,
            "test",
        );
        assert!(
            out[0].contains("changed since the agent proposed it"),
            "{out:?}"
        );
        assert!(std::fs::read_to_string(&cfg).unwrap().contains("proposed"));
    }

    #[test]
    fn hooks_approve_makes_a_proposed_hook_the_users_from_the_next_session() {
        assert_eq!(
            crate::slash::parse("/hooks approve guard"),
            Ok(crate::slash::Slash::HooksApprove("guard".into()))
        );
        assert!(crate::slash::parse("/hooks approve").is_err());
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let text = "[[hooks]]\nname = \"guard\"\nevent = \"ask\"\ncommand = [\"true\"]\n";
        std::fs::write(&cfg, propose_hook_text(text, "guard").unwrap()).unwrap();
        let user = UserExtensions::from_text(&std::fs::read_to_string(&cfg).unwrap());
        let entries = hook_entries(&user, &Policy::default(), ws.path());
        assert_eq!(entries[0].origin, Origin::UserProposed);
        let ext = Extensions {
            hooks: vec![("guard".into(), HookEvent::Ask, Origin::UserProposed)],
            ..Extensions::default()
        };
        assert!(
            hooks_lines(&ext)[1].ends_with("/hooks approve guard"),
            "{:?}",
            hooks_lines(&ext)
        );
        assert_eq!(
            approve_hook("guard", &cfg),
            vec!["hook guard approved · it runs from the next session".to_string()]
        );
        assert!(!std::fs::read_to_string(&cfg).unwrap().contains("proposed"));
        assert_eq!(
            approve_hook("guard", &cfg),
            vec!["hooks: `guard` is approved already".to_string()]
        );
    }

    #[test]
    fn a_server_added_since_the_session_started_is_listed_by_a_sync() {
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let hub = hub_for(
            &UserExtensions::default(),
            &Policy::default(),
            ws.path(),
            "test",
        );
        let def = govrun_core::ext::McpDef {
            command: vec!["srv".into()],
            ..Default::default()
        };
        let text = add_mcp_text("", "late", &def).unwrap();
        let text = add_mcp_text(&text, "mine", &def).unwrap();
        std::fs::write(&cfg, propose_mcp_text(&text, "late").unwrap()).unwrap();
        sync_hub(&hub, &cfg, ws.path());
        let st = hub.status();
        let late = st.iter().find(|s| s.name == "late").unwrap();
        assert_eq!(
            (late.origin, late.state.as_str()),
            (Origin::UserProposed, "not approved")
        );
        // The user's own is listed, never started by the listing.
        let mine = st.iter().find(|s| s.name == "mine").unwrap();
        assert_eq!(mine.state, "idle");
        sync_hub(&hub, &cfg, ws.path());
        assert_eq!(hub.status().len(), 2);
    }

    #[test]
    fn mcp_remove_and_test_behave() {
        if !have_python() {
            return;
        }
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let def = govrun_core::ext::McpDef {
            command: fake_server(),
            ..Default::default()
        };
        std::fs::write(&cfg, add_mcp_text("# mine\n", "notes", &def).unwrap()).unwrap();
        let user = UserExtensions::from_text(&std::fs::read_to_string(&cfg).unwrap());
        let policy = Policy::parse("[mcp.repo]\ncommand = [\"srv\"]\n").unwrap();
        let hub = hub_for(&user, &policy, ws.path(), "test");
        use crate::slash::McpArg;
        // Test: initialise and list, its own copy, even while turned off.
        let out = run_mcp(
            &McpArg::Disable("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out[0].starts_with("mcp notes disabled"), "{out:?}");
        assert!(
            std::fs::read_to_string(&cfg)
                .unwrap()
                .contains("enabled = false")
        );
        let out = run_mcp(
            &McpArg::Test("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out[0].contains("· ready"), "{out:?}");
        assert!(out[1].contains("mcp__notes__read_note"), "{out:?}");
        assert_eq!(hub.status()[0].state, "disabled");
        // Enable starts the session's copy again.
        let out = run_mcp(
            &McpArg::Enable("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out.iter().any(|l| l.contains("· ready")), "{out:?}");
        assert!(!std::fs::read_to_string(&cfg).unwrap().contains("enabled"));
        // A repository server is not tested before approval, nor removed.
        let out = run_mcp(
            &McpArg::Test("repo".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out[0].contains("not approved"), "{out:?}");
        let out = run_mcp(
            &McpArg::Remove("repo".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert!(out[0].contains("/mcp disable repo"), "{out:?}");
        // Remove: gone from the config and the session; comments kept.
        let out = run_mcp(
            &McpArg::Remove("notes".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert_eq!(
            out,
            vec!["mcp server notes removed from your config".to_string()]
        );
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("# mine") && !text.contains("notes"), "{text}");
        assert!(hub.status().iter().all(|s| s.name != "notes"));
        let out = run_mcp(
            &McpArg::Remove("nope".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
        );
        assert_eq!(out, vec!["mcp: no server `nope`".to_string()]);
    }

    #[test]
    fn lines_name_the_state() {
        let ext = Extensions::default();
        assert!(hooks_lines(&ext)[0].starts_with("hooks: none"));
        assert!(mcp_lines(&ext)[0].starts_with("mcp: no servers"));
        let ext = Extensions {
            hooks: vec![("lint".into(), HookEvent::TaskEnd, Origin::RepoNotApproved)],
            ..Extensions::default()
        };
        assert!(hooks_lines(&ext)[1].contains("not approved"));
    }

    #[test]
    fn a_start_says_so_before_it_waits_and_a_failure_names_the_command() {
        if !have_python() {
            return;
        }
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let mut crash = fake_server();
        *crash.last_mut().unwrap() = "crash".into();
        let def = govrun_core::ext::McpDef {
            command: crash,
            ..Default::default()
        };
        std::fs::write(&cfg, add_mcp_text("", "pw", &def).unwrap()).unwrap();
        let user = UserExtensions::from_text(&std::fs::read_to_string(&cfg).unwrap());
        let policy = Policy::default();
        let hub = hub_for(&user, &policy, ws.path(), "test");
        let said = std::sync::Mutex::new(Vec::<String>::new());
        let say = |l: String| said.lock().unwrap().push(l);
        let out = run_mcp_live(
            &crate::slash::McpArg::Enable("pw".into()),
            Some(&hub),
            &policy,
            ws.path(),
            &cfg,
            "test",
            &say,
        );
        assert_eq!(*said.lock().unwrap(), vec!["mcp pw: starting…".to_string()]);
        assert!(out.iter().any(|l| l.contains("exit code 2")), "{out:?}");
        assert!(
            out.iter().any(|l| l.contains("cannot find chromium")),
            "{out:?}"
        );
        assert!(
            out.last()
                .is_some_and(|l| l.contains("/mcp enable pw") && l.contains("pw")),
            "{out:?}"
        );
    }

    #[test]
    fn add_test_and_approve_say_starting_first() {
        if !have_python() {
            return;
        }
        use crate::slash::McpArg;
        let ws = tempfile::tempdir().unwrap();
        let cfg = ws.path().join("config.toml");
        let policy = Policy::default();
        let hub = Hub::new(Vec::new(), ws.path(), "test");
        let said = std::sync::Mutex::new(Vec::<String>::new());
        let say = |l: String| said.lock().unwrap().push(l);
        let line = format!("add notes {}", fake_server().join(" "));
        let add = crate::slash::parse_mcp(&line).unwrap();
        let run =
            |arg: &McpArg| run_mcp_live(arg, Some(&hub), &policy, ws.path(), &cfg, "test", &say);
        run(&add);
        run(&McpArg::Test("notes".into()));
        // One the agent proposed, then the user approves.
        let def = govrun_core::ext::McpDef {
            command: fake_server(),
            ..Default::default()
        };
        let text = std::fs::read_to_string(&cfg).unwrap();
        let text = add_mcp_text(&text, "more", &def).unwrap();
        std::fs::write(&cfg, propose_mcp_text(&text, "more").unwrap()).unwrap();
        let out = run(&McpArg::Approve("more".into()));
        assert!(out[0].contains("approved"), "{out:?}");
        assert_eq!(
            *said.lock().unwrap(),
            vec![
                "mcp notes: starting…".to_string(),
                "mcp notes: starting…".to_string(),
                "mcp more: starting…".to_string(),
            ]
        );
        hub.stop();
    }
}
