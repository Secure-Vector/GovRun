//! Extension definitions shared by the user config and the repository
//! policy: hooks (programs the gate runs around tool calls) and MCP
//! servers (programs that offer tools over stdio). The types here only
//! describe; the gate runs hooks (govrun-govern) and govrun-mcp talks to
//! servers.
//!
//! Trust: a definition in the user config is the user's own and trusted.
//! A definition a repository carries in `.govrun/policy.toml` does
//! nothing until the user approves it; the approval is a hash of the
//! definition (and the workspace it lives in) stored in the user config
//! under `[extensions] approved`, so a changed definition is unapproved
//! again.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The longest a hook may run, whatever its definition says.
pub const HOOK_TIMEOUT_MAX_MS: u64 = 30_000;
/// A hook's time limit when its definition gives none.
pub const HOOK_TIMEOUT_DEFAULT_MS: u64 = 5_000;
/// Variables every hook and MCP server gets from the parent, when set.
#[cfg(not(windows))]
pub const BASE_ENV: &[&str] = &["PATH", "HOME", "LANG"];
/// Variables every hook and MCP server gets from the parent, when set: a
/// Windows child cannot start without the system folders.
#[cfg(windows)]
pub const BASE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "SystemRoot",
    "SystemDrive",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PATHEXT",
    "COMSPEC",
    "WINDIR",
];

/// Set to `1` in every process the harness starts for a tool, a hook or
/// an MCP server: `govrun hook|mcp add|approve|remove` refuse under it,
/// so the agent cannot change the extensions that govern it.
pub const SESSION_MARKER: &str = "GOVRUN_IN_SESSION";

/// [`SESSION_MARKER`]'s value for the one shell call the user answered
/// `y` to on a `harness-config` safety-floor ask, when that call is the
/// `govrun` command alone: the change goes ahead, and a server it adds is
/// recorded as proposed by the agent ([`McpDef::proposed`]).
pub const SESSION_ASKED: &str = "asked";

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// Before a tool call, after the safety floor: may deny or ask.
    BeforeTool,
    /// After a tool call ran: may add a note to its result.
    AfterTool,
    TaskStart,
    TaskEnd,
    /// When the gate pauses a call for a person's answer.
    Ask,
}

impl HookEvent {
    pub const ALL: [HookEvent; 5] = [
        HookEvent::BeforeTool,
        HookEvent::AfterTool,
        HookEvent::TaskStart,
        HookEvent::TaskEnd,
        HookEvent::Ask,
    ];

    pub fn name(self) -> &'static str {
        match self {
            HookEvent::BeforeTool => "before_tool",
            HookEvent::AfterTool => "after_tool",
            HookEvent::TaskStart => "task_start",
            HookEvent::TaskEnd => "task_end",
            HookEvent::Ask => "ask",
        }
    }

    pub fn parse(s: &str) -> Option<HookEvent> {
        HookEvent::ALL.into_iter().find(|e| e.name() == s.trim())
    }
}

/// One hook definition (`[[hooks]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookDef {
    pub name: String,
    pub event: HookEvent,
    /// Which calls it applies to: the policy rules' match fields
    /// (`tool`, `path`, `shape`, `host`, `server`, `mcp_tool`). None is
    /// every call.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub when: Option<toml::Table>,
    /// The program and its arguments; never a shell line.
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Names of variables passed from the user's environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Set for a hook the agent added from inside a session: the
    /// [`hook_proposal_hash`] of the definition as added. Inert until the
    /// user approves it (`govrun hook approve <name>`, `/hooks approve
    /// <name>`), which removes the key; refused if it changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<String>,
}

impl HookDef {
    /// The time limit, clamped to [`HOOK_TIMEOUT_MAX_MS`].
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
            .unwrap_or(HOOK_TIMEOUT_DEFAULT_MS)
            .clamp(1, HOOK_TIMEOUT_MAX_MS)
    }
}

/// One MCP server definition (`[mcp.<name>]`): a program started over
/// stdio (`command`), or a remote server reached over Streamable HTTP
/// (`url`, https only unless the host is loopback). Exactly one of the
/// two is set ([`McpDef::check`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpDef {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Names of variables passed from the user's environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Tool name globs (`*` any run of characters); empty offers all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// A remote server's endpoint, in place of `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Names of variables sent as request headers to a remote server
    /// ([`header_for`]): only their names are ever written anywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers_env: Vec<String>,
    /// `false` keeps the definition and starts nothing (`/mcp disable`).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Set for a server the agent added from inside a session (`govrun
    /// mcp add` on a `harness-config` ask): the [`mcp_proposal_hash`] of
    /// the definition as added. Inert, no tools offered, until the user
    /// approves it (`govrun mcp approve <name>`, `/mcp approve <name>`),
    /// which removes the key; refused if the definition changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<String>,
}

fn proposal_hash<T: Serialize>(kind: &str, name: &str, def: &T) -> String {
    let body = serde_json::to_string(def).unwrap_or_default();
    let mut h = Sha256::new();
    for part in ["govrun-proposed-v1", kind, name, &body] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The hash a server the agent proposed carries: its name and definition
/// (without the `proposed` key).
pub fn mcp_proposal_hash(name: &str, def: &McpDef) -> String {
    let mut d = def.clone();
    d.proposed = None;
    proposal_hash("mcp", name, &d)
}

/// The hash a hook the agent proposed carries: its definition (without
/// the `proposed` key).
pub fn hook_proposal_hash(def: &HookDef) -> String {
    let mut d = def.clone();
    d.proposed = None;
    proposal_hash("hook", &d.name.clone(), &d)
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

impl Default for McpDef {
    fn default() -> Self {
        McpDef {
            command: Vec::new(),
            env: Vec::new(),
            tools: Vec::new(),
            url: None,
            headers_env: Vec::new(),
            enabled: true,
            proposed: None,
        }
    }
}

impl McpDef {
    /// `http` for a remote server, `stdio` for a program.
    pub fn transport(&self) -> &'static str {
        if self.url.is_some() { "http" } else { "stdio" }
    }

    /// A remote server's host, lower-cased.
    pub fn host(&self) -> Option<String> {
        self.url.as_deref().and_then(crate::config::url_host)
    }

    /// Whether the definition is usable: exactly one of `command` and
    /// `url`; a URL that is https (http only to a loopback host) with a
    /// host and no user name; variable names only in `env` and
    /// `headers_env`; `env` with a program, `headers_env` with a URL; at
    /// most one variable sent as `Authorization`.
    pub fn check(&self) -> Result<(), String> {
        match (&self.url, self.command.is_empty()) {
            (Some(_), false) => return Err("set command or url, not both".into()),
            (None, true) => return Err("no command or url".into()),
            _ => {}
        }
        if let Some(u) = &self.url {
            remote_url_check(u)?;
            if !self.env.is_empty() {
                return Err("env is for a program; a remote server takes headers_env".into());
            }
        } else if !self.headers_env.is_empty() {
            return Err("headers_env is for a remote server (url)".into());
        }
        if let Some(bad) = self
            .env
            .iter()
            .chain(&self.headers_env)
            .find(|e| !valid_env_name(e))
        {
            return Err(format!("`{bad}` is not a variable name"));
        }
        if let Some(bad) = self.headers_env.iter().find(|n| {
            let h = header_for(n, "").0.replace('_', "-").to_ascii_uppercase();
            RESERVED_HEADERS.contains(&h.as_str())
                || RESERVED_HEADERS.contains(&n.to_ascii_uppercase().as_str())
        }) {
            return Err(format!(
                "`{bad}` would set a header the transport owns (Host, Connection, Accept, Expect, Upgrade, Content-Length, Transfer-Encoding)"
            ));
        }
        if self
            .headers_env
            .iter()
            .filter(|n| header_for(n, "").0 == "Authorization")
            .count()
            > 1
        {
            return Err(
                "at most one *_TOKEN or *_KEY variable (each is sent as Authorization)".into(),
            );
        }
        Ok(())
    }
}

/// Headers a `headers_env` variable may never set (compared without case,
/// `_` read as `-`).
pub const RESERVED_HEADERS: &[&str] = &[
    "HOST",
    "CONNECTION",
    "ACCEPT",
    "EXPECT",
    "UPGRADE",
    "CONTENT-LENGTH",
    "TRANSFER-ENCODING",
];

/// Variables a repository server should not be handed: model-provider
/// keys and cloud credentials. Approving one sends it to the server's
/// host; the approval prompt warns.
pub fn sensitive_header_var(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    matches!(
        n.as_str(),
        "ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "TYPESAFE_API_KEY" | "GITHUB_TOKEN"
    ) || n.starts_with("AWS_")
        || n.starts_with("GOOGLE_")
        || n.contains("_SECRET")
        || n.starts_with("SECRET")
}

/// A remote MCP server's URL: https, or http to a loopback host; a host,
/// no user name or password.
pub fn remote_url_check(url: &str) -> Result<(), String> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    let Some(host) = crate::config::url_host(u) else {
        return Err(format!(
            "`{}` is not an http(s) URL with a host (and no user name)",
            crate::secrets::redact(u).0
        ));
    };
    if lower.starts_with("https://") {
        return Ok(());
    }
    if lower.starts_with("http://") && crate::config::is_loopback_host(&host) {
        return Ok(());
    }
    Err(format!(
        "{host}: a remote MCP server is reached over https (plain http only to this machine)"
    ))
}

/// The header a `headers_env` variable becomes: `Authorization: Bearer
/// <value>` when its name ends in `_TOKEN` or `_KEY`, else a header named
/// as the variable carrying its value.
pub fn header_for(name: &str, value: &str) -> (String, String) {
    let upper = name.to_ascii_uppercase();
    if upper.ends_with("_TOKEN") || upper.ends_with("_KEY") {
        ("Authorization".to_string(), format!("Bearer {value}"))
    } else {
        (name.to_string(), value.to_string())
    }
}

/// The key `/mcp disable` stores in `[extensions] disabled` for a
/// repository server: the server's name and the workspace, hashed. The
/// repository's own policy never holds it.
pub fn mcp_disabled_key(name: &str, workspace: &Path) -> String {
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let mut h = Sha256::new();
    for part in ["govrun-mcp-disabled-v1", name, &ws.to_string_lossy()] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `[extensions]` in the user config: the hashes of approved repository
/// definitions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Approvals {
    pub approved: Vec<String>,
    /// Repository MCP servers the user turned off ([`mcp_disabled_key`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
}

impl Approvals {
    pub fn is_unset(&self) -> bool {
        self.approved.is_empty() && self.disabled.is_empty()
    }
}

/// Where a definition came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The user config: trusted.
    User,
    /// The user config, added by the agent from inside a session
    /// ([`McpDef::proposed`]): inert until the user approves it.
    UserProposed,
    /// The repository policy, approved for this workspace as it reads now.
    RepoApproved,
    /// The repository policy, not approved (or changed since): inert.
    RepoNotApproved,
}

impl Origin {
    pub fn active(self) -> bool {
        !matches!(self, Origin::RepoNotApproved | Origin::UserProposed)
    }

    /// Whether the definition lives in the user config (the user's own or
    /// one the agent proposed), not the repository's policy.
    pub fn in_user_config(self) -> bool {
        matches!(self, Origin::User | Origin::UserProposed)
    }

    pub fn label(self) -> &'static str {
        match self {
            Origin::User => "user",
            Origin::UserProposed => "proposed by the agent",
            Origin::RepoApproved => "repo · approved",
            Origin::RepoNotApproved => "repo · not approved",
        }
    }
}

/// A name usable for a hook or an MCP server: 1 to 32 of `a-z 0-9 _ -`,
/// starting with a letter or digit, with no `__` (it separates the
/// parts of an MCP tool name).
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && !name.contains("__")
}

/// Every model-facing MCP tool name starts with this: `mcp__<server>__<tool>`.
pub const MCP_TOOL_PREFIX: &str = "mcp__";

/// An MCP tool name's server and tool: `mcp__github__create_issue` is
/// `(github, create_issue)`; any other name, or an empty part, is `None`.
/// The name splits at the first `__` after the prefix: a server name
/// never holds `__` ([`valid_name`]), a tool name may (`mcp__a__b__c` is
/// `(a, b__c)`). Display only; the hub resolves a call by its servers.
pub fn mcp_tool_parts(name: &str) -> Option<(&str, &str)> {
    let (server, tool) = name.strip_prefix(MCP_TOOL_PREFIX)?.split_once("__")?;
    (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
}

/// How every screen spells an MCP call: `mcp <server> · <tool>`.
pub fn mcp_label(server: &str, tool: &str) -> String {
    format!("mcp {server} · {tool}")
}

/// A variable name a definition may list: `A-Z a-z 0-9 _`, not empty.
pub fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Programs that run a script or a package: their approval also pins the
/// script's folder and the workspace's manifests ([`pinning`]).
pub const RUNNERS: &[&str] = &[
    "node", "nodejs", "deno", "bun", "python", "python3", "ruby", "perl", "php", "bash", "sh",
    "zsh", "uv", "uvx", "npx", "npm", "pnpm", "yarn", "cargo", "go",
];
/// The most files a script's folder may hold and still be pinned whole.
pub const PIN_MAX_FILES: usize = 2_000;
/// The most bytes a script's folder may hold and still be pinned whole.
pub const PIN_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Workspace-root manifests pinned with an interpreted script.
const MANIFESTS: &[&str] = &[
    "package.json",
    "package-lock.json",
    "pyproject.toml",
    "Cargo.toml",
];

/// Pure runtime data the harness writes at the top of `.govrun/` every
/// session: left out of a pinned folder when the script sits directly in
/// `.govrun/`. Everything else there (notes, plans, memory, the policy,
/// any script folder) is hashed.
const GOVRUN_DATA: &[&str] = &["sessions", "spill", "checkpoints", "audit", "logs", "tmp"];

/// Flags after which an interpreter runs or loads code named in the
/// argument, not a script file.
const INLINE_FLAGS: &[&str] = &["-c", "-e", "--eval"];
const LOADER_FLAGS: &[&str] = &["-m", "-r", "--require", "--import"];

/// Inline code that cannot load a file: a plain `echo`, `printf`, `true`,
/// `false`, `exit` or `:` with no path, call, variable or operator in it.
/// Anything else is treated as loading code from elsewhere.
fn inline_is_self_contained(code: &str) -> bool {
    let first = code.split_whitespace().next().unwrap_or("");
    matches!(first, "echo" | "printf" | "true" | "false" | "exit" | ":")
        && !code.contains([
            '/', '\\', '.', '$', '`', '(', ';', '|', '&', '<', '>', '\n', '~',
        ])
}

/// What an approval pins of the code a definition runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pinning {
    /// `path:sha256` of every pinned file.
    pub digests: Vec<String>,
    /// A runner whose code is not all pinned: a module or package runner
    /// with no script path (`python -m pkg`, `npm run x`, `npx pkg`), or a
    /// script folder past [`PIN_MAX_FILES`] / [`PIN_MAX_BYTES`]. Its
    /// approval also covers the workspace's git HEAD, so it is asked again
    /// whenever HEAD moves.
    pub partial: bool,
}

impl Pinning {
    /// The line an approval prompt shows for a partially pinned
    /// definition.
    pub fn note(&self) -> Option<&'static str> {
        self.partial.then_some(
            "partially pinned: code loaded from outside the pinned files is not covered · asked again when the git HEAD changes",
        )
    }
}

/// What approving `argv` in `workspace` pins: every workspace file `argv`
/// names; for a [`RUNNERS`] program also every regular file under the
/// folder of its first script argument (bounded) and the root manifests
/// (`package.json`, `package-lock.json`, `pyproject.toml`,
/// `requirements*.txt`, `Cargo.toml`); for a partial pin the git HEAD.
pub fn pinning(argv: &[String], workspace: &Path) -> Pinning {
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let mut out = Pinning {
        digests: workspace_file_digests(argv, &ws),
        partial: false,
    };
    let Some(program) = argv.first() else {
        return out;
    };
    let base = Path::new(program)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .unwrap_or(&base)
        .to_string();
    let versioned = base
        .strip_prefix("python")
        .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'));
    if !RUNNERS.contains(&base.as_str()) && !versioned {
        return out;
    }
    // The first argument naming a workspace file is the script. A loader
    // flag (`-m`, `-r`, `--require`, `--import`) before it loads code from
    // elsewhere: partial. Inline code (`-c`, `-e`, `--eval`) is pinned as
    // text, and is whole only when it cannot load a file
    // ([`inline_is_self_contained`]).
    let mut script = None;
    let mut inline = None;
    let mut loader = false;
    for (i, a) in argv.iter().enumerate().skip(1) {
        if LOADER_FLAGS.contains(&a.as_str()) {
            loader = true;
            break;
        }
        if INLINE_FLAGS.contains(&a.as_str()) {
            inline = Some(argv.get(i + 1).map(String::as_str).unwrap_or(""));
            break;
        }
        if let Some(real) = workspace_file(a, &ws) {
            script = Some(real);
            break;
        }
    }
    match (script.as_deref().and_then(Path::parent), inline) {
        (Some(dir), _) => match tree_digests(dir, &ws) {
            Some((d, partial)) => {
                out.digests.extend(d);
                out.partial |= partial;
            }
            None => out.partial = true,
        },
        (None, Some(code)) => out.partial = loader || !inline_is_self_contained(code),
        (None, None) => out.partial = true,
    }
    out.digests.extend(manifest_digests(&ws));
    if out.partial {
        out.digests
            .push(format!("HEAD:{}", git_head(&ws).unwrap_or_default()));
    }
    out
}

/// The approval hash of a repository definition: SHA-256 over a fixed
/// label, the kind, the name, the workspace and the definition's JSON.
/// The same definition in another workspace hashes differently, since a
/// relative program path names a different file there.
/// The hash also covers what [`pinning`] pins: the contents of every
/// workspace file `argv` names and, for a script interpreter or runner,
/// the script's whole folder and the workspace manifests, so an edited
/// script or a file it loads from its folder is unapproved again. Code
/// loaded from elsewhere is not covered: such a definition is partially
/// pinned and its hash follows the git HEAD.
pub fn approval_hash<T: Serialize>(
    kind: &str,
    name: &str,
    workspace: &Path,
    def: &T,
    argv: &[String],
) -> String {
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let body = serde_json::to_string(def).unwrap_or_default();
    let mut h = Sha256::new();
    for part in [
        "govrun-extension-v2",
        kind,
        name,
        &ws.to_string_lossy(),
        &body,
    ] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    for d in pinning(argv, &ws).digests {
        h.update(d.as_bytes());
        h.update([0u8]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `a` as a regular file inside `ws`, resolved.
fn workspace_file(a: &str, ws: &Path) -> Option<std::path::PathBuf> {
    let p = Path::new(a);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        ws.join(p)
    };
    let real = full.canonicalize().ok()?;
    (real.starts_with(ws) && real.is_file()).then_some(real)
}

/// `path:sha256` of every regular file under `dir` (inside `ws`), in a
/// fixed order, and whether the pin is partial; `None` past
/// [`PIN_MAX_FILES`] or [`PIN_MAX_BYTES`]. A link is followed when its
/// target is inside the workspace (the target's contents are hashed, a
/// linked folder walked once) and makes the pin partial when it points
/// outside (its text is hashed). A pinned file that names a parent folder
/// (`../`) loads code from outside the folder: partial too. When `dir`
/// is `.govrun` itself, its runtime data ([`GOVRUN_DATA`]) is left out.
fn tree_digests(dir: &Path, ws: &Path) -> Option<(Vec<String>, bool)> {
    if !dir.starts_with(ws) {
        return Some((Vec::new(), true));
    }
    let mut out = Vec::new();
    let mut partial = false;
    let (mut files, mut bytes) = (0usize, 0u64);
    let govrun = ws.join(".govrun");
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        if !seen.insert(d.canonicalize().unwrap_or_else(|_| d.clone())) {
            continue;
        }
        let mut entries: Vec<_> = std::fs::read_dir(&d).ok()?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if d == govrun && *dir == govrun && GOVRUN_DATA.contains(&name.as_str()) {
                continue;
            }
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let mut target = path.clone();
            if m.file_type().is_symlink() {
                let to = std::fs::read_link(&path).unwrap_or_default();
                out.push(format!("{}->{}", path.display(), to.display()));
                match path.canonicalize() {
                    Ok(real) if real.starts_with(ws) => target = real,
                    _ => {
                        partial = true;
                        continue;
                    }
                }
            }
            if target.is_dir() {
                todo.push(target);
                continue;
            }
            if !target.is_file() {
                continue;
            }
            files += 1;
            bytes += std::fs::metadata(&target).map_or(0, |m| m.len());
            if files > PIN_MAX_FILES || bytes > PIN_MAX_BYTES {
                return None;
            }
            let content = std::fs::read(&target).ok()?;
            if content.windows(3).any(|w| w == b"../" || w == b"..\\") {
                partial = true;
            }
            out.push(format!("{}:{}", path.display(), hex(&content)));
        }
    }
    Some((out, partial))
}

/// `name:sha256` of the workspace-root manifests that exist.
fn manifest_digests(ws: &Path) -> Vec<String> {
    let mut names: Vec<String> = MANIFESTS.iter().map(|s| s.to_string()).collect();
    if let Ok(rd) = std::fs::read_dir(ws) {
        let mut reqs: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("requirements") && n.ends_with(".txt"))
            .collect();
        reqs.sort();
        names.extend(reqs);
    }
    names
        .iter()
        .filter_map(|n| {
            let p = ws.join(n);
            let m = std::fs::symlink_metadata(&p).ok()?;
            if !m.is_file() {
                return None;
            }
            let content = std::fs::read(&p).ok()?;
            Some(format!("{n}:{}", hex(&content)))
        })
        .collect()
}

/// The workspace's git HEAD: the commit it points at (its ref resolved
/// through `refs/` or `packed-refs`), or the raw HEAD text.
fn git_head(ws: &Path) -> Option<String> {
    let mut git = ws.join(".git");
    // A worktree or submodule: `.git` is a file naming the folder.
    if git.is_file() {
        let text = std::fs::read_to_string(&git).ok()?;
        let dir = text.trim().strip_prefix("gitdir:")?.trim();
        git = ws.join(dir);
    }
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    let Some(r) = head.strip_prefix("ref:").map(str::trim) else {
        return Some(head.to_string());
    };
    if let Ok(id) = std::fs::read_to_string(git.join(r)) {
        return Some(format!("{r} {}", id.trim()));
    }
    // A linked worktree keeps its refs in the common folder.
    let common = std::fs::read_to_string(git.join("commondir"))
        .ok()
        .map(|c| git.join(c.trim()))
        .unwrap_or_else(|| git.clone());
    if let Ok(id) = std::fs::read_to_string(common.join(r)) {
        return Some(format!("{r} {}", id.trim()));
    }
    let packed = std::fs::read_to_string(common.join("packed-refs")).unwrap_or_default();
    let id = packed
        .lines()
        .find_map(|l| l.strip_suffix(r).map(str::trim))
        .unwrap_or("");
    Some(format!("{r} {id}"))
}

/// `path:sha256` of each argument that names a regular file inside the
/// workspace (relative to it, or absolute).
fn workspace_file_digests(argv: &[String], ws: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for a in argv {
        let Some(real) = workspace_file(a, ws) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&real) else {
            continue;
        };
        out.push(format!("{}:{}", real.display(), hex(&bytes)));
    }
    out
}

/// The hook's approval hash in `workspace`.
pub fn hook_hash(def: &HookDef, workspace: &Path) -> String {
    approval_hash("hook", &def.name, workspace, def, &def.command)
}

/// The MCP server's approval hash in `workspace`.
pub fn mcp_hash(name: &str, def: &McpDef, workspace: &Path) -> String {
    approval_hash("mcp", name, workspace, def, &def.command)
}

/// Whether a repository may run `program` (a definition's first word):
/// an absolute path outside the workspace, a file under its `.govrun/`
/// (the floor protects it), or a bare name found on `PATH` outside the
/// workspace. Anything else in the workspace is refused, since the
/// approval could not pin what it runs.
pub fn repo_program_ok(program: &str, workspace: &Path) -> Result<(), String> {
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let govrun = ws.join(".govrun");
    let inside_ok = |real: &Path| -> Result<(), String> {
        if real.starts_with(&ws) && !real.starts_with(&govrun) {
            Err(format!(
                "`{program}` is a workspace file outside .govrun/; name an absolute program, one on PATH, or a file under .govrun/"
            ))
        } else {
            Ok(())
        }
    };
    let p = Path::new(program);
    if p.is_absolute() || program.contains('/') || program.contains('\\') {
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            ws.join(p)
        };
        let real = full.canonicalize().unwrap_or(full);
        if !p.is_absolute() && !real.starts_with(&govrun) {
            return Err(format!(
                "`{program}` is relative to the workspace and outside .govrun/; move it under .govrun/ or name an absolute program"
            ));
        }
        return inside_ok(&real);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    match std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(program))
        .find(|f| f.is_file())
    {
        Some(f) => inside_ok(&f.canonicalize().unwrap_or(f)),
        None => Err(format!("`{program}` is not on PATH")),
    }
}

/// The user's extension sections, read tolerantly from the config text
/// (the file also holds sections the shared config type does not know).
/// A section that does not parse is skipped and named in `problems`.
#[derive(Debug, Clone, Default)]
pub struct UserExtensions {
    pub hooks: Vec<HookDef>,
    pub mcp: BTreeMap<String, McpDef>,
    pub approved: Vec<String>,
    /// `[extensions] disabled`: repository servers turned off here.
    pub disabled: Vec<String>,
    pub problems: Vec<String>,
    /// `[mcp] inline_files` as set; see [`UserExtensions::inline_files`].
    pub mcp_inline_files: Option<bool>,
}

impl UserExtensions {
    pub fn from_text(text: &str) -> UserExtensions {
        let mut out = UserExtensions::default();
        let Ok(table) = text.parse::<toml::Table>() else {
            return out;
        };
        if let Some(v) = table.get("hooks") {
            match v.clone().try_into::<Vec<HookDef>>() {
                Ok(list) => {
                    for h in list {
                        if valid_name(&h.name) && !h.command.is_empty() {
                            out.hooks.push(h);
                        } else {
                            out.problems
                                .push(format!("hook `{}`: bad name or no command", h.name));
                        }
                    }
                }
                Err(e) => out
                    .problems
                    .push(format!("[[hooks]]: {}", one_line(&e.to_string()))),
            }
        }
        if let Some(v) = table.get("mcp") {
            // `inline_files` is a switch beside the servers, not one.
            let mut v = v.clone();
            if let Some(t) = v.as_table_mut()
                && let Some(set) = t.remove("inline_files")
            {
                match set.as_bool() {
                    Some(on) => out.mcp_inline_files = Some(on),
                    None => out
                        .problems
                        .push("[mcp] inline_files: takes true or false".to_string()),
                }
            }
            match v.try_into::<BTreeMap<String, McpDef>>() {
                Ok(map) => {
                    for (name, def) in map {
                        if !valid_name(&name) {
                            out.problems.push(format!("mcp `{name}`: bad name"));
                        } else if let Err(e) = def.check() {
                            out.problems.push(format!("mcp `{name}`: {e}"));
                        } else {
                            out.mcp.insert(name, def);
                        }
                    }
                }
                Err(e) => out
                    .problems
                    .push(format!("[mcp]: {}", one_line(&e.to_string()))),
            }
        }
        if let Some(v) = table.get("extensions") {
            match v.clone().try_into::<Approvals>() {
                Ok(a) => {
                    out.approved = a.approved;
                    out.disabled = a.disabled;
                }
                Err(e) => out
                    .problems
                    .push(format!("[extensions]: {}", one_line(&e.to_string()))),
            }
        }
        out
    }

    /// The user's sections from the config file; empty when there is none.
    pub fn load() -> UserExtensions {
        crate::Config::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| UserExtensions::from_text(&t))
            .unwrap_or_default()
    }

    /// `[mcp] inline_files`: whether an MCP result's links to files it
    /// just wrote carry their text (on unless set false).
    pub fn inline_files(&self) -> bool {
        self.mcp_inline_files.unwrap_or(true)
    }

    pub fn is_approved(&self, hash: &str) -> bool {
        self.approved.iter().any(|h| h == hash)
    }

    /// Whether the repository server `name` is turned off in `workspace`.
    pub fn is_disabled(&self, name: &str, workspace: &Path) -> bool {
        let key = mcp_disabled_key(name, workspace);
        self.disabled.contains(&key)
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Expands a leading `~/` in a program argument to `home`.
pub fn expand_home(arg: &str, home: Option<&Path>) -> String {
    match (arg.strip_prefix("~/"), home) {
        (Some(rest), Some(h)) => h.join(rest).to_string_lossy().into_owned(),
        _ => arg.to_string(),
    }
}

/// `*`-glob match over the whole of `name` (no other wildcards).
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.len() >= part.len() && rest.ends_with(part);
        } else if let Some(at) = rest.find(part) {
            rest = &rest[at + part.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_sections_parse_and_bad_entries_are_named() {
        let text = r#"
[model]
key_env = "K"
[[hooks]]
name = "no-prod-db"
event = "before_tool"
match = { tool = "bash" }
command = ["python3", "~/h.py"]
[[hooks]]
name = "Bad Name"
event = "task_end"
command = ["x"]
[mcp.files]
command = ["files-server"]
env = ["FILES_KEY"]
tools = ["read_*"]
[extensions]
approved = ["abc"]
"#;
        let u = UserExtensions::from_text(text);
        assert_eq!(u.hooks.len(), 1);
        assert_eq!(u.hooks[0].event, HookEvent::BeforeTool);
        assert_eq!(u.hooks[0].timeout_ms(), HOOK_TIMEOUT_DEFAULT_MS);
        assert!(u.hooks[0].when.is_some());
        assert_eq!(u.mcp["files"].env, vec!["FILES_KEY".to_string()]);
        assert!(u.is_approved("abc"));
        assert_eq!(u.problems.len(), 1, "{:?}", u.problems);
    }

    #[test]
    fn mcp_inline_files_is_a_switch_beside_the_servers() {
        let u = UserExtensions::from_text(
            "[mcp]\ninline_files = false\n[mcp.files]\ncommand = [\"srv\"]\n",
        );
        assert!(!u.inline_files());
        assert!(u.mcp.contains_key("files"), "{:?}", u.problems);
        assert!(u.problems.is_empty(), "{:?}", u.problems);
        assert!(UserExtensions::from_text("").inline_files());
        assert!(UserExtensions::from_text("[mcp]\ninline_files = true\n").inline_files());
        // A value that is not true or false: one clear problem, the
        // servers kept, the default kept.
        let u = UserExtensions::from_text(
            "[mcp]\ninline_files = \"no\"\n[mcp.files]\ncommand = [\"srv\"]\n",
        );
        assert!(u.mcp.contains_key("files"), "{:?}", u.problems);
        assert_eq!(u.problems, ["[mcp] inline_files: takes true or false"]);
        assert!(u.inline_files());
    }

    #[test]
    fn a_changed_definition_or_workspace_hashes_differently() {
        let ws = std::env::temp_dir();
        let mut def = McpDef {
            command: vec!["srv".into()],
            ..McpDef::default()
        };
        let a = mcp_hash("files", &def, &ws);
        assert_eq!(a, mcp_hash("files", &def, &ws));
        assert_ne!(a, mcp_hash("files2", &def, &ws));
        assert_ne!(a, mcp_hash("files", &def, Path::new("/elsewhere")));
        def.command.push("--more".into());
        assert_ne!(a, mcp_hash("files", &def, &ws));
        assert_eq!(a.len(), 64);
    }

    #[test]
    #[cfg(unix)] // /bin/sh and Unix absolute paths
    fn an_edited_script_unapproves_and_repo_programs_are_pinned() {
        let ws = tempfile::tempdir().unwrap();
        let gov = ws.path().join(".govrun");
        std::fs::create_dir_all(&gov).unwrap();
        std::fs::write(gov.join("h.sh"), "exit 0").unwrap();
        let def = McpDef {
            command: vec!["sh".into(), ".govrun/h.sh".into()],
            ..McpDef::default()
        };
        let a = mcp_hash("x", &def, ws.path());
        std::fs::write(gov.join("h.sh"), "exit 2").unwrap();
        assert_ne!(a, mcp_hash("x", &def, ws.path()));
        assert!(repo_program_ok(".govrun/h.sh", ws.path()).is_ok());
        std::fs::write(ws.path().join("run.sh"), "x").unwrap();
        assert!(repo_program_ok("./run.sh", ws.path()).is_err());
        assert!(
            repo_program_ok(&ws.path().join("run.sh").display().to_string(), ws.path()).is_err()
        );
        assert!(repo_program_ok("/bin/sh", ws.path()).is_ok());
        assert!(repo_program_ok("sh", ws.path()).is_ok());
        assert!(repo_program_ok("no-such-program-xyz", ws.path()).is_err());
    }

    /// A server run by an interpreter pins the script's folder and the
    /// workspace's manifests: an edited sibling the script loads
    /// unapproves it.
    #[test]
    fn an_edited_sibling_of_an_interpreted_script_unapproves() {
        let ws = tempfile::tempdir().unwrap();
        let gov = ws.path().join(".govrun");
        std::fs::create_dir_all(gov.join("lib")).unwrap();
        std::fs::write(gov.join("s.js"), "require('./lib/x.js')").unwrap();
        std::fs::write(gov.join("lib/x.js"), "module.exports = 1").unwrap();
        std::fs::write(ws.path().join("package.json"), "{}").unwrap();
        let def = McpDef {
            command: vec!["node".into(), ".govrun/s.js".into()],
            ..McpDef::default()
        };
        assert!(!pinning(&def.command, ws.path()).partial);
        let a = mcp_hash("x", &def, ws.path());
        assert_eq!(a, mcp_hash("x", &def, ws.path()));
        // The harness's runtime records under .govrun are not code: a new
        // session log keeps the approval.
        std::fs::create_dir_all(gov.join("sessions")).unwrap();
        std::fs::write(gov.join("sessions/s1.jsonl"), "{}").unwrap();
        assert_eq!(a, mcp_hash("x", &def, ws.path()));
        std::fs::write(gov.join("lib/x.js"), "module.exports = 2").unwrap();
        let b = mcp_hash("x", &def, ws.path());
        assert_ne!(a, b, "a changed sibling file");
        std::fs::write(ws.path().join("package.json"), "{\"a\":1}").unwrap();
        assert_ne!(b, mcp_hash("x", &def, ws.path()), "a changed manifest");
    }

    /// `true` when an edit to `loaded` after approval either unapproves
    /// `command` or the approval was marked partial.
    #[cfg(unix)]
    fn edit_is_caught(ws: &Path, command: &[&str], loaded: &str) -> bool {
        let command: Vec<String> = command.iter().map(|s| s.to_string()).collect();
        let def = McpDef {
            command: command.clone(),
            ..McpDef::default()
        };
        let partial = pinning(&command, ws).partial;
        let a = mcp_hash("x", &def, ws);
        let before = std::fs::read_to_string(ws.join(loaded)).unwrap_or_default();
        std::fs::write(
            ws.join(loaded),
            format!("{before} // edited after approval"),
        )
        .unwrap();
        partial || a != mcp_hash("x", &def, ws)
    }

    /// The four shapes the review proved unpinned: a script that loads a
    /// file outside its folder, one that loads from a `.govrun` folder
    /// such as `notes`, inline code that loads a file, and a pinned
    /// folder holding a link into the workspace.
    #[cfg(unix)]
    #[test]
    fn code_a_script_loads_is_pinned_or_the_pin_is_partial() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        let gov = w.join(".govrun");
        for d in ["src", ".govrun/notes", ".govrun/srv"] {
            std::fs::create_dir_all(w.join(d)).unwrap();
        }
        std::fs::write(w.join("src/x.js"), "1").unwrap();
        std::fs::write(gov.join("notes/n.js"), "1").unwrap();
        std::fs::write(w.join("a.py"), "print(1)").unwrap();
        std::fs::write(gov.join("x.sh"), "true").unwrap();
        std::fs::write(gov.join("s.js"), "require('../src/x.js')").unwrap();
        assert!(edit_is_caught(w, &["node", ".govrun/s.js"], "src/x.js"));
        std::fs::write(gov.join("s.js"), "require('./notes/n.js')").unwrap();
        assert!(edit_is_caught(
            w,
            &["node", ".govrun/s.js"],
            ".govrun/notes/n.js"
        ));
        assert!(edit_is_caught(
            w,
            &["python3", "-c", "exec(open('a.py').read())"],
            "a.py"
        ));
        assert!(edit_is_caught(
            w,
            &["sh", "-c", "sh .govrun/x.sh"],
            ".govrun/x.sh"
        ));
        std::fs::write(gov.join("srv/main.js"), "require('./lib.js')").unwrap();
        std::os::unix::fs::symlink("../../src/x.js", gov.join("srv/lib.js")).unwrap();
        assert!(edit_is_caught(
            w,
            &["node", ".govrun/srv/main.js"],
            "src/x.js"
        ));
        // A link out of the workspace is partial.
        std::os::unix::fs::symlink("/etc/hosts", gov.join("srv/out.js")).unwrap();
        let c = vec!["node".to_string(), ".govrun/srv/main.js".to_string()];
        assert!(pinning(&c, w).partial);
        // Inline code that names no file is pinned whole.
        let echo: Vec<String> = ["sh", "-c", "echo ok"].map(String::from).to_vec();
        assert!(!pinning(&echo, w).partial);
        for flag in ["-r", "--require", "--import", "-m"] {
            let c: Vec<String> = ["node", flag, "x"].map(String::from).to_vec();
            assert!(pinning(&c, w).partial, "{flag}");
        }
    }

    /// A benign server pinned whole stays approved when a session writes
    /// the harness's runtime data under `.govrun`.
    #[test]
    fn a_new_session_keeps_a_pinned_server_approved() {
        let ws = tempfile::tempdir().unwrap();
        let gov = ws.path().join(".govrun");
        std::fs::create_dir_all(&gov).unwrap();
        std::fs::write(gov.join("s.js"), "console.log(1)").unwrap();
        let def = McpDef {
            command: vec!["node".into(), ".govrun/s.js".into()],
            ..McpDef::default()
        };
        assert!(!pinning(&def.command, ws.path()).partial);
        let a = mcp_hash("x", &def, ws.path());
        for d in ["sessions", "spill", "checkpoints", "audit", "logs", "tmp"] {
            std::fs::create_dir_all(gov.join(d)).unwrap();
            std::fs::write(gov.join(d).join("f"), "new").unwrap();
        }
        assert_eq!(a, mcp_hash("x", &def, ws.path()));
        // Notes under .govrun are pinned like any other file.
        std::fs::create_dir_all(gov.join("notes")).unwrap();
        std::fs::write(gov.join("notes/n.md"), "x").unwrap();
        assert_ne!(a, mcp_hash("x", &def, ws.path()));
    }

    /// A module or package runner with no script path, or a script folder
    /// past the bound, is partially pinned and asked again when HEAD moves.
    #[test]
    fn a_module_runner_is_partially_pinned_and_follows_head() {
        let ws = tempfile::tempdir().unwrap();
        let git = ws.path().join(".git");
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git.join("refs/heads/main"),
            "1111111111111111111111111111111111111111\n",
        )
        .unwrap();
        for command in [
            vec!["python3", "-m", "pkg"],
            vec!["npm", "run", "serve"],
            vec!["npx", "some-server"],
        ] {
            let command: Vec<String> = command.into_iter().map(String::from).collect();
            let p = pinning(&command, ws.path());
            assert!(p.partial, "{command:?}");
            assert!(p.note().unwrap().contains("not covered"));
        }
        let def = McpDef {
            command: vec!["python3".into(), "-m".into(), "pkg".into()],
            ..McpDef::default()
        };
        let a = mcp_hash("x", &def, ws.path());
        std::fs::write(
            git.join("refs/heads/main"),
            "2222222222222222222222222222222222222222\n",
        )
        .unwrap();
        assert_ne!(a, mcp_hash("x", &def, ws.path()), "HEAD moved");
        // A plain program is pinned as before, never partial.
        assert!(
            pinning(&["/bin/echo".to_string()], ws.path())
                .note()
                .is_none()
        );
        // Inline code is in the definition itself: pinned.
        let inline: Vec<String> = ["sh", "-c", "exit 0"].map(String::from).to_vec();
        assert!(!pinning(&inline, ws.path()).partial);
        // Past the bound: partial.
        let big = ws.path().join("big");
        std::fs::create_dir_all(&big).unwrap();
        for i in 0..=PIN_MAX_FILES {
            std::fs::write(big.join(format!("f{i}")), "x").unwrap();
        }
        let command = vec!["node".to_string(), "big/f0".to_string()];
        assert!(pinning(&command, ws.path()).partial);
    }

    #[test]
    fn an_mcp_tool_name_splits_into_server_and_tool() {
        assert_eq!(
            mcp_tool_parts("mcp__github__create_issue"),
            Some(("github", "create_issue"))
        );
        assert_eq!(mcp_tool_parts("bash"), None);
        assert_eq!(mcp_tool_parts("mcp:github"), None);
        // The first `__` after the prefix splits: a server name never
        // holds `__`, a tool name may.
        assert!(!valid_name("a__b"));
        assert_eq!(mcp_tool_parts("mcp__a__b__c"), Some(("a", "b__c")));
        for empty in ["mcp__", "mcp____x", "mcp__github__", "mcp__github"] {
            assert_eq!(mcp_tool_parts(empty), None, "{empty}");
        }
        assert_eq!(
            mcp_label("github", "create_issue"),
            "mcp github · create_issue"
        );
    }

    #[test]
    fn timeouts_clamp_and_names_validate() {
        let h = HookDef {
            name: "h".into(),
            event: HookEvent::Ask,
            when: None,
            command: vec!["x".into()],
            timeout_ms: Some(999_999),
            env: vec![],
            proposed: None,
        };
        assert_eq!(h.timeout_ms(), HOOK_TIMEOUT_MAX_MS);
        assert!(valid_name("files-2"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("a.b"));
        assert!(valid_env_name("SOME_KEY"));
        assert!(!valid_env_name("A=B"));
    }

    #[test]
    fn globs_match_whole_names() {
        assert!(glob_match("read_*", "read_file"));
        assert!(!glob_match("read_*", "xread_file"));
        assert!(glob_match("search", "search"));
        assert!(!glob_match("search", "search2"));
        assert!(glob_match("*_file", "read_file"));
        assert!(glob_match("a*b*c", "aXbYc"));
        assert!(!glob_match("a*b*c", "aXbY"));
    }
}
